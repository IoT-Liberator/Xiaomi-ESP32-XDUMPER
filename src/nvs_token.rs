//! Read the token used by the Matter LAN service from its external `devrec` NVS range.
//!
//! The partition table does not list this range. Its layout and the `wifi_broker/state`
//! encoding belong to the matching Matter firmware. Reading the live journal avoids
//! accepting an old token left in Xiaomi's read-only `minvs` after a factory reset.

use crate::otasel::{self, FlashOps};
use crate::restore::{bytes, read_retry};

const BASE: u32 = 0x3f3000;
const PAGES: u32 = 5;
const PAGE_BYTES: u32 = 4096;
const ENTRIES: u32 = 126;
const ENTRY_BYTES: u32 = 32;

#[derive(Clone, Copy)]
struct BlobIndex {
    size: u32,
    chunks: u8,
    first: u8,
}

#[derive(Clone, Copy)]
struct Chunk {
    address: u32,
    entry: u32,
    size: usize,
    crc: u32,
}

#[cfg_attr(target_arch = "xtensa", unsafe(link_section = ".rtc_fast.text"))]
fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

#[cfg_attr(target_arch = "xtensa", unsafe(link_section = ".rtc_fast.text"))]
fn key_is(item: &[u8], key: &[u8]) -> bool {
    key.len() < 16 && item[8..8 + key.len()] == *key && item[8 + key.len()] == 0
}

#[cfg_attr(target_arch = "xtensa", unsafe(link_section = ".rtc_fast.text"))]
fn valid_item(item: &[u8]) -> bool {
    let crc = otasel::crc32(0xffff_ffff, &item[..4]);
    otasel::crc32(crc, &item[8..32]) == u32_at(item, 4)
}

/// Visits only entries whose two-bit NVS bitmap state is WRITTEN. Malformed pages fail closed.
#[cfg_attr(target_arch = "xtensa", unsafe(link_section = ".rtc_fast.text"))]
fn visit<T: FlashOps>(
    flash: &mut T,
    mut f: impl FnMut(&[u8], u32, u32) -> Result<(), ()>,
) -> Result<(), ()> {
    for page in 0..PAGES {
        let start = BASE + page * PAGE_BYTES;
        let mut header = [0u32; 8];
        read_retry(flash, start, &mut header)
            .then_some(())
            .ok_or(())?;
        let h = bytes(&header);
        let state = u32_at(h, 0);
        if state == 0xffff_ffff {
            continue;
        }
        if !matches!(state, 0xffff_fffe | 0xffff_fffc | 0xffff_fff8)
            || h[8] != 0xfe
            || otasel::crc32(0xffff_ffff, &h[4..28]) != u32_at(h, 28)
        {
            return Err(());
        }
        let mut bitmap = [0u32; 8];
        read_retry(flash, start + 32, &mut bitmap)
            .then_some(())
            .ok_or(())?;
        for i in 0..ENTRIES {
            let state = (bitmap[(i / 16) as usize] >> ((i % 16) * 2)) & 3;
            if state != 2 {
                continue;
            }
            let addr = start + 64 + i * ENTRY_BYTES;
            let mut item = [0u32; 8];
            read_retry(flash, addr, &mut item).then_some(()).ok_or(())?;
            f(bytes(&item), addr, i)?;
        }
    }
    Ok(())
}

#[cfg_attr(target_arch = "xtensa", unsafe(link_section = ".rtc_fast.text"))]
fn namespace<T: FlashOps>(flash: &mut T, name: &[u8]) -> Result<Option<u8>, ()> {
    let mut found = None;
    visit(flash, |item, _, _| {
        if item[0] == 0 && item[1] == 1 && key_is(item, name) {
            if !valid_item(item)
                || item[2] != 1
                || item[3] != 0xff
                || item[24] == 0
                || item[24] == 0xff
            {
                return Err(());
            }
            if found.is_some_and(|id| id != item[24]) {
                return Err(());
            }
            found = Some(item[24]);
        }
        Ok(())
    })?;
    Ok(found)
}

#[cfg_attr(target_arch = "xtensa", unsafe(link_section = ".rtc_fast.text"))]
fn blob_index<T: FlashOps>(
    flash: &mut T,
    ns: u8,
    key: &[u8],
    size: usize,
) -> Result<Option<BlobIndex>, ()> {
    let mut found = None;
    visit(flash, |item, _, _| {
        if item[0] != ns || !key_is(item, key) {
            return Ok(());
        }
        if item[1] == 0x42 {
            // The data chunk precedes its blob index.
            return Ok(());
        }
        if item[1] != 0x48
            || !valid_item(item)
            || item[2] != 1
            || item[3] != 0xff
            || u32_at(item, 24) != size as u32
            || item[28] == 0
            || !matches!(item[29], 0 | 0x80)
        {
            return Err(());
        }
        if found.is_some() {
            return Err(());
        }
        found = Some(BlobIndex {
            size: size as u32,
            chunks: item[28],
            first: item[29],
        });
        Ok(())
    })?;
    Ok(found)
}

#[cfg_attr(target_arch = "xtensa", unsafe(link_section = ".rtc_fast.text"))]
fn chunk<T: FlashOps>(flash: &mut T, ns: u8, key: &[u8], number: u8) -> Result<Chunk, ()> {
    let mut found = None;
    visit(flash, |item, address, entry| {
        if item[0] != ns || item[1] != 0x42 || item[3] != number || !key_is(item, key) {
            return Ok(());
        }
        let size = u16::from_le_bytes([item[24], item[25]]) as usize;
        if !valid_item(item)
            || size == 0
            || item[2] as usize != 1 + size.div_ceil(32)
            || entry + item[2] as u32 > ENTRIES
        {
            return Err(());
        }
        if found.is_some() {
            return Err(());
        }
        found = Some(Chunk {
            address,
            entry,
            size,
            crc: u32_at(item, 28),
        });
        Ok(())
    })?;
    found.ok_or(())
}

#[cfg_attr(target_arch = "xtensa", unsafe(link_section = ".rtc_fast.text"))]
fn blob<T: FlashOps>(
    flash: &mut T,
    namespace_name: &[u8],
    key: &[u8],
    out: &mut [u8],
) -> Result<bool, ()> {
    let Some(ns) = namespace(flash, namespace_name)? else {
        return Ok(false);
    };
    let Some(index) = blob_index(flash, ns, key, out.len())? else {
        return Ok(false);
    };
    let mut written = 0;
    for part in 0..index.chunks {
        let number = index.first.checked_add(part).ok_or(())?;
        let chunk = chunk(flash, ns, key, number)?;
        if written + chunk.size > out.len() {
            return Err(());
        }
        let mut bitmap = [0u32; 8];
        read_retry(flash, (chunk.address & !0xfff) + 32, &mut bitmap)
            .then_some(())
            .ok_or(())?;
        let mut copied = 0;
        for i in 0..chunk.size.div_ceil(32) {
            let entry = chunk.entry + i as u32 + 1;
            if (bitmap[(entry / 16) as usize] >> ((entry % 16) * 2)) & 3 != 2 {
                return Err(());
            }
            let mut data = [0u32; 8];
            read_retry(
                flash,
                chunk.address + ENTRY_BYTES * (i as u32 + 1),
                &mut data,
            )
            .then_some(())
            .ok_or(())?;
            let n = (chunk.size - copied).min(32);
            out[written + copied..written + copied + n].copy_from_slice(&bytes(&data)[..n]);
            copied += n;
        }
        if otasel::crc32(0xffff_ffff, &out[written..written + chunk.size]) != chunk.crc {
            return Err(());
        }
        written += chunk.size;
    }
    (written == index.size as usize).then_some(true).ok_or(())
}

/// Only the active journal token can answer the Matter maintenance BLE challenge. The
/// enrollment record, when present, must agree. Neither source falls back to stock `minvs`.
#[cfg_attr(target_arch = "xtensa", unsafe(link_section = ".rtc_fast.text"))]
pub fn current<T: FlashOps>(flash: &mut T) -> Option<[u8; 16]> {
    let mut journal = [0u8; 512];
    if blob(flash, b"wifi_broker", b"state", &mut journal).ok()? != true
        || &journal[..4] != b"WBRK"
        || journal[4] != 2
        || otasel::crc32(0, &journal[..508]) != u32_at(&journal, 508)
    {
        return None;
    }
    let at = match journal[5] {
        1 => 142,     // Prepared: the previous state remains active.
        0 | 2 => 305, // Steady or Committed: the candidate is active.
        _ => return None,
    };
    if journal[at - 1] != 1 {
        return None;
    }
    let mut token = [0u8; 16];
    token.copy_from_slice(&journal[at..at + 16]);
    if token == [0; 16] || token == [0xff; 16] {
        return None;
    }
    let mut enrollment = [0u8; 16];
    match blob(flash, b"xiaomi", b"lan_token", &mut enrollment) {
        Ok(true) if enrollment != token => None,
        Ok(_) => Some(token),
        Err(_) => None,
    }
}
