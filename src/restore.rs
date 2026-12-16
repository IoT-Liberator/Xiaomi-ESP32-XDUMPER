//! Replacing our own slot with the Xiaomi image, and hashing flash. Generic over [`FlashOps`] so the
//! host tests run the same code on synthetic flash.

use crate::otasel::{FlashOps, SECTOR};
use crate::sha256::Sha256;

/// Result of replacing our own slot with the Xiaomi image (value sent in the INFO record).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(i32)]
pub enum CopyStatus {
    Done = 0,
    /// Stage 0 did not leave otadata on the other slot, or the re-check failed: nothing erased.
    Skipped = 1,
    EraseFailed = -1,
    WriteFailed = -2,
    /// Read-back differs from the source.
    VerifyFailed = -3,
    /// SHA-256 of the copy differs from the hash stored in the image.
    HashFailed = -4,
}

pub fn bytes(w: &[u32]) -> &[u8] {
    unsafe { core::slice::from_raw_parts(w.as_ptr() as *const u8, w.len() * 4) }
}

/// Erases our whole slot and copies the Xiaomi image (`len` bytes at `other`) over it, header
/// sector last, so a copy cut short leaves no valid image in our slot (otadata already points at
/// `other`). Every sector is verified by read-back, then the image's own SHA-256.
pub fn replace_self<T: FlashOps>(
    f: &mut T,
    this: u32,
    other: u32,
    len: u32,
    feed: &mut dyn FnMut(),
) -> CopyStatus {
    let size = crate::otasel::layout(f).map_or(0, |l| l.size_of(this));
    #[cfg(feature = "matter")]
    if len.saturating_add(crate::matter::SIGNATURE_BYTES) > size {
        return CopyStatus::Skipped;
    }
    if size == 0 || len > size {
        return CopyStatus::Skipped;
    }
    let mut buf = [0u32; (SECTOR / 4) as usize];
    let mut back = [0u32; 256];

    // 1. Erase the whole slot, first sector (our header) first.
    let mut a = this;
    while a < this + size {
        feed();
        // SAFETY: nothing is mapped from flash; this image runs from RAM.
        if !unsafe { f.erase_sector(a) } {
            return CopyStatus::EraseFailed;
        }
        a += SECTOR;
    }

    // 2. Copy sectors 1..n, then sector 0.
    #[cfg(feature = "matter")]
    let n = crate::matter::copied_sectors(len);
    #[cfg(not(feature = "matter"))]
    let n = len.div_ceil(SECTOR);
    for s in (1..n).chain(0..1) {
        feed();
        let off = s * SECTOR;
        if !f.read(other + off, &mut buf) {
            return CopyStatus::WriteFailed;
        }
        // SAFETY: as above.
        if !unsafe { f.write(this + off, &buf) } {
            return CopyStatus::WriteFailed;
        }
        for (i, part) in buf.chunks(back.len()).enumerate() {
            let at = this + off + (i * back.len() * 4) as u32;
            if !f.read(at, &mut back) || back[..] != part[..] {
                return CopyStatus::VerifyFailed;
            }
        }
    }

    // 3. The image's own SHA-256 (last 32 bytes, when its header says it carries one; byte 23).
    let mut hdr = [0u32; 6];
    if !f.read(this, &mut hdr) {
        return CopyStatus::VerifyFailed;
    }
    if hdr[5] >> 24 == 1 {
        let body = len - 32; // the checksum byte ends a 16-byte block, so this is aligned
        let (digest, errors) = sha256_range(f, this, body, feed);
        let mut stored = [0u32; 8];
        if errors != 0 || !f.read(this + body, &mut stored) || bytes(&stored) != &digest[..] {
            return CopyStatus::HashFailed;
        }
    }
    CopyStatus::Done
}

/// Reads with up to three attempts.
pub fn read_retry<T: FlashOps>(f: &mut T, addr: u32, w: &mut [u32]) -> bool {
    (0..3).any(|_| f.read(addr, w))
}

/// SHA-256 of `len` bytes of flash from `addr` (both multiples of 4), and the number of 4 KiB
/// blocks that could not be read (hashed as 0xEE). Any error makes the hash worthless as proof of
/// a good dump, so callers must report it, never hide it.
pub fn sha256_range<T: FlashOps>(
    f: &mut T,
    addr: u32,
    len: u32,
    feed: &mut dyn FnMut(),
) -> ([u8; 32], u32) {
    let mut errors = 0;
    let mut h = Sha256::new();
    let mut buf = [0u32; 256]; // read in 1 KiB pieces: the main stack is small
    let mut done = 0;
    while done < len {
        feed();
        let block_end = (done + 4096).min(len);
        let mut bad = false;
        while done < block_end {
            let n = (block_end - done).min(1024);
            let w = &mut buf[..(n as usize).div_ceil(4)];
            if !read_retry(f, addr + done, w) {
                w.fill(0xEEEE_EEEE);
                bad = true;
            }
            h.update(&bytes(w)[..n as usize]);
            done += n;
        }
        errors += bad as u32;
    }
    (h.finalize(), errors)
}
