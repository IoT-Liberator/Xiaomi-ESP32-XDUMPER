//! XDUMPER runs from internal RAM for one backup session on a compatible ESP32.
//!
//! On the normal path the OTA selector points back to the original firmware before the
//! runtime replaces the temporary slot with a verified copy. The flash hash describes
//! the contents after this step. See stage0.rs and restore.rs for fallback behavior.
//!
//! Each BLE connection starts with a challenge. Once authenticated, the client can use
//! notifications and control writes, or read individual records. Each record contains
//! an offset (u32 LE), payload and CRC-32 of both (u32 LE). INFO precedes flash data.
//! The client can finish a notification session with DONE. In read mode, reading past
//! a full pass and disconnecting ends the session. See watchdog() for time limits.

#![no_std]
#![no_main]
#![feature(asm_experimental_arch)]

#[macro_use]
mod rom;
mod auth;
#[cfg(feature = "matter")]
mod matter;
#[cfg(feature = "matter")]
mod nvs_token;
mod otasel;
mod persist;
mod restore;
mod sha256;
mod spi1;
mod stage0;

use restore::{CopyStatus, bytes};

use core::cell::Cell;

use embassy_executor::Spawner;
use embassy_futures::join::join3;
use embassy_futures::select::{Either, select};
use embassy_time::{Duration, Instant, Timer};
use esp_alloc as _;
use esp_hal::{
    Blocking,
    clock::CpuClock,
    efuse::{self, InterfaceMacAddress},
    flash::{Config as FlashConfig, Flash},
    timer::timg::TimerGroup,
};
use esp_radio::ble::controller::BleConnector;
use trouble_host::att::{AttClient, AttReq};
use trouble_host::prelude::*;

#[cfg(not(feature = "matter"))]
esp_bootloader_esp_idf::esp_app_desc!();
#[cfg(feature = "matter")]
use esp_bootloader_esp_idf as boot;
#[cfg(feature = "matter")]
boot::esp_app_desc!(
    env!("CARGO_PKG_VERSION"),
    "xdumper-matter",
    boot::BUILD_TIME,
    boot::BUILD_DATE,
    boot::ESP_IDF_COMPATIBLE_VERSION,
    boot::MMU_PAGE_SIZE,
    0,
    u16::MAX,
    boot::SECURE_VERSION
);

/// Bytes of flash per chunk. A notification is 4 (L2CAP) + 3 (ATT) + 4 + 236 + 4 = 251 bytes: exactly
/// one link-layer packet at the maximum LE data length, so none is split in two.
const CHUNK_DATA: usize = 236;
const CHUNK_LEN: usize = 4 + CHUNK_DATA + 4;
const INFO_OFFSET: u32 = u32::MAX;
const EFUSE_BASE: usize = 0x3FF5_A000;
/// Access control (src/auth.rs). One image for every unit: the challenge is what is per unit. A
/// client gets no record but the challenge until it proves it holds this unit's miIO token (which
/// the Xiaomi cloud gives the account that owns the unit): on each connection the unit draws a
/// 16-byte nonce from the hardware RNG and serves it as the record at `AUTH_OFFSET`
/// (`XDUMPCHL | nonce | did u64 BE`, the DID from eFuse BLK3); the client writes
/// HMAC-SHA256(token, nonce | did u64 BE) to `ctrl` (32 bytes). Until then every read returns the
/// challenge and every command is refused. A wrong answer draws a new nonce.
const AUTH_OFFSET: u32 = 0xFFFF_FFE0;
const AUTH_MAGIC: &[u8; 8] = b"XDUMPCHL";
/// ESP32 RNG_DATA_REG: true random while the radio runs (it does once BLE is up).
const RNG_DATA: usize = 0x3FF7_5144;

/// miIO token candidates from the data partitions of at most 256 KiB (auth.rs), from the table
/// `otasel` found (0x8000 if it found none).
#[cfg(not(feature = "matter"))]
fn find_tokens(flash: &mut RtFlash<'_>, out: &mut [[u8; 16]; auth::MAX_TOKENS]) -> usize {
    let mut n = 0;
    let mut table = [0u32; 0xC00 / 4];
    let at = otasel::layout(flash).map_or(otasel::PTABLE, |l| l.table);
    if !restore::read_retry(flash, at, &mut table) {
        return 0;
    }
    let tb = bytes(&table);
    let mut win = [0u32; (1024 + auth::SCAN_OVERLAP) / 4];
    for e in tb.chunks(32) {
        if e[0] != 0xAA || e[1] != 0x50 {
            break;
        }
        let off = u32::from_le_bytes([e[4], e[5], e[6], e[7]]);
        let size = u32::from_le_bytes([e[8], e[9], e[10], e[11]]);
        if e[2] != 1 || size > 0x4_0000 || off % 4 != 0 {
            continue;
        }
        let before = n;
        let mut at = off;
        while at < off + size {
            let len = ((off + size - at) as usize).min(win.len() * 4) & !3;
            if restore::read_retry(flash, at, &mut win[..len / 4]) {
                auth::scan_tokens(&bytes(&win)[..len], out, &mut n);
            }
            rom::wdt_feed();
            if len < win.len() * 4 {
                break;
            }
            at += (len - auth::SCAN_OVERLAP) as u32;
        }
        if n > before {
            xlog!(
                I,
                "token: %u value(s) in the data partition at 0x%x",
                (n - before) as u32,
                off
            );
        }
    }
    n
}

/// Xiaomi's device id as burnt in eFuse BLK3 words 0..1 (big-endian bytes).
fn efuse_did() -> u64 {
    let w = |i: usize| unsafe { ((EFUSE_BASE + 0x078 + 4 * i) as *const u32).read_volatile() };
    ((w(0).swap_bytes() as u64) << 32) | w(1).swap_bytes() as u64
}

/// A read-only snapshot of every classic ESP32 eFuse RDATA register.
/// BLK0 has seven words. BLK1, BLK2 and BLK3 have eight each. Hardware
/// read protection may make a block unreadable, as indicated by RD_DIS.
const EFUSE_BYTES: usize = 31 * 4;

fn efuse_snapshot() -> [u8; EFUSE_BYTES] {
    let mut snapshot = [0u8; EFUSE_BYTES];
    for index in 0..31usize {
        let reg = if index < 7 { index } else { index + 7 };
        unsafe {
            let value = ((EFUSE_BASE + reg * 4) as *const u32).read_volatile();
            (snapshot.as_mut_ptr().add(index * 4) as *mut u32).write_unaligned(value);
        }
    }
    snapshot
}

const IDLE_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// Long enough for a full pass at a small MTU and a slow connection interval (~105 min worst case
/// at MTU 23 and 30 ms); the idle timeout ends an abandoned session much sooner.
const SESSION_TIMEOUT: Duration = Duration::from_secs(180 * 60);

const CONNECTIONS_MAX: usize = 1;
const L2CAP_CHANNELS_MAX: usize = 2; // signalling + ATT

#[gatt_server]
struct Server {
    dump: DumpService,
}

/// XDUMP service. UUIDs are random v4, private to this tool.
#[gatt_service(uuid = "6f1a0000-8d3c-4b5e-9a7f-58444d500001")]
struct DumpService {
    /// Flash stream: each read returns the next record (see the crate docs). Variable length:
    /// the record is stored here before the read is answered by the attribute server, which
    /// also handles ReadBlob offsets. (trouble-host 0.8's `accept_unprocessed` answers every
    /// read with an empty value: it sizes the reply from the still-empty output cursor. Seen on
    /// the bench, 2026-12-08.)
    #[characteristic(uuid = "6f1a0001-8d3c-4b5e-9a7f-58444d500001", read)]
    chunk: heapless::Vec<u8, CHUNK_LEN>,
    /// Fast path: the same records, pushed as notifications once the client subscribed and wrote
    /// a start command to `ctrl`.
    #[characteristic(uuid = "6f1a0002-8d3c-4b5e-9a7f-58444d500001", notify)]
    stream: heapless::Vec<u8, CHUNK_LEN>,
    /// Commands, u32 LE: `offset [count]` streams `count` records (default: to the end of the
    /// pass) from `offset` (a chunk offset, or 0xFFFFFFFF for INFO then the whole flash);
    /// `CMD_STOP` pauses; `CMD_DONE` says the client has the whole flash and its SHA-256 matched,
    /// which ends the session.
    #[characteristic(
        uuid = "6f1a0003-8d3c-4b5e-9a7f-58444d500001",
        write,
        write_without_response
    )]
    ctrl: heapless::Vec<u8, 32>,
}

/// Bumped whenever the GATT table changes (see the address derivation in `main`).
const GATT_LAYOUT: u8 = 2;

const CMD_STOP: u32 = 0xFFFF_FFFE;
const CMD_DONE: u32 = 0xFFFF_FFFD;

/// INFO record, the data of the record at offset 0xFFFFFFFF (all little-endian).
struct Info {
    flash_size: u32,
    stage0: stage0::Stage0Report,
    stage0_ran: bool,
    copy: CopyStatus,
    copy_len: u32,
    /// 4 KiB blocks that could not be read while hashing (the hash is then not proof of anything).
    /// `HASH_SKIPPED` if the hash was skipped (the previous boot died in it).
    read_errors: u32,
    flash_sha256: [u8; 32],
    efuse_snapshot: [u8; EFUSE_BYTES],
}

impl Info {
    const MAGIC: &'static [u8; 8] = b"XDUMPINF";
    const VERSION: u32 = 5;
    const WORDS: usize = 18;
    const LEN: usize = 8 + 4 * Self::WORDS + 32 + EFUSE_BYTES;

    /// `XDUMPINF | version | flash_size | chunk | stage0_ran | stage0 status | detail | this | other
    /// | seq0 | seq1 | new_seq | other_len | copy status | copy_len | read_errors | writer | boots
    /// | panic_step | sha256(flash)[32] | eFuse RDATA[124]` = 236 bytes
    /// (244 with the record's offset and CRC).
    fn encode(&self, out: &mut [u8]) -> usize {
        let s = &self.stage0;
        let words: [u32; Self::WORDS] = [
            Self::VERSION,
            self.flash_size,
            CHUNK_DATA as u32,
            self.stage0_ran as u32,
            s.status as u32,
            s.detail as u32,
            s.this,
            s.other,
            s.seq[0],
            s.seq[1],
            s.new_seq,
            s.other_len,
            self.copy as i32 as u32,
            self.copy_len,
            self.read_errors,
            s.writer,
            s.boots,
            s.panic_step,
        ];
        out[..8].copy_from_slice(Self::MAGIC);
        for (i, w) in words.iter().enumerate() {
            out[8 + 4 * i..12 + 4 * i].copy_from_slice(&w.to_le_bytes());
        }
        let hash_end = 8 + 4 * Self::WORDS + 32;
        out[8 + 4 * Self::WORDS..hash_end].copy_from_slice(&self.flash_sha256);
        out[hash_end..Self::LEN].copy_from_slice(&self.efuse_snapshot);
        Self::LEN
    }
}

const HASH_SKIPPED: u32 = u32::MAX;

/// The runtime's flash: reads through esp-hal (the ROM's SPIRead, proven on the hardware), erase
/// and write only through the path stage 0 proved on a scratch sector (`stage0::WRITER_*`; with
/// WRITER_NONE every erase/write fails).
struct RtFlash<'d> {
    flash: Flash<'d, Blocking>,
    writer: u32,
}

impl otasel::FlashOps for RtFlash<'_> {
    fn read(&mut self, addr: u32, w: &mut [u32]) -> bool {
        Flash::read(&mut self.flash, addr, w).is_ok()
    }
    unsafe fn erase_sector(&mut self, addr: u32) -> bool {
        let rc = stage0::raw_erase(self.writer, addr);
        if rc != 0 {
            xlog!(
                E,
                "erase 0x%x failed: writer %u rc %d",
                addr,
                self.writer,
                rc
            );
        }
        rc == 0
    }
    unsafe fn write(&mut self, addr: u32, w: &[u32]) -> bool {
        let rc = stage0::raw_write(self.writer, addr, w);
        if rc != 0 {
            xlog!(
                E,
                "write 0x%x failed: writer %u rc %d",
                addr,
                self.writer,
                rc
            );
        }
        rc == 0
    }
    fn feed(&mut self) {
        rom::wdt_feed();
    }
}

/// Where a fatal error goes. Once otadata selects Xiaomi (stage 0 status 0): a full reset, which
/// boots Xiaomi. Otherwise this image boots again: a software reset that keeps `persist`, so the
/// next boot knows which step died and how many boots this attempt has had. Without `persist`
/// state (cannot happen after stage 0) it halts rather than loop.
fn fail_reset() -> ! {
    if matches!(stage0::report(), Some(r) if r.status == 0 || r.status == stage0::SELF_DESTRUCTED) {
        persist::clear();
        rom::reboot();
    }
    if persist::current().is_none() {
        xlog!(E, "no boot counter: halted");
        rom::halt();
    }
    rom::soft_reset()
}

/// Planned end of the session. Back to Xiaomi when it will boot (otadata selects it, or our slot
/// now holds the Xiaomi image); otherwise this image would only boot again: halt.
fn session_end(to_xiaomi: bool) -> ! {
    if to_xiaomi {
        persist::clear();
        rom::reboot();
    }
    xlog!(
        W,
        "this image would boot again: halted (power cycle to retry)"
    );
    rom::halt()
}

/// Serves records: INFO, then the flash chunk by chunk, then INFO again.
struct Streamer<'d> {
    flash: RtFlash<'d>,
    base: u32,
    capacity: u32,
    info: [u8; Info::LEN],
    cursor: u32,
    last: [u8; CHUNK_LEN],
    last_len: usize,
    /// The flash read of the last record worked (else it carries a CRC that cannot match).
    last_ok: bool,
    /// INFO was served in this connection, and every chunk after it.
    pass_started: bool,
    chunks_done: bool,
    /// After a full pass the central read once more (it gets INFO again): that read is its
    /// acknowledgement that the last chunk arrived, so a disconnect now ends the session.
    /// (Read mode only: a client that uses `ctrl` ends the session with `CMD_DONE`.)
    pass_done: bool,
    /// The client sent a `ctrl` command in this connection.
    controlled: bool,
    /// The miIO token candidates an answer may be made with.
    tokens: [[u8; 16]; auth::MAX_TOKENS],
    ntokens: usize,
    did: u64,
    /// The client answered this connection's challenge.
    authed: bool,
    nonce: [u8; 16],
}

impl Streamer<'_> {
    fn reset(&mut self) {
        self.cursor = INFO_OFFSET;
        self.pass_started = false;
        self.chunks_done = false;
        self.pass_done = false;
        self.controlled = false;
        self.authed = false;
        self.new_nonce();
    }

    fn new_nonce(&mut self) {
        for c in self.nonce.chunks_mut(4) {
            let w = unsafe { (RNG_DATA as *const u32).read_volatile() };
            c.copy_from_slice(&w.to_le_bytes());
        }
    }

    /// Whether `mac` answers the current challenge with one of the secrets.
    fn check(&self, mac: &[u8; 32]) -> bool {
        let same = |want: [u8; 32]| {
            want.iter()
                .zip(mac.iter())
                .fold(0u8, |a, (x, y)| a | (x ^ y))
                == 0
        };
        let mut ok = false;
        for t in &self.tokens[..self.ntokens] {
            ok |= same(auth::answer(t, &self.nonce, self.did));
        }
        ok
    }

    /// The challenge record (does not move the cursor).
    fn challenge(&mut self) -> &[u8] {
        self.last[..4].copy_from_slice(&AUTH_OFFSET.to_le_bytes());
        self.last[4..12].copy_from_slice(AUTH_MAGIC);
        self.last[12..28].copy_from_slice(&self.nonce);
        self.last[28..36].copy_from_slice(&self.did.to_be_bytes());
        let crc = otasel::crc32(0, &self.last[..36]);
        self.last[36..40].copy_from_slice(&crc.to_le_bytes());
        self.last_len = 40;
        self.last_ok = true;
        &self.last[..40]
    }

    /// Builds the record at the cursor into `self.last` and advances the cursor.
    fn next_record(&mut self) -> &[u8] {
        let off = self.cursor;
        let mut read_ok = true;
        let len = if off == INFO_OFFSET {
            self.last[4..4 + self.info.len()].copy_from_slice(&self.info);
            self.pass_done |= self.chunks_done;
            self.pass_started = true;
            self.cursor = 0;
            self.info.len()
        } else {
            let mut words = [0u32; CHUNK_DATA / 4];
            let len = (self.capacity - off).min(CHUNK_DATA as u32) as usize;
            if !restore::read_retry(&mut self.flash, self.base + off, &mut words[..len / 4]) {
                // Served with a CRC that cannot match: the client drops it and gets the chunk again
                // on the next pass; substitute bytes never pass as flash content.
                words.fill(0xEEEE_EEEE);
                read_ok = false;
            }
            self.last[4..4 + len].copy_from_slice(&bytes(&words)[..len]);
            let next = off + len as u32;
            if next >= self.capacity {
                self.cursor = INFO_OFFSET;
                self.chunks_done |= self.pass_started;
            } else {
                self.cursor = next;
            }
            len
        };
        self.last[..4].copy_from_slice(&off.to_le_bytes());
        let end = 4 + len;
        let crc = otasel::crc32(0, &self.last[..end]) ^ (!read_ok as u32);
        self.last[end..end + 4].copy_from_slice(&crc.to_le_bytes());
        self.last_len = end + 4;
        self.last_ok = read_ok;
        &self.last[..self.last_len]
    }
}

/// Session state shared by the BLE loop and the watchdog loop (same task, so plain Cells).
struct Session {
    started: Instant,
    last_activity: Cell<Instant>,
    done: Cell<bool>,
    /// The session ends with a reboot into Xiaomi (else with a halt).
    to_xiaomi: bool,
}

#[esp_hal::main]
async fn main(_s: Spawner) {
    xlog!(I, "runtime start");
    // Stage 0 masked interrupts with `rsil 15` and the runtime's Reset keeps PS as it found it.
    // esp-hal reads PS.INTLEVEL as a run level (1..=7 or 0) and unwraps it: 15 panics in
    // esp_rtos::start (bench, 2026-12-08). Back to thread level before esp-hal starts.
    unsafe { core::arch::asm!("rsil {0}, 0", out(reg) _) };
    let s0 = stage0::report();
    let st = persist::current();
    let first = st.map_or(false, |p| p.boots == 1);
    let panic_step = st.map_or(0, |p| p.panic_step);
    let xiaomi_next = matches!(s0, Some(r) if r.status == 0 || r.status == stage0::SELF_DESTRUCTED);
    persist::step(persist::STEP_HAL);
    let peripherals = esp_hal::init(esp_hal::Config::default().with_cpu_clock(CpuClock::max()));
    // esp_hal::init stops the RTC watchdog; re-arm it. Fed by every long loop and by `watchdog`.
    // A hang resets into Xiaomi once otadata selects it, else into this image keeping `persist`.
    if xiaomi_next {
        rom::wdt_arm(rom::WDT_DEADMAN);
    } else {
        rom::wdt_arm_keep(rom::WDT_DEADMAN);
    }

    xlog!(
        I,
        "esp-hal ready, boot %u of this attempt, last failed step %u",
        st.map_or(0, |p| p.boots),
        panic_step
    );
    persist::step(persist::STEP_FLASH);
    let mut flash = RtFlash {
        flash: open_flash(peripherals.FLASH),
        writer: s0.map_or(stage0::WRITER_NONE, |r| r.writer),
    };
    let capacity = flash.flash.capacity() as u32;
    xlog!(
        I,
        "flash driver ready: %u bytes, write path %u",
        capacity,
        flash.writer
    );

    #[cfg(feature = "matter")]
    if s0
        .filter(|r| r.status == 0 && first)
        .and_then(|r| matter::source(&mut flash, r.this, r.other, r.other_len))
        .is_none()
    {
        xlog!(E, "Matter return image unavailable, no backup session");
        session_end(xiaomi_next)
    }
    let base = 0;
    // 2. Copy the application after restoring its boot selection.
    let mut copy = CopyStatus::Skipped;
    let mut copy_len = 0;
    if let Some(r) = s0 {
        // 0: otadata selects Xiaomi. -4: stage 0 could not write otadata, so this image would boot
        // again and again; replacing it lets the bootloader fall back to Xiaomi whatever otadata
        // says. Never on 1 (otadata already on Xiaomi, yet the bootloader started us: it rejected
        // the Xiaomi image for a reason our checks may not see) nor on any other refusal. Only
        // with a write path stage 0 proved.
        let need_otadata = r.status == 0;
        let safe = (r.status == 0 || r.status == -4)
            && first
            && r.writer != stage0::WRITER_NONE
            && otasel::safe_to_replace(&mut flash, r.this, r.other, r.other_len, need_otadata);
        xlog!(
            I,
            "stage 0 status %d, safe to replace our slot: %d",
            r.status,
            safe as i32
        );
        if safe {
            persist::step(persist::STEP_COPY);
            copy_len = r.other_len;
            copy =
                restore::replace_self(&mut flash, r.this, r.other, r.other_len, &mut rom::wdt_feed);
        }
    }
    match copy {
        CopyStatus::Done => xlog!(
            I,
            "Original image copied over our slot and verified (%u bytes)",
            copy_len
        ),
        CopyStatus::Skipped => xlog!(I, "copy skipped: our slot left as it is"),
        _ => xlog!(
            E,
            "copy failed: status %d after %u bytes",
            copy as i32,
            copy_len
        ),
    }
    let to_xiaomi = xiaomi_next || copy == CopyStatus::Done;

    // Access control: the challenge needs this unit's token; without one nobody could answer it.
    let did = efuse_did();
    let mut tokens = [[0u8; 16]; auth::MAX_TOKENS];
    #[cfg(not(feature = "matter"))]
    let ntokens = find_tokens(&mut flash, &mut tokens);
    #[cfg(feature = "matter")]
    let ntokens = if let Some(token) = nvs_token::current(&mut flash) {
        tokens[0] = token;
        1
    } else {
        0
    };
    xlog!(
        I,
        "DID %u, %u token candidate(s)",
        did as u32,
        ntokens as u32
    );
    if ntokens == 0 {
        xlog!(
            E,
            "no miIO token found in flash: nobody could authenticate, serving nothing"
        );
        session_end(to_xiaomi);
    }

    // 3. Hash the exact backup range, as it will be served (skipped if the last boot died in it).
    let (sha, read_errors) = if panic_step == persist::STEP_HASH {
        xlog!(W, "hash skipped: the last boot died in it");
        ([0u8; 32], HASH_SKIPPED)
    } else {
        persist::step(persist::STEP_HASH);
        restore::sha256_range(&mut flash, base, capacity, &mut rom::wdt_feed)
    };
    if read_errors != 0 && read_errors != HASH_SKIPPED {
        xlog!(
            W,
            "%u flash blocks unreadable while hashing: the hash proves nothing",
            read_errors
        );
    }

    let info = Info {
        flash_size: capacity,
        stage0_ran: s0.is_some(),
        stage0: s0.unwrap_or(stage0::Stage0Report {
            magic: 0,
            status: -100,
            detail: 0,
            this: 0,
            other: 0,
            seq: [u32::MAX; 2],
            new_seq: 0,
            other_len: 0,
            writer: 0,
            boots: 0,
            panic_step: 0,
        }),
        copy,
        copy_len,
        read_errors,
        flash_sha256: sha,
        efuse_snapshot: efuse_snapshot(),
    };
    let mut streamer = Streamer {
        flash,
        base,
        capacity,
        info: [0; Info::LEN],
        cursor: INFO_OFFSET,
        last: [0; CHUNK_LEN],
        last_len: 0,
        last_ok: true,
        pass_started: false,
        chunks_done: false,
        pass_done: false,
        controlled: false,
        tokens,
        ntokens,
        did,
        authed: false,
        nonce: [0; 16],
    };
    info.encode(&mut streamer.info);

    persist::step(persist::STEP_BLE);
    // 48 KiB in .bss plus the DRAM between the ROM's APP data and our SRAM1 code (free once the
    // bootloader's and ROM's stacks are no longer in use; nothing else maps it). The .bss part was
    // 64 KiB and left the main stack 10.9 KiB: it overflowed on the bench (2026-12-08).
    esp_alloc::heap_allocator!(size: 48 * 1024);
    unsafe {
        esp_alloc::HEAP.add_region(esp_alloc::HeapRegion::new(
            0x3FFE_4400 as *mut u8,
            0x3FFE_7E00 - 0x3FFE_4400,
            esp_alloc::MemoryCapability::Internal.into(),
        ));
    }
    xlog!(I, "heap ready");
    let timg0 = TimerGroup::new(peripherals.TIMG0);
    esp_rtos::start(timg0.timer0);
    xlog!(I, "scheduler started");

    let connector = match BleConnector::new(peripherals.BT, esp_radio::ble::Config::default()) {
        Ok(c) => c,
        Err(_) => {
            xlog!(E, "BT controller init failed");
            fail_reset();
        }
    };
    xlog!(I, "BT controller up");
    let controller: ExternalController<_, 1> = ExternalController::new(connector);

    // Static random address derived from the BT MAC (two top bits set, as the spec requires).
    let mac = efuse::interface_mac_address(InterfaceMacAddress::Bluetooth);
    let m = mac.as_bytes();
    let mut addr = [m[5], m[4], m[3], m[2], m[1], m[0]];
    // Mixed with the GATT layout version: macOS caches a peripheral's services by address and
    // never re-discovers them (no Service Changed), so a new layout needs a new address (bench,
    // 2026-12-08: the notify characteristic stayed invisible).
    addr[1] ^= GATT_LAYOUT;
    addr[5] |= 0xC0;
    let address = Address::random(addr);

    // One name for every unit (the MAC says nothing to a stranger); the client tells units apart
    // by the DID in the challenge.
    let name = "XDUMPER";
    xlog!(I, "advertising as XDUMPER");

    let mut resources: HostResources<DefaultPacketPool, CONNECTIONS_MAX, L2CAP_CHANNELS_MAX> =
        HostResources::new();
    let stack = trouble_host::new(controller, &mut resources)
        .set_random_address(address)
        .build();
    let mut runner = stack.runner();
    let mut peripheral = stack.peripheral();

    let server = match Server::new_with_config(GapConfig::Peripheral(PeripheralConfig {
        name: "XDUMP",
        appearance: &appearance::UNKNOWN,
    })) {
        Ok(s) => s,
        Err(_) => fail_reset(),
    };

    let session = Session {
        started: Instant::now(),
        last_activity: Cell::new(Instant::now()),
        done: Cell::new(false),
        to_xiaomi,
    };
    persist::step(persist::STEP_SERVE);

    join3(
        async {
            loop {
                if runner.run().await.is_err() {
                    xlog!(E, "BLE host stopped with an error");
                    fail_reset();
                }
            }
        },
        async {
            loop {
                match advertise(name, &mut peripheral, &server).await {
                    Ok(conn) => {
                        xlog!(I, "client connected");
                        // What makes notifications fast: the longest LE data length, one 251-byte
                        // packet per record instead of ten 27-byte ones (the ESP32 is BLE 4.2: no
                        // 2M PHY). The connection interval stays the central's: asking for one
                        // pulls in ~4 KiB of L2CAP signalling code that IRAM has no room for. A
                        // refusal only costs speed.
                        {
                            let wait = Duration::from_millis(1500);
                            match select(
                                conn.raw().update_data_length(&stack, 251, 2120),
                                Timer::after(wait),
                            )
                            .await
                            {
                                Either::First(Ok(())) => {}
                                Either::First(Err(_)) => {
                                    xlog!(W, "link: data length request refused")
                                }
                                Either::Second(()) => {
                                    xlog!(W, "link: data length request timed out")
                                }
                            }
                        }
                        session.last_activity.set(Instant::now());
                        streamer.reset();
                        serve(&server, &conn, &mut streamer, &session).await;
                        xlog!(I, "client disconnected");
                        if streamer.pass_done && !streamer.controlled {
                            xlog!(I, "read mode: full pass served and acknowledged");
                            session.done.set(true);
                        }
                    }
                    Err(_) => {
                        xlog!(E, "advertising failed");
                        fail_reset();
                    }
                }
            }
        },
        watchdog(&session),
    )
    .await;
}

/// Feeds the RTC watchdog while the executor is alive, and ends the session.
async fn watchdog(session: &Session) {
    loop {
        Timer::after_millis(500).await;
        rom::wdt_feed();
        let now = Instant::now();
        let idle = now - session.last_activity.get() > IDLE_TIMEOUT;
        let over = now - session.started > SESSION_TIMEOUT;
        if session.done.get() || idle || over {
            if session.done.get() {
                xlog!(I, "session complete: the client has the whole flash");
            } else if idle {
                xlog!(
                    W,
                    "session end: no client activity for %u min",
                    IDLE_TIMEOUT.as_secs() as u32 / 60
                );
            } else {
                xlog!(
                    W,
                    "session end: %u min limit reached",
                    SESSION_TIMEOUT.as_secs() as u32 / 60
                );
            }
            if session.to_xiaomi {
                xlog!(I, "rebooting into previous application");
            }
            Timer::after_millis(200).await;
            session_end(session.to_xiaomi);
        }
    }
}

/// Opens the flash driver without panicking. esp-hal sizes the flash from the JEDEC id that the
/// second-stage bootloader caches in ROM data (`g_rom_flashchip.device_id`); if this bootloader
/// left the ROM placeholder there, derive an id from the chip size it set from our image header.
fn open_flash(p: esp_hal::peripherals::FLASH<'static>) -> Flash<'static, Blocking> {
    #[repr(C)]
    struct RomChip {
        device_id: u32,
        chip_size: u32,
    }
    unsafe extern "C" {
        static mut g_rom_flashchip: RomChip;
    }
    // SAFETY: FLASH is a singleton; the first attempt's driver is dropped before the retry.
    if let Ok(f) = Flash::new(unsafe { p.clone_unchecked() }, FlashConfig::default()) {
        return f;
    }
    let chip = unsafe { &mut *core::ptr::addr_of_mut!(g_rom_flashchip) };
    let size_code = match chip.chip_size {
        0x10_0000 => 0x14,
        0x20_0000 => 0x15,
        0x80_0000 => 0x17,
        0x100_0000 => 0x18,
        _ => 0x16, // 4 MB, as in our header and on the bench unit
    };
    xlog!(
        W,
        "flash id 0x%08x unusable, chip size 0x%x: using size code 0x%02x",
        chip.device_id,
        chip.chip_size,
        size_code
    );
    chip.device_id = 0x00C8_4000 | size_code;
    match Flash::new(p, FlashConfig::default()) {
        Ok(f) => f,
        Err(_) => {
            xlog!(E, "no flash driver");
            fail_reset()
        }
    }
}

/// Progress of the records sent in this connection (both modes), logged every 5 % of the flash.
struct Progress {
    since: Instant,
    bytes: u32,
    next_mark: u32,
    capacity: u32,
}

impl Progress {
    fn restart(&mut self, from: u32) {
        self.since = Instant::now();
        self.bytes = 0;
        let step = self.capacity / 20;
        self.next_mark = if from == INFO_OFFSET {
            step
        } else {
            (from / step + 1) * step
        };
    }

    fn rate(&self) -> u32 {
        let ms = (Instant::now() - self.since).as_millis().max(1) as u32;
        (self.bytes / 1024) * 1000 / ms
    }

    /// After the record at `off` (`len` flash bytes) was handed to the stack.
    fn record(&mut self, off: u32, len: u32, ok: bool) {
        if off == INFO_OFFSET {
            return;
        }
        if !ok {
            xlog!(W, "chunk 0x%x unreadable: sent with a bad CRC", off);
        }
        self.bytes += len;
        let end = off + len;
        if end >= self.next_mark {
            xlog!(
                I,
                "sent up to 0x%06x (%u pct), %u KiB/s",
                end,
                end / (self.capacity / 100),
                self.rate()
            );
            let step = self.capacity / 20;
            self.next_mark = (end / step + 1) * step;
        }
    }
}

async fn serve<P: PacketPool>(
    server: &Server<'_>,
    conn: &GattConnection<'_, '_, P>,
    streamer: &mut Streamer<'_>,
    session: &Session,
) {
    let chunk_handle = server.dump.chunk.handle;
    let ctrl_handle = server.dump.ctrl.handle;
    let mut progress = Progress {
        since: Instant::now(),
        bytes: 0,
        next_mark: 0,
        capacity: streamer.capacity,
    };
    progress.restart(INFO_OFFSET);
    // Notification mode: records left to push (0 = idle), and the one being pushed.
    let mut left: u32 = 0;
    let mut pending: Option<heapless::Vec<u8, CHUNK_LEN>> = None;
    loop {
        if pending.is_none() && left > 0 {
            if !server.dump.stream.should_notify(conn) {
                xlog!(
                    W,
                    "stream stopped: the client is not subscribed to notifications"
                );
                left = 0;
            } else {
                let off = streamer.cursor;
                let rec = streamer.next_record();
                pending = heapless::Vec::from_slice(rec).ok();
                progress.record(off, (rec.len() - 8) as u32, streamer.last_ok);
                left -= 1;
                if streamer.cursor == INFO_OFFSET {
                    // End of the flash: stop after this record, the client asks for what it missed.
                    left = 0;
                    xlog!(
                        I,
                        "stream reached the end of the flash, %u KiB/s",
                        progress.rate()
                    );
                }
            }
        }
        let event = match &pending {
            Some(rec) => {
                let r = select(conn.next(), server.dump.stream.notify(conn, rec, false)).await;
                match r {
                    Either::First(ev) => ev,
                    Either::Second(Ok(())) => {
                        pending = None;
                        session.last_activity.set(Instant::now());
                        continue;
                    }
                    Either::Second(Err(trouble_host::Error::OutOfMemory)) => {
                        // Every packet buffer is queued for the radio: wait for one to free up.
                        Timer::after_millis(2).await;
                        continue;
                    }
                    Either::Second(Err(_)) => {
                        xlog!(W, "notification failed: stream stopped");
                        pending = None;
                        left = 0;
                        continue;
                    }
                }
            }
            None => conn.next().await,
        };
        match event {
            GattConnectionEvent::Disconnected { .. } => break,
            GattConnectionEvent::Gatt { event } => {
                let reply = match event {
                    GattEvent::Read(ev) if ev.handle() == chunk_handle => {
                        session.last_activity.set(Instant::now());
                        let blob = matches!(
                            ev.payload().incoming(),
                            AttClient::Request(AttReq::ReadBlob { offset, .. }) if offset > 0
                        );
                        if !blob && !streamer.authed {
                            let v =
                                heapless::Vec::<u8, CHUNK_LEN>::from_slice(streamer.challenge())
                                    .unwrap_or_default();
                            if server.dump.chunk.set(server, &v).is_err() {
                                xlog!(E, "chunk value not stored");
                            }
                        } else if !blob {
                            let off = streamer.cursor;
                            if off == INFO_OFFSET {
                                progress.restart(off);
                            }
                            let v =
                                heapless::Vec::<u8, CHUNK_LEN>::from_slice(streamer.next_record())
                                    .unwrap_or_default();
                            progress.record(off, (v.len() - 8) as u32, streamer.last_ok);
                            if server.dump.chunk.set(server, &v).is_err() {
                                xlog!(E, "chunk value not stored");
                            }
                        }
                        ev.accept()
                    }
                    GattEvent::Write(ev) if ev.handle() == ctrl_handle => {
                        session.last_activity.set(Instant::now());
                        let mut mac = [0u8; 32];
                        let cmd = ev.with_data(|_, d| {
                            if d.len() == 32 {
                                mac.copy_from_slice(d);
                            }
                            let w = |i: usize| {
                                d.get(i..i + 4)
                                    .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                            };
                            (w(0), w(4), d.len() == 32)
                        });
                        let cmd = match cmd {
                            (_, _, true) => {
                                if streamer.check(&mac) {
                                    streamer.authed = true;
                                    xlog!(I, "client authenticated");
                                } else {
                                    streamer.authed = false;
                                    streamer.new_nonce();
                                    xlog!(
                                        W,
                                        "client: wrong answer to the challenge, new nonce drawn"
                                    );
                                }
                                (None, None)
                            }
                            (a, b, false) if streamer.authed => (a, b),
                            _ => {
                                xlog!(W, "client: command refused, not authenticated");
                                (None, None)
                            }
                        };
                        if cmd.0.is_some() {
                            streamer.controlled = true;
                        }
                        match cmd {
                            (None, _) => {}
                            (Some(CMD_DONE), _) => {
                                xlog!(I, "client has the whole flash and its SHA-256 matched");
                                session.done.set(true);
                            }
                            (Some(CMD_STOP), _) => {
                                left = 0;
                                pending = None;
                            }
                            (Some(off), count)
                                if off == INFO_OFFSET
                                    || (off < streamer.capacity
                                        && off % CHUNK_DATA as u32 == 0) =>
                            {
                                let mtu = conn.raw().att_mtu() as usize;
                                if mtu < CHUNK_LEN + 3 {
                                    xlog!(
                                        W,
                                        "ATT MTU %u is below %u: notifications will be cut, use read mode",
                                        mtu as u32,
                                        (CHUNK_LEN + 3) as u32
                                    );
                                }
                                streamer.cursor = off;
                                pending = None;
                                left = count.unwrap_or(u32::MAX).max(1);
                                progress.restart(off);
                                if off == INFO_OFFSET {
                                    xlog!(I, "client: stream the backup (ATT MTU %u)", mtu as u32);
                                } else if left == u32::MAX {
                                    xlog!(I, "client: stream from 0x%06x", off);
                                } else {
                                    xlog!(I, "client: resend %u chunks from 0x%06x", left, off);
                                }
                            }
                            _ => xlog!(W, "client: unknown command"),
                        }
                        ev.accept()
                    }
                    other => other.accept(),
                };
                if let Ok(r) = reply {
                    r.send().await;
                }
            }
            GattConnectionEvent::ConnectionParamsUpdated {
                conn_interval,
                peripheral_latency,
                supervision_timeout,
            } => {
                xlog!(
                    I,
                    "link: interval %u us, latency %u, timeout %u ms",
                    conn_interval.as_micros() as u32,
                    peripheral_latency as u32,
                    supervision_timeout.as_millis() as u32
                );
            }
            GattConnectionEvent::DataLengthUpdated {
                max_tx_octets,
                max_rx_octets,
                ..
            } => {
                xlog!(
                    I,
                    "link: data length tx %u rx %u bytes",
                    max_tx_octets as u32,
                    max_rx_octets as u32
                );
            }
            GattConnectionEvent::PhyUpdated { .. } => xlog!(I, "link: PHY updated"),
            _ => {}
        }
    }
}

async fn advertise<'values, 'server, C: Controller>(
    name: &'values str,
    peripheral: &mut Peripheral<'values, C, DefaultPacketPool>,
    server: &'server Server<'values>,
) -> Result<GattConnection<'values, 'server, DefaultPacketPool>, BleHostError<C::Error>> {
    let mut adv = [0; 31];
    let len = AdStructure::encode_slice(
        &[
            AdStructure::Flags(LE_GENERAL_DISCOVERABLE | BR_EDR_NOT_SUPPORTED),
            AdStructure::CompleteLocalName(name.as_bytes()),
        ],
        &mut adv[..],
    )?;
    let advertiser = peripheral
        .advertise(
            &Default::default(),
            Advertisement::ConnectableScannableUndirected {
                adv_data: &adv[..len],
                scan_data: &[],
            },
        )
        .await?;
    let conn = advertiser.accept().await?.with_attribute_server(server)?;
    Ok(conn)
}

/// The PHY blob's debug print, in place of esp-radio's (`--wrap=phy_printf`, .cargo/config.toml):
/// that one pulls in a full vsnprintf with float support (~4 KB of IRAM, which has no room for
/// it), and its output went nowhere anyway (logging is compiled out).
#[unsafe(no_mangle)]
extern "C" fn __wrap_phy_printf(_fmt: *const u8) -> i32 {
    0
}

/// Panic: print where and the last CPU exception registers on UART0, then `fail_reset`. The message is
/// left out: touching it links every panic's formatting code, which does not fit in IRAM.
#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    // A CPU exception reaches here through esp-hal's handler, whose message is formatted (not
    // printed here). The exception registers still hold what it was. Printed first: they need
    // nothing from memory.
    let (cause, epc1, vaddr, ra): (u32, u32, u32, u32);
    unsafe {
        core::arch::asm!("rsr.exccause {0}", "rsr.epc1 {1}", "rsr.excvaddr {2}", "mov {3}, a0",
            out(reg) cause, out(reg) epc1, out(reg) vaddr, out(reg) ra);
    }
    say!("\r\n");
    xlog!(
        E,
        "PANIC exccause=%u epc1=0x%08x excvaddr=0x%08x ra=0x%08x",
        cause,
        epc1,
        vaddr,
        ra
    );
    // Return addresses still on the stack (windowed call8: top 2 bits = window, rest = IRAM).
    let sp: u32;
    unsafe { core::arch::asm!("mov {0}, a1", out(reg) sp) };
    xlog_start!(E, "PANIC sp=0x%08x stack:", sp);
    let mut found = 0;
    for i in 0..512u32 {
        let a = sp + 4 * i;
        if a >= 0x3FFE_0000 {
            break;
        }
        let w = unsafe { (a as *const u32).read_volatile() };
        let pc = (w & 0x3FFF_FFFF) | 0x4000_0000;
        if w >> 30 != 0 && (0x4007_8000..0x400B_8000).contains(&pc) {
            say!(" %08x", pc);
            found += 1;
            if found == 24 {
                break;
            }
        }
    }
    xlog_end!();
    if let Some(l) = info.location() {
        xlog_start!(E, "PANIC at line %u col %u file ", l.line(), l.column());
        rom::put(l.file());
        xlog_end!();
    }
    fail_reset()
}
