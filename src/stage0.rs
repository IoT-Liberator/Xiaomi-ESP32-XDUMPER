//! The image's entry point (`ENTRY(xdump_stage0)` in ld/xdump_link.x). The stock bootloader jumps
//! here right after loading the image. Before the Rust runtime (.bss, interrupts, esp-hal) exists:
//! - stage 1 copies the staged code into SRAM1 (see ld/xdump_memory.x);
//! - stage 0, using only mask-ROM flash routines, makes otadata select the other (Xiaomi) slot.
//!   From then on any reset, panic, hang caught by the watchdog, or power cut boots Xiaomi.
//! Then it enters the normal runtime (`Reset` of xtensa-lx-rt).
//!
//! Rules here: no statics (.bss is not zeroed yet), stack only (the bootloader's). Until stage 1
//! has run, only `.xdump_boot` code exists: the entry calls nothing else before it.

use crate::otasel::{self, FlashOps};

type RomRead = unsafe extern "C" fn(u32, *mut u32, i32) -> i32;
type RomErase = unsafe extern "C" fn(u32) -> i32;
type RomWrite = unsafe extern "C" fn(u32, *const u32, i32) -> i32;
type RomUnlock = unsafe extern "C" fn() -> i32;

// ESP32 mask ROM (same in rev0..rev3; used on the bench by the serial dumper).
const SPI_READ: usize = 0x4006_2ed8;
const SPI_ERASE_SECTOR: usize = 0x4006_2ccc;
const SPI_WRITE: usize = 0x4006_2d50;
const SPI_UNLOCK: usize = 0x4006_28b0;

// Flash through the mask ROM. Both flash caches are off for the whole run (`caches_off`): nothing
// is mapped from flash, and the cache memory blocks hold our code (0x40078000) or must stay idle.
// In `.xdump_boot`, so the probe can use them before stage 1.

#[unsafe(link_section = ".xdump_boot")]
#[inline(never)]
pub fn rom_read(addr: u32, buf: *mut u32, len: u32) -> i32 {
    unsafe { (core::mem::transmute::<usize, RomRead>(SPI_READ))(addr, buf, len as i32) }
}

#[unsafe(link_section = ".xdump_boot")]
#[inline(never)]
pub fn rom_unlock() -> i32 {
    unsafe { (core::mem::transmute::<usize, RomUnlock>(SPI_UNLOCK))() }
}

#[unsafe(link_section = ".xdump_boot")]
#[inline(never)]
pub fn rom_erase(addr: u32) -> i32 {
    unsafe { (core::mem::transmute::<usize, RomErase>(SPI_ERASE_SECTOR))(addr >> 12) }
}

#[unsafe(link_section = ".xdump_boot")]
#[inline(never)]
pub fn rom_write(addr: u32, buf: *const u32, len: u32) -> i32 {
    unsafe { (core::mem::transmute::<usize, RomWrite>(SPI_WRITE))(addr, buf, len as i32) }
}

const DPORT_PRO_CACHE_CTRL: *mut u32 = 0x3FF0_0040 as *mut u32;
const DPORT_APP_CACHE_CTRL: *mut u32 = 0x3FF0_0058 as *mut u32;
const DPORT_PRO_DCACHE_DBUG0: *const u32 = 0x3FF0_03F0 as *const u32;
const DPORT_APP_DCACHE_DBUG0: *const u32 = 0x3FF0_0418 as *const u32;
const CACHE_ENABLE: u32 = 1 << 3;

/// Turns both CPUs' flash caches off (each after it is idle, as ESP-IDF's cache_ll does), so that
/// SRAM0 block 1 (0x40078000, the APP cache pool) is plain IRAM whatever the cache mux mode, and
/// so that no fetch through the cache can meet an erased or rewritten slot. Register writes only.
#[inline(always)]
fn caches_off() {
    for (ctrl, dbug) in [
        (DPORT_PRO_CACHE_CTRL, DPORT_PRO_DCACHE_DBUG0),
        (DPORT_APP_CACHE_CTRL, DPORT_APP_DCACHE_DBUG0),
    ] {
        unsafe {
            if ctrl.read_volatile() & CACHE_ENABLE != 0 {
                let mut spins = 0u32;
                while (dbug.read_volatile() >> 7) & 0xFFF != 1 && spins < 1_000_000 {
                    spins += 1;
                }
                ctrl.write_volatile(ctrl.read_volatile() & !CACHE_ENABLE);
                let _ = ctrl.read_volatile();
            }
        }
    }
}

/// Write paths, tried in this order on a scratch sector before otadata is touched.
pub const WRITER_NONE: u32 = 0;
pub const WRITER_ROM: u32 = 1;
/// The ROM routines after the ROM's status-register unlock.
pub const WRITER_ROM_UNLOCKED: u32 = 2;
/// Our own SPI1 driver (src/spi1.rs).
pub const WRITER_SPI1: u32 = 3;

/// Erase/write of one sector through `writer`, interrupts masked. Returns the driver's status
/// (0 = ok, 1 = error, 2 = timeout, -1 = no writer).
pub fn raw_erase(writer: u32, addr: u32) -> i32 {
    masked(|| match writer {
        WRITER_ROM | WRITER_ROM_UNLOCKED => rom_erase(addr),
        WRITER_SPI1 => crate::spi1::erase_sector(addr),
        _ => -1,
    })
}

pub fn raw_write(writer: u32, addr: u32, w: &[u32]) -> i32 {
    masked(|| match writer {
        WRITER_ROM | WRITER_ROM_UNLOCKED => rom_write(addr, w.as_ptr(), (w.len() * 4) as u32),
        WRITER_SPI1 => crate::spi1::program(addr, w.as_ptr(), w.len()),
        _ => -1,
    })
}

/// Runs `f` with interrupts masked (stage 0 runs masked anyway; the runtime does not).
fn masked<R>(f: impl FnOnce() -> R) -> R {
    let ps: u32;
    unsafe { core::arch::asm!("rsil {0}, 15", out(reg) ps) };
    let r = f();
    unsafe { core::arch::asm!("wsr.ps {0}", "rsync", in(reg) ps) };
    r
}

/// Stage 0's flash: reads through the ROM, erase/write through the chosen writer. Every failing
/// call and every write is printed with its status, since a failure here is otherwise invisible.
struct StageFlash {
    writer: u32,
}

impl FlashOps for StageFlash {
    fn read(&mut self, addr: u32, w: &mut [u32]) -> bool {
        let rc = rom_read(addr, w.as_mut_ptr(), (w.len() * 4) as u32);
        if rc != 0 {
            xlog!(
                E,
                "ROM read 0x%x+%u failed: rc %d",
                addr,
                (w.len() * 4) as u32,
                rc
            );
        }
        rc == 0
    }
    unsafe fn erase_sector(&mut self, addr: u32) -> bool {
        let rc = raw_erase(self.writer, addr);
        if self.writer == WRITER_NONE {
            if cfg!(feature = "probe") {
                xlog!(I, "probe build: erase 0x%x skipped", addr);
            } else {
                xlog!(W, "erase 0x%x refused: no proven write path", addr);
            }
        } else if rc != 0 {
            xlog!(
                E,
                "erase 0x%x failed: writer %u rc %d",
                addr,
                self.writer,
                rc
            );
        } else {
            xlog!(I, "erased 0x%x (writer %u)", addr, self.writer);
        }
        rc == 0
    }
    unsafe fn write(&mut self, addr: u32, w: &[u32]) -> bool {
        let rc = raw_write(self.writer, addr, w);
        if self.writer == WRITER_NONE {
            if cfg!(feature = "probe") {
                xlog!(I, "probe build: write 0x%x skipped", addr);
            } else {
                xlog!(W, "write 0x%x refused: no proven write path", addr);
            }
        } else if rc != 0 {
            xlog!(
                E,
                "write 0x%x+%u failed: writer %u rc %d",
                addr,
                (w.len() * 4) as u32,
                self.writer,
                rc
            );
        } else {
            xlog!(
                I,
                "wrote 0x%x+%u (writer %u)",
                addr,
                (w.len() * 4) as u32,
                self.writer
            );
        }
        rc == 0
    }
    fn feed(&mut self) {
        crate::rom::wdt_feed();
    }
}

/// The first write path that passes the scratch test on the last sector of our slot, or
/// WRITER_NONE. The flash status register is printed first (our driver's RDSR).
fn choose_writer(this: u32, slot_size: u32) -> u32 {
    let sector = this + slot_size - otasel::SECTOR;
    let sr = crate::spi1::read_sr().map_or(-1, |v| v as i32);
    xlog!(
        I,
        "flash status 0x%x, testing write paths on scratch sector 0x%x",
        sr,
        sector
    );
    for writer in [WRITER_ROM, WRITER_ROM_UNLOCKED, WRITER_SPI1] {
        if writer == WRITER_ROM_UNLOCKED {
            let rc = masked(rom_unlock);
            let sr = crate::spi1::read_sr().map_or(-1, |v| v as i32);
            xlog!(I, "ROM unlock rc %d, flash status 0x%x", rc, sr);
        }
        let ok = otasel::scratch_test(&mut StageFlash { writer }, sector);
        if ok {
            xlog!(I, "write path %u passed the scratch test", writer);
        } else {
            xlog!(W, "write path %u failed the scratch test", writer);
        }
        if ok {
            return writer;
        }
    }
    WRITER_NONE
}

/// Fallback when otadata cannot be used: this image destroys itself. It knows where it is (the
/// one 64 KiB boundary holding it) and how long it is, so it needs no partition table. First the
/// first 32 bytes go to zero (NOR flash: 1 -> 0 needs no erase, so a power cut leaves either the
/// old header or a dead one): from then on the bootloader rejects this slot and boots the other
/// valid image. Then every sector of the image is erased, the header's last, leaving no trace.
/// Only if another valid app image exists (else nothing would boot).
fn self_destruct(rep: &mut Stage0Report) {
    unsafe extern "C" {
        static g_rom_flashchip: [u32; 2]; // device_id, chip_size
    }
    let size = unsafe { core::ptr::read_volatile(&raw const g_rom_flashchip)[1] }
        .clamp(0x10_0000, 0x100_0000);
    let mut f = StageFlash {
        writer: WRITER_NONE,
    };
    let this = if rep.this != 0 {
        Some(rep.this)
    } else {
        otasel::scan_self(&mut f, size)
    };
    let Some(this) = this else {
        xlog!(
            E,
            "self-destruct: this image is not at exactly one 64 KiB boundary: nothing written"
        );
        return;
    };
    if rep.boots == 0 {
        let st = crate::persist::begin(crate::persist::key(this));
        rep.boots = st.boots;
        rep.panic_step = st.panic_step;
        if st.boots >= 4 {
            xlog!(
                E,
                "three boots without success: giving up, halted (power cycle to retry)"
            );
            crate::rom::halt();
        }
    }
    let own_len = otasel::image_size(&mut f, this, size - this).unwrap_or(0);
    let Some((other, len)) = otasel::scan_other_image(&mut f, size, this) else {
        xlog!(
            E,
            "self-destruct: no other valid app image in flash: this image stays (nothing else would boot)"
        );
        return;
    };
    xlog!(
        W,
        "self-destruct: otadata unusable; destroying this image (0x%x, %u bytes), the bootloader then boots 0x%x (%u bytes)",
        this,
        own_len,
        other,
        len
    );
    crate::rom::wdt_arm(crate::rom::WDT_DEADMAN);
    let zero = [0u32; 8];
    let mut back = [0u32; 8];
    let mut used = WRITER_NONE;
    for writer in [WRITER_ROM, WRITER_ROM_UNLOCKED, WRITER_SPI1] {
        if writer == WRITER_ROM_UNLOCKED {
            let _ = masked(rom_unlock);
        }
        let rc = raw_write(writer, this, &zero);
        if f.read(this, &mut back) && back == zero {
            xlog!(I, "self-destruct: header zeroed (writer %u)", writer);
            used = writer;
            break;
        }
        xlog!(
            W,
            "self-destruct: writer %u left the header as it was (rc %d)",
            writer,
            rc
        );
    }
    if used == WRITER_NONE {
        xlog!(E, "self-destruct: no write path could zero the header");
        return;
    }
    (
        rep.status,
        rep.detail,
        rep.writer,
        rep.this,
        rep.other,
        rep.other_len,
    ) = (SELF_DESTRUCTED, 0, used, this, other, len);
    // The rest of the image, last sector first, the header's sector at the end.
    let mut left = 0;
    let mut sec = (own_len.max(1) - 1) & !(otasel::SECTOR - 1);
    loop {
        crate::rom::wdt_feed();
        let at = this + sec;
        let ok = [used, WRITER_SPI1, WRITER_ROM_UNLOCKED]
            .iter()
            .any(|&w| raw_erase(w, at) == 0 && f.read(at, &mut back) && back == [u32::MAX; 8]);
        if !ok {
            left += 1;
        }
        if sec == 0 {
            break;
        }
        sec -= otasel::SECTOR;
    }
    if left == 0 {
        xlog!(
            I,
            "self-destruct: all %u bytes of this image erased",
            own_len
        );
    } else {
        xlog!(
            W,
            "self-destruct: %u sector(s) could not be erased (the dead header still stops the bootloader)",
            left
        );
    }
}

/// Relocation table for stage 1, patched into the image by `tools/mkimage.py`: the code above
/// 0x400A0000 (SRAM1, which the bootloader cannot load) is staged in free DRAM; each entry is
/// `[staged DRAM source, IRAM destination, length]`, word-aligned.
#[repr(C)]
pub struct Reloc {
    magic: u32,
    count: u32,
    entries: [[u32; 3]; 4],
}
pub const RELOC_MAGIC: u32 = 0x584C_4552; // "RELX"

#[unsafe(no_mangle)]
#[unsafe(link_section = ".data.xdump_reloc")]
pub static mut XDUMP_RELOC: Reloc = Reloc {
    magic: 0,
    count: 0,
    entries: [[0; 3]; 4],
};

/// What stage 0 did, for the runtime (`.noinit`: survives the .bss zeroing that follows).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Stage0Report {
    pub magic: u32,
    pub status: i32,
    pub detail: i32,
    pub this: u32,
    pub other: u32,
    pub seq: [u32; 2],
    pub new_seq: u32,
    pub other_len: u32,
    /// Write path stage 0 proved and used (WRITER_*), for the runtime's copy.
    pub writer: u32,
    /// Boot number of this attempt (persist), and the step that failed in the previous boot.
    pub boots: u32,
    pub panic_step: u32,
}
const REPORT_MAGIC: u32 = 0x5330_5250; // "PRS0"

#[unsafe(link_section = ".noinit.xdump_stage0")]
static mut STAGE0_REPORT: core::mem::MaybeUninit<Stage0Report> = core::mem::MaybeUninit::uninit();

/// The stage 0 report, if stage 0 ran in this boot.
pub fn report() -> Option<Stage0Report> {
    let r = unsafe { core::ptr::read_volatile(core::ptr::addr_of!(STAGE0_REPORT)).assume_init() };
    (r.magic == REPORT_MAGIC).then_some(r)
}

/// Stage 1: copy the staged code into place. Runs first, from `.xdump_boot` (IRAM the bootloader
/// loaded), and calls nothing (tools/mkimage.py checks this in the disassembly).
/// Returns false if the table is missing or malformed; then no staged code may run.
#[unsafe(link_section = ".xdump_boot")]
#[inline(never)]
fn stage1() -> bool {
    unsafe {
        let t = core::ptr::addr_of!(XDUMP_RELOC) as *const u32;
        if t.read_volatile() != RELOC_MAGIC {
            return false;
        }
        let n = t.add(1).read_volatile();
        if n > 4 {
            return false;
        }
        let mut i = 0;
        while i < n {
            let e = t.add(2 + 3 * i as usize);
            let mut src = e.read_volatile() as *const u32;
            let mut dst = e.add(1).read_volatile() as *mut u32;
            let end = (dst as u32 + e.add(2).read_volatile()) as *mut u32;
            while dst < end {
                dst.write_volatile(src.read_volatile());
                src = src.add(1);
                dst = dst.add(1);
            }
            i += 1;
        }
        core::arch::asm!("memw", "isync");
        true
    }
}

unsafe extern "C" {
    fn Reset() -> !;
}

/// Image entry point (ld/xdump_link.x). Arms a watchdog, runs stage 1, then stage 0, then Reset.
#[unsafe(no_mangle)]
#[unsafe(link_section = ".xdump_boot")]
pub extern "C" fn xdump_stage0() -> ! {
    // No interrupt may be taken while the vectors, caches and staged code change under it (the
    // runtime's Reset masks them again and esp-hal sets up its own).
    unsafe { core::arch::asm!("rsil {0}, 15", out(reg) _) };
    // A hang from here on resets the chip and boots this image again, keeping `persist` (which
    // limits how often). Stage 0 re-arms with a full RTC reset around the otadata write.
    crate::rom::wdt_arm_keep(crate::rom::WDT_DEADMAN);
    caches_off();
    #[cfg(feature = "probe")]
    probe::run(0);
    if !stage1() {
        // Without the SRAM1 code nothing else can run. Stop: the watchdog resets in ~20 s.
        loop {
            core::hint::spin_loop();
        }
    }
    stage0_main()
}

fn status_code(s: otasel::Status) -> (i32, i32) {
    match s {
        otasel::Status::Selected => (0, 0),
        otasel::Status::AlreadyOther => (1, 0),
        otasel::Status::BadTable => (-1, 0),
        otasel::Status::SelfUnknown => (-2, 0),
        otasel::Status::OtherInvalid(e) => (-3, e),
        otasel::Status::WriteFailed => (-4, 0),
        otasel::Status::OtadataUnreadable => (-5, 0),
        otasel::Status::SeqOverflow => (-6, 0),
    }
}

/// Stage 0 status codes beyond otasel's.
/// otadata could not be used (table not usable, own slot unknown, otadata unreadable): this image
/// destroyed itself instead (`self_destruct`), so the bootloader falls back to the other valid
/// image. Like 0, any reset from then on boots Xiaomi.
pub const SELF_DESTRUCTED: i32 = 2;
pub const NO_WRITER: i32 = -7;
pub const WRITES_SKIPPED: i32 = -8;

#[inline(never)]
fn stage0_main() -> ! {
    say!("\r\n");
    xlog!(I, "XDUMP-BLE stage 0 start");
    #[cfg(feature = "probe")]
    probe::finish();

    let mut rep = Stage0Report {
        magic: REPORT_MAGIC,
        status: -2,
        detail: 0,
        this: 0,
        other: 0,
        seq: [u32::MAX; 2],
        new_seq: 0,
        other_len: 0,
        writer: WRITER_NONE,
        boots: 0,
        panic_step: 0,
    };
    // Reads only, until a writer has been proven.
    let mut probe_flash = StageFlash {
        writer: WRITER_NONE,
    };
    // Flash encryption (FLASH_CRYPT_CNT, EFUSE_BLK0_RDATA0 bits 20..26, odd = on): raw reads see
    // ciphertext, so our own slot is the one otadata booted and the other image cannot be checked.
    let encrypted =
        (unsafe { (0x3FF5_A000 as *const u32).read_volatile() } >> 20 & 0x7F).count_ones() % 2 == 1;
    let lay = otasel::layout(&mut probe_flash);
    match lay {
        Some(l) => {
            xlog!(
                I,
                "partitions (table at 0x%x): otadata 0x%x, %u OTA slots",
                l.table,
                l.otadata,
                l.n as u32
            );
            for i in 0..l.n {
                xlog!(I, "  ota_%u 0x%x+0x%x", i as u32, l.slot[i], l.size[i]);
            }
        }
        None => xlog!(E, "partition table: no usable otadata + ota_0 + ota_1"),
    }
    let found = if encrypted {
        xlog!(
            W,
            "flash encryption is on: own slot from otadata, no image checks, no copy"
        );
        otasel::booted_slot(&mut probe_flash)
    } else {
        otasel::find_self(&mut probe_flash)
    };
    if let (Some(this), Some(lay)) = (found, lay) {
        rep.this = this;
        let st = crate::persist::begin(crate::persist::key(this));
        rep.boots = st.boots;
        rep.panic_step = st.panic_step;
        if st.panic_step != 0 {
            xlog!(
                W,
                "boot %u of this attempt; the last one died in step %u",
                st.boots,
                st.panic_step
            );
        } else {
            xlog!(I, "boot %u of this attempt", st.boots);
        }
        if st.boots >= 4 {
            xlog!(
                E,
                "three boots without success: giving up, halted (power cycle to retry)"
            );
            crate::rom::halt();
        }
        let writer = if st.boots == 1 && !cfg!(feature = "probe") {
            choose_writer(this, lay.size_of(this))
        } else {
            WRITER_NONE
        };
        // With no writer, the checks still run (and fill the report); the write is refused.
        if writer != WRITER_NONE {
            // From the otadata write on, the next boot may be Xiaomi's: no watchdog may survive
            // into it.
            crate::rom::wdt_arm(crate::rom::WDT_DEADMAN);
        }
        let r = otasel::select_other(&mut StageFlash { writer }, this, encrypted);
        (rep.status, rep.detail) = status_code(r.status);
        if st.boots > 1 && r.status == otasel::Status::WriteFailed {
            // It would have written: boots after the first only dump.
            rep.status = WRITES_SKIPPED;
        } else if writer == WRITER_NONE && r.status == otasel::Status::WriteFailed {
            rep.status = NO_WRITER;
        }
        rep.writer = writer;
        rep.other = r.other;
        rep.seq = r.seq;
        rep.new_seq = r.new_seq;
        rep.other_len = r.other_len;
    }
    if !cfg!(feature = "probe") && !encrypted && matches!(rep.status, -1 | -2 | -5 | -6) {
        self_destruct(&mut rep);
    }
    unsafe {
        core::ptr::addr_of_mut!(STAGE0_REPORT).write_volatile(core::mem::MaybeUninit::new(rep))
    };
    xlog!(
        I,
        "slots: ours 0x%x, Xiaomi 0x%x (%u bytes); otadata seq 0x%x,0x%x -> 0x%x",
        rep.this,
        rep.other,
        rep.other_len,
        rep.seq[0],
        rep.seq[1],
        rep.new_seq
    );
    match rep.status {
        0 => xlog!(
            I,
            "stage 0: otadata now selects Xiaomi (write path %u)",
            rep.writer
        ),
        1 => xlog!(I, "stage 0: otadata already selects Xiaomi"),
        SELF_DESTRUCTED => xlog!(
            I,
            "stage 0: this image destroyed itself: the bootloader now boots Xiaomi (write path %u)",
            rep.writer
        ),
        WRITES_SKIPPED => xlog!(
            W,
            "stage 0: repeat boot of this attempt, writes skipped: dump only"
        ),
        NO_WRITER if cfg!(feature = "probe") => {
            xlog!(I, "stage 0: probe build, otadata left as it is: dump only")
        }
        NO_WRITER => xlog!(
            W,
            "stage 0: no write path passed, nothing written: dump only"
        ),
        _ => xlog!(
            E,
            "stage 0: status %d/%d, otadata untouched",
            rep.status,
            rep.detail
        ),
    }
    // Let UART0 drain before the runtime starts: esp-hal's clock setup garbled the tail of this
    // line on the bench (2026-12-08).
    crate::rom::uart_flush();
    unsafe { Reset() }
}

/// `--features probe`: a test image that never touches otadata. It erases, writes and reads back
/// the last sector of our own slot with each write path, before stage 1 (phase 0), after it
/// (phase 1) and after the ROM's unlock (phase 2), prints one line per test, then runs on with
/// every write refused.
#[cfg(feature = "probe")]
mod probe {
    use super::*;

    /// Our slot, by the app descriptor's project name, with ROM reads only (before stage 1 the
    /// otasel code is not in place yet).
    #[unsafe(link_section = ".xdump_boot")]
    #[inline(never)]
    fn own_slot() -> u32 {
        let mut w = [0u32; 3];
        for slot in [otasel::SLOT0, otasel::SLOT1] {
            if rom_read(slot + 0x20 + 48, w.as_mut_ptr(), 12) == 0
                && w[0] == u32::from_le_bytes(*b"ble-")
                && w[1] == u32::from_le_bytes(*b"dump")
                && w[2] & 0x00FF_FFFF == u32::from_le_bytes(*b"er\0\0")
            {
                return slot;
            }
        }
        0
    }

    #[unsafe(link_section = ".xdump_boot")]
    #[inline(never)]
    fn test(phase: u32, writer: u32, sector: u32) {
        let mut w = [0u32; 8];
        let mut pat = [0u32; 8];
        let mut i = 0;
        while i < 8 {
            pat[i] = 0x5844_0000 | phase << 12 | writer << 8 | i as u32;
            i += 1;
        }
        let rc_e = if writer == WRITER_SPI1 {
            crate::spi1::erase_sector(sector)
        } else {
            rom_erase(sector)
        };
        let rc_r1 = rom_read(sector, w.as_mut_ptr(), 32);
        let mut blank = 1;
        let mut i = 0;
        while i < 8 {
            if w[i] != u32::MAX {
                blank = 0;
            }
            i += 1;
        }
        let rc_w = if writer == WRITER_SPI1 {
            crate::spi1::program(sector, pat.as_ptr(), 8)
        } else {
            rom_write(sector, pat.as_ptr(), 32)
        };
        let rc_r2 = rom_read(sector, w.as_mut_ptr(), 32);
        let mut same = 1;
        let mut i = 0;
        while i < 8 {
            if w[i] != pat[i] {
                same = 0;
            }
            i += 1;
        }
        let sr = match crate::spi1::read_sr() {
            Some(v) => v as i32,
            None => -1,
        };
        xlog!(
            I,
            "probe phase %u writer %u: erase=%d read=%d blank=%d write=%d read=%d match=%d sr1=0x%x",
            phase,
            writer,
            rc_e,
            rc_r1,
            blank,
            rc_w,
            rc_r2,
            same,
            sr,
        );
    }

    #[unsafe(link_section = ".xdump_boot")]
    #[inline(never)]
    pub fn run(phase: u32) {
        let slot = own_slot();
        let sr = match crate::spi1::read_sr() {
            Some(v) => v as i32,
            None => -1,
        };
        let dummy = unsafe { (0x3FFA_E290 as *const u32).read_volatile() };
        let ctrl = unsafe { (0x3FF4_2008 as *const u32).read_volatile() };
        xlog!(
            I,
            "probe phase %u: slot 0x%x sr1=0x%x spi1_ctrl=0x%08x dummy_len_plus=0x%08x",
            phase,
            slot,
            sr,
            ctrl,
            dummy
        );
        if slot == 0 {
            return;
        }
        let sector = slot + otasel::SLOT_SIZE - otasel::SECTOR;
        test(phase, WRITER_ROM, sector);
        test(phase, WRITER_SPI1, sector);
        crate::rom::wdt_feed();
    }

    /// After stage 1: phase 1, the ROM unlock, phase 2. Then stage 0 goes on with every flash
    /// write refused (otadata untouched, status −7) and the runtime runs dump-only, so the probe
    /// also shows how the runtime fares.
    pub fn finish() {
        run(1);
        let rc = rom_unlock();
        xlog!(I, "probe: ROM unlock rc %d", rc);
        run(2);
        xlog!(I, "probe done; stage 0 continues with writes refused");
    }
}
