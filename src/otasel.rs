//! Make otadata select the other OTA slot (the Xiaomi image) so that any later reset, crash or
//! power cut boots Xiaomi again. Adapted from the original C implementation of otasel.
//!
//! The layout comes from the partition table (at 0x8000, else the first sector below 0x10000 that
//! starts with a table entry): one otadata (2 sectors) and the OTA app slots ota_0..ota_N-1
//! (2 <= N <= 16), wherever they are and whatever their sizes (the purifiers: otadata 0xD000,
//! ota_0 at 0x10000, ota_1 at 0x170000, both 0x160000). As in the bootloader, otadata selects slot
//! `(seq - 1) % N`. A table that fails any check is not used at all: stage 0 then destroys this
//! image instead (`stage0::self_destruct`), which needs no table. The bootloader boots the slot `(seq - 1) % N` of the
//! highest valid otadata entry; an entry is `seq u32 | 0xFF.. | crc32_le(UINT32_MAX, seq)` at +28.
//! This module only ever erases/writes one otadata sector, and only after checking the partition
//! table, which slot we run from, and that the other slot holds a valid image (structure, checksum, SHA-256).

use crate::sha256::Sha256;

/// Flash access the selection needs (4-byte aligned addresses and lengths).
pub trait FlashOps {
    fn read(&mut self, addr: u32, w: &mut [u32]) -> bool;
    /// # Safety
    /// The sector must not be mapped by the cache.
    unsafe fn erase_sector(&mut self, addr: u32) -> bool;
    /// # Safety
    /// The range must not be mapped by the cache.
    unsafe fn write(&mut self, addr: u32, w: &[u32]) -> bool;
    /// Called during long loops (feeds the watchdog on the device).
    fn feed(&mut self) {}
}

pub const PTABLE: u32 = 0x8000;
pub const SECTOR: u32 = 0x1000;
/// The purifiers' layout (the probe build's own-slot search and the host tests use it).
#[allow(dead_code)]
pub const OTADATA: u32 = 0xD000;
#[allow(dead_code)]
pub const SLOT0: u32 = 0x01_0000;
#[allow(dead_code)]
pub const SLOT1: u32 = 0x17_0000;
#[allow(dead_code)]
pub const SLOT_SIZE: u32 = 0x16_0000;
/// Smallest OTA slot this image accepts: itself, room after it, and the scratch sector.
const SLOT_MIN: u32 = 0x8_0000;
/// Largest flash an ESP32 addresses (16 MiB).
const FLASH_MAX: u32 = 0x100_0000;

/// What this module needs from the partition table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    /// Where the partition table is.
    pub table: u32,
    pub otadata: u32,
    /// Number of OTA slots.
    pub n: usize,
    /// ota_0..ota_{n-1} (the rest unused).
    pub slot: [u32; 16],
    pub size: [u32; 16],
}

impl Layout {
    pub fn index(&self, slot: u32) -> Option<usize> {
        self.slot[..self.n].iter().position(|&s| s == slot)
    }
    pub fn size_of(&self, slot: u32) -> u32 {
        self.index(slot).map_or(0, |i| self.size[i])
    }
}
const APPDESC_OFF: u32 = 0x20;
const APPDESC_MAGIC: u32 = 0xABCD_5432;
/// `project_name` in our esp_app_desc_t (CARGO_PKG_NAME), which identifies this image in flash.
#[cfg(feature = "matter")]
const PROJECT: &[u8] = b"xdumper-matter\0";
#[cfg(not(feature = "matter"))]
const PROJECT: &[u8] = b"ble-dumper\0";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// otadata now selects the other slot (verified by read-back).
    Selected,
    /// otadata already selected the other slot; nothing written.
    AlreadyOther,
    /// No usable otadata + ota_0 + ota_1 in the partition table; nothing written.
    BadTable,
    /// Running slot, otadata and app descriptor disagree; nothing written.
    SelfUnknown,
    /// Other slot fails the image check; nothing written.
    OtherInvalid(i32),
    /// Erase, write or read-back failed.
    WriteFailed,
    /// An otadata sector could not be read; nothing written.
    OtadataUnreadable,
    /// The otadata sequence number is too close to wrapping; nothing written.
    SeqOverflow,
}

#[derive(Debug, Clone, Copy)]
pub struct Report {
    pub status: Status,
    #[allow(dead_code)]
    pub this: u32,
    pub other: u32,
    pub seq: [u32; 2],
    pub new_seq: u32,
    pub other_len: u32,
}

pub fn crc32(mut crc: u32, data: &[u8]) -> u32 {
    crc = !crc;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg());
        }
    }
    !crc
}

pub fn otadata_crc(seq: u32) -> u32 {
    crc32(0xFFFF_FFFF, &seq.to_le_bytes())
}

struct F<'a, T: FlashOps>(&'a mut T);

impl<T: FlashOps> F<'_, T> {
    fn read(&mut self, addr: u32, w: &mut [u32]) -> bool {
        self.0.read(addr, w)
    }
    fn word(&mut self, addr: u32) -> Option<u32> {
        let mut w = [0u32; 1];
        self.read(addr, &mut w).then_some(w[0])
    }
}

fn bytes(w: &[u32]) -> &[u8] {
    unsafe { core::slice::from_raw_parts(w.as_ptr() as *const u8, w.len() * 4) }
}

/// Where the partition table is: 0x8000 (ESP-IDF's default), else the first sector below 0x10000
/// whose first entry has the table magic.
fn table_addr<T: FlashOps>(f: &mut F<T>) -> Option<u32> {
    let mut a = PTABLE;
    loop {
        let mut w = [0u32; 2];
        // Magic, type app/data, sector-aligned offset: not just two lucky bytes of bootloader code.
        if f.read(a, &mut w)
            && w[0] & 0xFFFF == 0x50AA
            && (w[0] >> 16 & 0xFF) <= 1
            && w[1] % SECTOR == 0
        {
            return Some(a);
        }
        a = if a == PTABLE { SECTOR } else { a + SECTOR };
        if a == PTABLE {
            a += SECTOR;
        }
        if a >= 0x1_0000 {
            return None;
        }
    }
}

/// The partition table's otadata and its OTA slots. None (nothing may be written) unless: exactly
/// one otadata of 2 sectors, OTA app slots ota_0..ota_{N-1} with none missing (N >= 2), everything
/// sector aligned, inside 16 MiB, past the table, slots of at least `SLOT_MIN`, and no two of them
/// overlapping. Other partitions (factory app, data) do not matter.
fn read_layout<T: FlashOps>(f: &mut F<T>) -> Option<Layout> {
    let table = table_addr(f)?;
    let mut otadata = None;
    let mut lay = Layout {
        table,
        otadata: 0,
        n: 0,
        slot: [u32::MAX; 16],
        size: [0; 16],
    };
    let mut w = [0u32; 8];
    let mut off = 0;
    while off < 0xC00 {
        if !f.read(table + off, &mut w) {
            return None;
        }
        let e = bytes(&w);
        if e[0] != 0xAA || e[1] != 0x50 {
            break;
        }
        let (ty, sub, addr, len) = (e[2], e[3], w[1], w[2]);
        let aligned = addr % SECTOR == 0
            && len % SECTOR == 0
            && addr >= table + SECTOR
            && len <= FLASH_MAX
            && addr <= FLASH_MAX - len;
        if ty == 1 && sub == 0 {
            if otadata.is_some() || len != 2 * SECTOR || !aligned {
                return None;
            }
            otadata = Some(addr);
        }
        if ty == 0 && (0x10..0x20).contains(&sub) {
            let i = (sub - 0x10) as usize;
            if lay.slot[i] != u32::MAX || !aligned || len < SLOT_MIN {
                return None;
            }
            lay.slot[i] = addr;
            lay.size[i] = len;
            lay.n += 1;
        }
        off += 32;
    }
    lay.otadata = otadata?;
    // ota_0..ota_{n-1}, none missing
    if lay.n < 2 || lay.slot[..lay.n].iter().any(|&s| s == u32::MAX) {
        return None;
    }
    let apart = |a: u32, al: u32, b: u32, bl: u32| a + al <= b || b + bl <= a;
    for i in 0..lay.n {
        if !apart(lay.otadata, 2 * SECTOR, lay.slot[i], lay.size[i]) {
            return None;
        }
        for j in i + 1..lay.n {
            if !apart(lay.slot[i], lay.size[i], lay.slot[j], lay.size[j]) {
                return None;
            }
        }
    }
    Some(lay)
}

/// The layout, for callers outside this module.
pub fn layout<T: FlashOps>(flash: &mut T) -> Option<Layout> {
    read_layout(&mut F(flash))
}

/// Structure, XOR checksum and (when the header says it carries one) the appended SHA-256 of an
/// app image, as the bootloader checks them. Returns the image length, or a negative code.
fn image_len<T: FlashOps>(f: &mut F<T>, slot: u32, slot_size: u32) -> i32 {
    let size = slot_size;
    let mut w = [0u32; 64];
    if !f.read(slot, &mut w[..6]) {
        return -1;
    }
    let b = bytes(&w);
    if b[0] != 0xE9 || b[1] == 0 || b[1] > 16 {
        return -2;
    }
    let (nseg, hash) = (b[1] as u32, b[23] == 1);
    let mut off = 24u32;
    let mut ck = 0xEFu8;
    for _ in 0..nseg {
        if off + 8 > size || !f.read(slot + off, &mut w[..2]) {
            return -3;
        }
        let len = w[1];
        off += 8;
        if len & 3 != 0 || len > size || off + len > size {
            return -4;
        }
        let mut done = 0;
        while done < len {
            let n = (len - done).min(256);
            if !f.read(slot + off + done, &mut w[..(n / 4) as usize]) {
                return -5;
            }
            ck = bytes(&w[..(n / 4) as usize]).iter().fold(ck, |a, x| a ^ x);
            done += n;
        }
        off += len;
    }
    let ck_at = off + (15 - off % 16);
    let Some(word) = f.word(slot + (ck_at & !3)) else {
        return -6;
    };
    if ck_at + 1 > size || word.to_le_bytes()[(ck_at & 3) as usize] != ck {
        return -7;
    }
    let end = ck_at + 1 + if hash { 32 } else { 0 };
    if end > size {
        return -8;
    }
    if hash {
        // ck_at + 1 ends a 16-byte block, so the body and the stored hash are word aligned.
        let body = ck_at + 1;
        let mut h = Sha256::new();
        let mut done = 0;
        while done < body {
            if done % 4096 == 0 {
                f.0.feed();
            }
            let n = (body - done).min(256);
            if !f.read(slot + done, &mut w[..(n / 4) as usize]) {
                return -9;
            }
            h.update(bytes(&w[..(n / 4) as usize]));
            done += n;
        }
        if !f.read(slot + body, &mut w[..8]) || bytes(&w[..8]) != &h.finalize()[..] {
            return -10;
        }
    }
    end as i32
}

fn is_this_image<T: FlashOps>(f: &mut F<T>, slot: u32) -> bool {
    let mut w = [0u32; 8];
    if f.word(slot + APPDESC_OFF) != Some(APPDESC_MAGIC) || !f.read(slot + APPDESC_OFF + 48, &mut w)
    {
        return false;
    }
    bytes(&w).starts_with(PROJECT)
}

/// Valid sequence number of each otadata sector (u32::MAX = no valid entry). None if a sector
/// could not be read: then nothing may be decided from it (a read error must never look like an
/// empty sector, or the sector holding the live entry could be chosen for erasing).
fn read_otadata<T: FlashOps>(f: &mut F<T>, otadata: u32) -> Option<[u32; 2]> {
    let mut seq = [u32::MAX; 2];
    let mut w = [0u32; 8];
    for (i, s) in seq.iter_mut().enumerate() {
        if !f.read(otadata + i as u32 * SECTOR, &mut w) {
            return None;
        }
        if w[0] != u32::MAX && w[7] == otadata_crc(w[0]) {
            *s = w[0];
        }
    }
    Some(seq)
}

/// (slot index otadata selects, highest seq, sector holding it). No valid entry -> ota_0.
fn active(seq: [u32; 2], n: usize) -> (u32, u32, Option<usize>) {
    let mut best: Option<(usize, u32)> = None;
    for (i, &s) in seq.iter().enumerate() {
        if s != u32::MAX && best.is_none_or(|(_, m)| s > m) {
            best = Some((i, s));
        }
    }
    match best {
        Some((i, m)) => ((m - 1) % n as u32, m, Some(i)),
        None => (0, 0, None),
    }
}

/// Makes otadata select the firmware the device ran before the OTA that brought this image: the
/// slot before ours (the updater writes the slot after the running one), or, if that holds no
/// valid image, the nearest earlier one that does. With `trust_other` (flash encryption: raw reads
/// see ciphertext, so no image can be checked) the slot before ours is taken as valid.
pub fn select_other<T: FlashOps>(flash: &mut T, this: u32, trust_other: bool) -> Report {
    let f = &mut F(flash);
    let mut r = Report {
        status: Status::BadTable,
        this,
        other: 0,
        seq: [u32::MAX; 2],
        new_seq: 0,
        other_len: 0,
    };
    let Some(lay) = read_layout(f) else { return r };
    let Some(seq) = read_otadata(f, lay.otadata) else {
        r.status = Status::OtadataUnreadable;
        return r;
    };
    r.seq = seq;
    let n = lay.n;
    let (act, max_seq, max_sector) = active(r.seq, n);
    let Some(this_idx) = lay.index(this) else {
        r.status = Status::SelfUnknown;
        return r;
    };
    if !trust_other && !is_this_image(f, this) {
        r.status = Status::SelfUnknown;
        return r;
    }
    let mut other_idx = (this_idx + n - 1) % n;
    if !trust_other {
        let mut found = None;
        let mut first_err = 0;
        for k in 1..n {
            let i = (this_idx + n - k) % n;
            if is_this_image(f, lay.slot[i]) {
                continue;
            }
            let len = image_len(f, lay.slot[i], lay.size[i]);
            if len > 0 {
                found = Some((i, len as u32));
                break;
            }
            if first_err == 0 {
                first_err = len;
            }
        }
        let Some((i, len)) = found else {
            r.other = lay.slot[other_idx];
            r.status = Status::OtherInvalid(first_err);
            return r;
        };
        other_idx = i;
        r.other_len = len;
    }
    r.other = lay.slot[other_idx];
    if act as usize != this_idx {
        // The bootloader started us although otadata selects another slot: it must have rejected
        // that one. Leave otadata alone.
        r.status = Status::AlreadyOther;
        return r;
    }

    if max_seq >= 0xFFFF_FF00 {
        r.status = Status::SeqOverflow;
        return r;
    }
    let mut seq = if max_sector.is_none() { 1 } else { max_seq + 1 };
    while (seq - 1) % n as u32 != other_idx as u32 {
        seq += 1;
    }
    // Never the sector that holds the current entry: a power cut mid-write leaves that one valid.
    let addr = lay.otadata + if max_sector == Some(0) { SECTOR } else { 0 };
    let mut entry = [u32::MAX; 8];
    entry[0] = seq;
    entry[7] = otadata_crc(seq);
    r.new_seq = seq;

    // SAFETY: otadata is never mapped by the cache.
    let ok = unsafe { f.0.erase_sector(addr) && f.0.write(addr, &entry) };
    let seq2 = read_otadata(f, lay.otadata);
    r.seq = seq2.unwrap_or([u32::MAX; 2]);
    let (act2, m2, _) = active(r.seq, n);
    r.status = if ok && seq2.is_some() && m2 == seq && act2 as usize == other_idx {
        Status::Selected
    } else {
        Status::WriteFailed
    };
    r
}

/// Erase, write a pattern and read it back on one sector: proves that a write path works before
/// it is trusted with otadata. Leaves the sector erased.
pub fn scratch_test<T: FlashOps>(flash: &mut T, sector: u32) -> bool {
    let mut w = [0u32; 8];
    let pat: [u32; 8] = core::array::from_fn(|i| 0x5844_5000 ^ (i as u32 * 0x0101_0101) ^ sector);
    // SAFETY: the scratch sector is the last one of our own slot, past our image, never mapped.
    let ok = unsafe { flash.erase_sector(sector) }
        && flash.read(sector, &mut w)
        && w.iter().all(|&x| x == u32::MAX)
        && unsafe { flash.write(sector, &pat) }
        && flash.read(sector, &mut w)
        && w == pat;
    ok && unsafe { flash.erase_sector(sector) }
}

/// App partitions are 64 KiB aligned (ESP-IDF requires it), which bounds the scans below.
const APP_ALIGN: u32 = 0x1_0000;

/// Without a usable partition table: the one 64 KiB-aligned offset in the first
/// `flash_size` bytes that holds this image. None unless exactly one does.
pub fn scan_self<T: FlashOps>(flash: &mut T, flash_size: u32) -> Option<u32> {
    let f = &mut F(flash);
    let mut found = None;
    let mut a = APP_ALIGN;
    while a < flash_size {
        if is_this_image(f, a) {
            if found.is_some() {
                return None;
            }
            found = Some(a);
        }
        a += APP_ALIGN;
    }
    found
}

/// Without a usable partition table: the first 64 KiB-aligned offset (other than `this`)
/// holding a valid app image (structure, checksum, SHA-256), and its length. The bootloader falls
/// back to such an image when the one otadata selects is invalid, so this is the proof that
/// destroying this image leaves something to boot.
pub fn scan_other_image<T: FlashOps>(
    flash: &mut T,
    flash_size: u32,
    this: u32,
) -> Option<(u32, u32)> {
    let f = &mut F(flash);
    let mut a = APP_ALIGN;
    while a < flash_size {
        if a != this && f.word(a).is_some_and(|w| w & 0xFF == 0xE9) && !is_this_image(f, a) {
            let len = image_len(f, a, flash_size - a);
            if len > 0 {
                return Some((a, len as u32));
            }
        }
        a += APP_ALIGN;
    }
    None
}

/// Length of the valid app image at `addr` (at most `max` bytes), or None.
pub fn image_size<T: FlashOps>(flash: &mut T, addr: u32, max: u32) -> Option<u32> {
    let len = image_len(&mut F(flash), addr, max);
    (len > 0).then_some(len as u32)
}

/// The slot holding this image, found by its app descriptor (a RAM-only image has no flash
/// mapping to tell). None unless exactly one slot holds it.
pub fn find_self<T: FlashOps>(flash: &mut T) -> Option<u32> {
    let f = &mut F(flash);
    let lay = read_layout(f)?;
    let mut found = None;
    for &s in &lay.slot[..lay.n] {
        if is_this_image(f, s) {
            if found.is_some() {
                return None;
            }
            found = Some(s);
        }
    }
    found
}

/// The slot otadata selects: the one the bootloader started (with flash encryption, where the app
/// descriptor cannot be read raw, that is how stage 0 knows its own slot).
pub fn booted_slot<T: FlashOps>(flash: &mut T) -> Option<u32> {
    let f = &mut F(flash);
    let lay = read_layout(f)?;
    let seq = read_otadata(f, lay.otadata)?;
    let (act, _, sector) = active(seq, lay.n);
    sector.map(|_| lay.slot[act as usize])
}

/// Re-checks, right before the own slot is erased, everything that makes erasing it safe: a usable
/// partition table, `this` holds this image, `other` does not and holds a valid image of
/// `other_len` bytes (SHA-256 included), and, if `need_otadata`, otadata selects `other`.
///
/// Erasing our slot is safe without the otadata condition too: our header sector goes first, and
/// the bootloader falls back to the other slot when the selected one holds no valid image. That
/// is the recovery when stage 0 could not write otadata (`need_otadata = false`).
pub fn safe_to_replace<T: FlashOps>(
    flash: &mut T,
    this: u32,
    other: u32,
    other_len: u32,
    need_otadata: bool,
) -> bool {
    let f = &mut F(flash);
    let Some(lay) = read_layout(f) else {
        return false;
    };
    let (Some(ti), Some(oi)) = (lay.index(this), lay.index(other)) else {
        return false;
    };
    if ti == oi || !is_this_image(f, this) || is_this_image(f, other) {
        return false;
    }
    // The Xiaomi image must fit in our slot (the slots may differ in size).
    if other_len == 0
        || other_len > lay.size[ti]
        || image_len(f, other, lay.size[oi]) != other_len as i32
    {
        return false;
    }
    if !need_otadata {
        return true;
    }
    let Some(seq) = read_otadata(f, lay.otadata) else {
        return false;
    };
    let (act, _, _) = active(seq, lay.n);
    act as usize == oi
}
