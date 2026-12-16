//! Validate the previous signed Matter app before its slot is selected for return.
//! The backup itself covers the complete post-restoration flash snapshot.
use crate::otasel::{self, FlashOps, SECTOR, SLOT_SIZE, SLOT0, SLOT1};
use crate::restore::{bytes, read_retry};
pub const SIGNATURE_BYTES: u32 = 68;
const PROJECTS: &[&[u8]] = &[
    b"airpurifier_3h_matter\0",
    b"airpurifier_meb1_matter\0",
    b"airpurifier_mb5_matter\0",
    b"airpurifier_vb4_matter\0",
    b"airpurifier_za1_matter\0",
    b"robot_rvc_matter\0",
];

/// Stage 0 measured the application through its SHA-256. Include its IDF v1 signature.
/// This checks the image layout. Cryptographic verification is done by the host.
pub fn source<T: FlashOps>(
    flash: &mut T,
    this: u32,
    other: u32,
    length: u32,
) -> Option<(u32, u32)> {
    let layout = otasel::layout(flash)?;
    let total = length.checked_add(SIGNATURE_BYTES)?;
    if layout.n != 2
        || layout.slot[..2] != [SLOT0, SLOT1]
        || layout.size[..2] != [SLOT_SIZE; 2]
        || !matches!((this, other), (SLOT0, SLOT1) | (SLOT1, SLOT0))
        || length < 288
        || !length.is_multiple_of(16)
        || total > SLOT_SIZE
        || otasel::booted_slot(flash) != Some(other)
    {
        return None;
    }
    let mut desc = [0u32; 28];
    let mut signature = [0u32; 17];
    if !read_retry(flash, other, &mut desc)
        || bytes(&desc)[23] != 1
        || desc[8] != 0xABCD_5432
        || !PROJECTS
            .iter()
            .any(|name| bytes(&desc)[80..].starts_with(name))
        || !read_retry(flash, other + length, &mut signature)
        || signature[0] != 0
        || signature[1..].iter().all(|v| *v == u32::MAX)
    {
        return None;
    }
    Some((other, total))
}
pub const fn copied_sectors(length: u32) -> u32 {
    (length + SIGNATURE_BYTES).div_ceil(SECTOR)
}
