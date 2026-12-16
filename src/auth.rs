//! Access control for the dump (see `AUTH_OFFSET` in main.rs).
//!
//! The client authenticates with HMAC-SHA256 over a random nonce and its DID,
//! using the appliance's miIO token. Local records can include earlier values.
//! The challenge exchange does not send the token, but the flash backup itself
//! can contain credentials. Treat the entire backup as private.
//!
//! Shared with tools/host-test.

use crate::sha256::Sha256;

pub const MAX_TOKENS: usize = 16;

/// HMAC-SHA256 (RFC 2104), key up to 64 bytes.
pub fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut pad = [0x36u8; 64];
    for (p, k) in pad.iter_mut().zip(key.iter()) {
        *p ^= k;
    }
    let mut h = Sha256::new();
    h.update(&pad);
    h.update(msg);
    let inner = h.finalize();
    for b in pad.iter_mut() {
        *b ^= 0x36 ^ 0x5C;
    }
    let mut h = Sha256::new();
    h.update(&pad);
    h.update(&inner);
    h.finalize()
}

/// The answer to the challenge `nonce` on the unit with device id `did`.
pub fn answer(key: &[u8], nonce: &[u8; 16], did: u64) -> [u8; 32] {
    let mut msg = [0u8; 24];
    msg[..16].copy_from_slice(nonce);
    msg[16..].copy_from_slice(&did.to_be_bytes());
    hmac_sha256(key, &msg)
}

#[cfg(not(feature = "matter"))]
fn hex_val(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        _ => None,
    }
}

#[cfg(not(feature = "matter"))]
fn is_hex(c: u8) -> bool {
    hex_val(c).is_some() || c.is_ascii_uppercase() && c <= b'F'
}

/// Token values in `buf`: `token`, then within 32 bytes a run of exactly 32 lowercase hex
/// characters (not part of a longer hex run). Appends new ones to `out[..*n]`. A value cut by the
/// end of `buf` is missed: callers scan overlapping windows (`SCAN_OVERLAP`).
#[cfg(not(feature = "matter"))]
pub fn scan_tokens(buf: &[u8], out: &mut [[u8; 16]; MAX_TOKENS], n: &mut usize) {
    let mut i = 0;
    while i + 5 <= buf.len() {
        if &buf[i..i + 5] != b"token" {
            i += 1;
            continue;
        }
        let start = i + 5;
        for j in start..start + 33 {
            if j + 32 > buf.len() {
                break;
            }
            let before_ok = j == start || !is_hex(buf[j - 1]);
            let after_ok = j + 32 == buf.len() || !is_hex(buf[j + 32]);
            if !before_ok || !after_ok || !buf[j..j + 32].iter().all(|&c| hex_val(c).is_some()) {
                continue;
            }
            let mut t = [0u8; 16];
            for k in 0..16 {
                t[k] = hex_val(buf[j + 2 * k]).unwrap_or(0) << 4
                    | hex_val(buf[j + 2 * k + 1]).unwrap_or(0);
            }
            if !out[..*n].contains(&t) && *n < MAX_TOKENS {
                out[*n] = t;
                *n += 1;
            }
            break;
        }
        i = start;
    }
}

/// Bytes each scan window repeats from the previous one: a whole match (5 + 32 + 32 + 1).
#[cfg(not(feature = "matter"))]
pub const SCAN_OVERLAP: usize = 72;
