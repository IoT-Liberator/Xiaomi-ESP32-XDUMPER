//! The first eight entries come from Matter's independent `tools/dev-enrollment.py` NVS v2
//! generator with a public synthetic identity. We add its `wifi_broker/state` record in the
//! exact NVS item format used by the pinned ESP-IDF and test rotation and corruption.

use super::{Sim, nvs_token, otasel};

const BASE: usize = 0x3f3000;
const PAGE: usize = 4096;
const TOKEN_OLD: [u8; 16] = [
    0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee,
    0xff,
];
const TOKEN_NEW: [u8; 16] = [
    0xd1, 0x74, 0x09, 0x28, 0x35, 0x61, 0x9a, 0xce, 0x8e, 0xc3, 0x22, 0xf0, 0x5b, 0x40, 0x18,
    0x7d,
];

fn item(ns: u8, kind: u8, span: u8, chunk: u8, key: &str, data: [u8; 8]) -> [u8; 32] {
    let mut entry = [0u8; 32];
    entry[..4].copy_from_slice(&[ns, kind, span, chunk]);
    entry[8..8 + key.len()].copy_from_slice(key.as_bytes());
    entry[24..32].copy_from_slice(&data);
    let crc = otasel::crc32(0xffff_ffff, &entry[..4]);
    let crc = otasel::crc32(crc, &entry[8..32]);
    entry[4..8].copy_from_slice(&crc.to_le_bytes());
    entry
}

fn put(flash: &mut [u8], index: usize, entry: &[u8; 32]) {
    let offset = BASE + 64 + index * 32;
    flash[offset..offset + 32].copy_from_slice(entry);
    flash[BASE + 32 + index / 4] &= !(1 << (index % 4 * 2));
}

fn erase(flash: &mut [u8], index: usize) {
    flash[BASE + 32 + index / 4] &= !(3 << (index % 4 * 2));
}

fn blob(flash: &mut [u8], index: usize, ns: u8, key: &str, value: &[u8]) -> usize {
    let size = value.len() as u16;
    let count = value.len().div_ceil(32);
    let mut info = [0xffu8; 8];
    info[..2].copy_from_slice(&size.to_le_bytes());
    info[4..8].copy_from_slice(&otasel::crc32(0xffff_ffff, value).to_le_bytes());
    put(flash, index, &item(ns, 0x42, (1 + count) as u8, 0, key, info));
    for (n, data) in value.chunks(32).enumerate() {
        let mut entry = [0xffu8; 32];
        entry[..data.len()].copy_from_slice(data);
        put(flash, index + 1 + n, &entry);
    }
    let mut idx = [0xffu8; 8];
    idx[..4].copy_from_slice(&(value.len() as u32).to_le_bytes());
    idx[4] = 1;
    idx[5] = 0;
    put(flash, index + 1 + count, &item(ns, 0x48, 1, 0xff, key, idx));
    index + count + 2
}

fn journal_states(previous: [u8; 16], candidate: [u8; 16], phase: u8) -> [u8; 512] {
    let mut value = [0u8; 512];
    value[..4].copy_from_slice(b"WBRK");
    value[4] = 2;
    value[5] = phase;
    value[141] = 1;
    value[142..158].copy_from_slice(&previous);
    value[304] = 1;
    value[305..321].copy_from_slice(&candidate);
    let crc = otasel::crc32(0, &value[..508]);
    value[508..512].copy_from_slice(&crc.to_le_bytes());
    value
}

fn journal(token: [u8; 16]) -> [u8; 512] {
    journal_states(token, token, 0)
}

fn fixture(token: [u8; 16]) -> (Sim, usize) {
    let base = include_bytes!("../fixtures/devrec-matter.bin");
    assert_eq!(base.len(), 5 * PAGE);
    let mut flash = vec![0xff; 4 * 1024 * 1024];
    flash[BASE..BASE + base.len()].copy_from_slice(base);
    // The independent fixture occupies entries 0..7, including xiaomi/lan_token.
    let mut name = [0xffu8; 8];
    name[0] = 2;
    put(&mut flash, 8, &item(0, 1, 1, 0xff, "wifi_broker", name));
    let next = blob(&mut flash, 9, 2, "state", &journal(token));
    (
        Sim { d: flash, erased: vec![], fail_write_at: None, fail_read_at: None },
        next,
    )
}

#[test]
fn matter_uses_current_devrec_token_only() {
    let (mut current, _) = fixture(TOKEN_OLD);
    assert_eq!(nvs_token::current(&mut current), Some(TOKEN_OLD));
    assert!(current.erased.is_empty());

    let (mut rotated, next) = fixture(TOKEN_NEW);
    // NVS erases all entries of the previous blob when a replacement is committed.
    for index in 2..5 { erase(&mut rotated.d, index); }
    blob(&mut rotated.d, next, 1, "lan_token", &TOKEN_NEW);
    let stale = b"token 00112233445566778899aabbccddeeff";
    rotated.d[0x3f8000..0x3f8000 + stale.len()].copy_from_slice(stale);
    assert_eq!(nvs_token::current(&mut rotated), Some(TOKEN_NEW));
    assert!(rotated.erased.is_empty());
}

#[test]
fn matter_rejects_mismatch_and_corruption() {
    let (mut mismatch, _) = fixture(TOKEN_NEW);
    assert_eq!(nvs_token::current(&mut mismatch), None);

    let (mut corrupt, _) = fixture(TOKEN_OLD);
    corrupt.d[BASE + 64 + 10 * 32] ^= 0x01; // journal's first data entry
    assert_eq!(nvs_token::current(&mut corrupt), None);

    let (mut bad_page, _) = fixture(TOKEN_OLD);
    bad_page.d[BASE + 28] ^= 0x01; // page header CRC
    assert_eq!(nvs_token::current(&mut bad_page), None);

    let (mut erased_payload, _) = fixture(TOKEN_OLD);
    erase(&mut erased_payload.d, 10); // journal data no longer live
    assert_eq!(nvs_token::current(&mut erased_payload), None);
}

#[test]
fn matter_uses_transaction_phase_and_checks_enrollment() {
    let (mut prepared, next) = fixture(TOKEN_OLD);
    for i in 9..next { erase(&mut prepared.d, i); }
    blob(&mut prepared.d, next, 2, "state", &journal_states(TOKEN_OLD, TOKEN_NEW, 1));
    assert_eq!(nvs_token::current(&mut prepared), Some(TOKEN_OLD));

    let (mut committed, next) = fixture(TOKEN_OLD);
    for i in 9..next { erase(&mut committed.d, i); }
    let next = blob(&mut committed.d, next, 2, "state", &journal_states(TOKEN_OLD, TOKEN_NEW, 2));
    // The enrollment record is synchronized before a completed token change.
    for i in 2..5 { erase(&mut committed.d, i); }
    blob(&mut committed.d, next, 1, "lan_token", &TOKEN_NEW);
    assert_eq!(nvs_token::current(&mut committed), Some(TOKEN_NEW));

    let (mut interrupted, next) = fixture(TOKEN_OLD);
    for i in 9..next { erase(&mut interrupted.d, i); }
    blob(&mut interrupted.d, next, 2, "state", &journal_states(TOKEN_NEW, TOKEN_OLD, 1));
    assert_eq!(nvs_token::current(&mut interrupted), None);
}

#[test]
fn matter_finds_live_blob_on_second_nvs_page() {
    let (mut device, next) = fixture(TOKEN_OLD);
    let second = BASE + PAGE;
    let mut header = [0xffu8; 32];
    header[..4].copy_from_slice(&0xffff_fffeu32.to_le_bytes());
    header[4..8].copy_from_slice(&1u32.to_le_bytes());
    header[8] = 0xfe;
    let crc = otasel::crc32(0xffff_ffff, &header[4..28]);
    header[28..32].copy_from_slice(&crc.to_le_bytes());
    device.d[second..second + 32].copy_from_slice(&header);
    for old in 9..next {
        let fresh = old - 9;
        let src = BASE + 64 + old * 32;
        let dst = second + 64 + fresh * 32;
        device.d.copy_within(src..src + 32, dst);
        device.d[second + 32 + fresh / 4] &= !(1 << (fresh % 4 * 2));
        erase(&mut device.d, old);
    }
    assert_eq!(nvs_token::current(&mut device), Some(TOKEN_OLD));
}
