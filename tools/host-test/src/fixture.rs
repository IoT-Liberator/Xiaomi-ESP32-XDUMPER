//! In-memory test data only. The mock images contain patterned bytes, no executable code.

use super::otasel::{OTADATA, PTABLE, SECTOR, SLOT_SIZE, SLOT0, SLOT1};
use super::sha;

pub type Partition<'a> = (u8, u8, u32, u32, &'a str);

pub fn write_table(flash: &mut [u8], partitions: &[Partition<'_>]) {
    let start = PTABLE as usize;
    for (i, &(kind, subtype, offset, size, name)) in partitions.iter().enumerate() {
        let at = start + i * 32;
        let entry = &mut flash[at..at + 32];
        entry.fill(0);
        entry[..4].copy_from_slice(&[0xAA, 0x50, kind, subtype]);
        entry[4..8].copy_from_slice(&offset.to_le_bytes());
        entry[8..12].copy_from_slice(&size.to_le_bytes());
        entry[12..12 + name.len()].copy_from_slice(name.as_bytes());
    }
}

/// One mock segment with an application descriptor, XOR checksum and SHA-256.
/// The entry point and load address stay zero. The host only parses this data.
pub fn mock_image(project: &str, data_len: usize) -> Vec<u8> {
    let mut image = vec![0u8; 32 + data_len];
    image[0] = 0xE9;
    image[1] = 1;
    image[23] = 1;
    image[28..32].copy_from_slice(&(data_len as u32).to_le_bytes());
    let data = &mut image[32..];
    data[..4].copy_from_slice(&0xABCD_5432u32.to_le_bytes());
    data[48..48 + project.len()].copy_from_slice(project.as_bytes());
    for (index, byte) in data[256..].iter_mut().enumerate() {
        *byte = (index ^ (index >> 12)) as u8;
    }
    let checksum = data.iter().fold(0xEF, |sum, byte| sum ^ byte);
    image.resize(image.len() | 15, 0);
    image.push(checksum);
    image.extend(sha(&image));
    image
}

pub fn backup_case() -> (Vec<u8>, Vec<u8>) {
    let mut flash = vec![0xFF; 4 * 1024 * 1024];
    write_table(
        &mut flash,
        &[
            (1, 0, OTADATA, 2 * SECTOR, "otadata"),
            (0, 0x10, SLOT0, SLOT_SIZE, "ota_0"),
            (0, 0x11, SLOT1, SLOT_SIZE, "ota_1"),
            (1, 0x81, 0x3F8000, 0x4000, "test_data"),
        ],
    );
    // The alternate layout tests include a 1 MiB slot and a 1.25 MiB slot.
    // Size the stand-in application to fit only the larger of the two.
    let stock = mock_image("fixture", 0x11_0000);
    let start = SLOT0 as usize;
    flash[start..start + stock.len()].copy_from_slice(&stock);

    // The fixture uses an obviously artificial value across a 1 KiB boundary.
    let record = b"test.psm_token0123456789abcdef0123456789abcdef\0";
    let at = 0x3F8000 + 1024 - 8;
    flash[at..at + record.len()].copy_from_slice(record);
    (flash, mock_image("ble-dumper", 0x2_0000))
}
