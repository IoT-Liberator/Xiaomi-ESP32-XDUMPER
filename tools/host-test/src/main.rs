//! Run the host regression suite against synthetic flash, with no external files.
#![allow(dead_code)]
#[path = "../../../src/auth.rs"]
mod auth;
mod fixture;
#[cfg(feature = "matter")]
#[path = "../../../src/matter.rs"]
mod matter;
#[cfg(feature = "matter")]
#[path = "../../../src/nvs_token.rs"]
mod nvs_token;
#[path = "../../../src/otasel.rs"]
mod otasel;
#[path = "../../../src/restore.rs"]
mod restore;
#[cfg(feature = "matter")]
mod return_to_matter;
#[cfg(all(feature = "matter", test))]
mod nvs_token_case;
#[path = "../../../src/sha256.rs"]
mod sha256;
use otasel::*;
use restore::*;

struct Sim {
    d: Vec<u8>,
    erased: Vec<u32>,
    fail_write_at: Option<u32>,
    fail_read_at: Option<u32>,
}
impl FlashOps for Sim {
    fn read(&mut self, a: u32, w: &mut [u32]) -> bool {
        assert!(a % 4 == 0);
        if let Some(f) = self.fail_read_at {
            if f >= a && f < a + 4 * w.len() as u32 {
                return false;
            }
        }
        for (i, x) in w.iter_mut().enumerate() {
            let o = a as usize + 4 * i;
            *x = u32::from_le_bytes(self.d[o..o + 4].try_into().unwrap());
        }
        true
    }
    unsafe fn erase_sector(&mut self, a: u32) -> bool {
        assert!(a % SECTOR == 0);
        self.erased.push(a);
        self.d[a as usize..(a + SECTOR) as usize].fill(0xFF);
        true
    }
    unsafe fn write(&mut self, a: u32, w: &[u32]) -> bool {
        if self.fail_write_at == Some(a) {
            return false;
        }
        for (i, x) in w.iter().enumerate() {
            let o = a as usize + 4 * i;
            for (k, b) in x.to_le_bytes().iter().enumerate() {
                assert!(
                    self.d[o + k] | b == 0xFF || self.d[o + k] & b == *b,
                    "write over unerased"
                );
                self.d[o + k] &= b;
            }
        }
        true
    }
}
/// A flash that acknowledges erase/write but ignores them (what a write-protected chip looks like).
struct Deaf(Sim);
impl FlashOps for Deaf {
    fn read(&mut self, a: u32, w: &mut [u32]) -> bool {
        self.0.read(a, w)
    }
    unsafe fn erase_sector(&mut self, _a: u32) -> bool {
        true
    }
    unsafe fn write(&mut self, _a: u32, _w: &[u32]) -> bool {
        true
    }
}
fn set_ota(d: &mut [u8], sector: u32, seq: u32) {
    let o = (OTADATA + sector * SECTOR) as usize;
    d[o..o + 0x1000].fill(0xFF);
    d[o..o + 4].copy_from_slice(&seq.to_le_bytes());
    d[o + 28..o + 32].copy_from_slice(&otadata_crc(seq).to_le_bytes());
}
fn sha(b: &[u8]) -> [u8; 32] {
    let mut h = sha256::Sha256::new();
    h.update(b);
    h.finalize()
}
fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn main() {
    #[cfg(not(feature = "matter"))]
    backup_regression();
    #[cfg(feature = "matter")]
    return_to_matter::run();
}

#[cfg(not(feature = "matter"))]
#[cfg_attr(test, test)]
fn backup_regression() {
    let (dump, img) = fixture::backup_case();
    // SHA-256 known answers
    assert_eq!(
        hex(&sha(b"abc")),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        hex(&sha(b"")),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    let long: Vec<u8> = (0..100_000u32).map(|i| (i * 7 + 3) as u8).collect();
    println!("sha(long)={}", hex(&sha(&long)));

    for (this, other) in [(SLOT1, SLOT0), (SLOT0, SLOT1)] {
        let mut d = dump.clone();
        if other == SLOT1 {
            let x = d[SLOT0 as usize..(SLOT0 + SLOT_SIZE) as usize].to_vec();
            d[SLOT1 as usize..(SLOT1 + SLOT_SIZE) as usize].copy_from_slice(&x);
        }
        // Xiaomi OTA: image into "this", otadata selects it (bench seqs 4/3 -> 6 for slot1, 5 for slot0)
        d[this as usize..(this + SLOT_SIZE) as usize].fill(0xFF);
        d[this as usize..this as usize + img.len()].copy_from_slice(&img);
        set_ota(&mut d, 0, 4);
        set_ota(&mut d, 1, if this == SLOT1 { 6 } else { 5 });
        let before = d.clone();
        let mut s = Sim {
            d,
            erased: vec![],
            fail_write_at: None,
            fail_read_at: None,
        };
        let me = find_self(&mut s).expect("find_self");
        assert_eq!(me, this);
        let r = select_other(&mut s, me, false);
        assert_eq!(r.status, Status::Selected, "{:?}", r.status);
        assert!(safe_to_replace(&mut s, me, r.other, r.other_len, true));
        let c = replace_self(&mut s, me, r.other, r.other_len, &mut || {});
        assert_eq!(c, CopyStatus::Done);
        let (t, o) = (this as usize, other as usize);
        let l = (r.other_len as usize).div_ceil(4096) * 4096;
        println!(
            "   other slot non-FF bytes after image end within last sector: {}",
            s.d[o + r.other_len as usize..o + l]
                .iter()
                .filter(|&&b| b != 0xFF)
                .count()
        );
        assert_eq!(&s.d[t..t + l], &s.d[o..o + l], "copy differs");
        assert!(
            s.d[t + l..t + SLOT_SIZE as usize]
                .iter()
                .all(|&b| b == 0xFF),
            "tail not erased"
        );
        // nothing else changed except otadata
        for (i, (x, y)) in s.d.iter().zip(before.iter()).enumerate() {
            let i = i as u32;
            if x != y {
                assert!(
                    (i >= this && i < this + SLOT_SIZE)
                        || (i >= OTADATA && i < OTADATA + 2 * SECTOR),
                    "changed {i:#x}"
                );
            }
        }
        assert!(find_self(&mut s).is_none(), "our image still in flash");
        // second run of stage 0 would now find no self -> SelfUnknown path, nothing written
        let n = s.d.len() as u32;
        let (full, errs) = sha256_range(&mut s, 0, n, &mut || {});
        assert_eq!(full, sha(&s.d));
        assert_eq!(errs, 0);
        println!(
            "this={this:#x}: Selected new_seq={} copy={c:?} len={:#x} flash sha256={}",
            r.new_seq,
            r.other_len,
            hex(&full)
        );

        // failure mid-copy: header sector must remain erased
        let mut s2 = Sim {
            d: before.clone(),
            erased: vec![],
            fail_write_at: Some(this + 5 * SECTOR),
            fail_read_at: None,
        };
        let r2 = select_other(&mut s2, this, false);
        let c2 = replace_self(&mut s2, this, r2.other, r2.other_len, &mut || {});
        assert_eq!(c2, CopyStatus::WriteFailed);
        assert_eq!(s2.d[t], 0xFF, "header written despite failure");
        println!("   write failure -> {c2:?}, header erased");
        // safe_to_replace refuses when otadata does not select other
        let mut s3 = Sim {
            d: before.clone(),
            erased: vec![],
            fail_write_at: None,
            fail_read_at: None,
        };
        assert!(!safe_to_replace(&mut s3, this, other, r.other_len, true));
        assert!(!safe_to_replace(&mut s3, other, this, r.other_len, true));
        // ...but allows the recovery copy when stage 0 could not write otadata
        assert!(safe_to_replace(&mut s3, this, other, r.other_len, false));

        // Xiaomi image with one flipped byte pair (XOR checksum unchanged): SHA-256 check refuses
        let mut bad = before.clone();
        let p = other as usize + 0x1000;
        bad[p] ^= 0x5A;
        bad[p + 1] ^= 0x5A;
        let mut s4 = Sim {
            d: bad.clone(),
            erased: vec![],
            fail_write_at: None,
            fail_read_at: None,
        };
        let r4 = select_other(&mut s4, this, false);
        assert!(
            matches!(r4.status, Status::OtherInvalid(-10)),
            "{:?}",
            r4.status
        );
        assert_eq!(s4.d, bad, "flash changed despite a bad Xiaomi image");
        println!(
            "   corrupted Xiaomi image (XOR-neutral) -> {:?}, nothing written",
            r4.status
        );

        // otadata read error: nothing written
        let mut s5 = Sim {
            d: before.clone(),
            erased: vec![],
            fail_write_at: None,
            fail_read_at: Some(OTADATA),
        };
        let r5 = select_other(&mut s5, this, false);
        assert_eq!(r5.status, Status::OtadataUnreadable);
        assert!(s5.erased.is_empty());
        println!("   otadata read error -> {:?}, nothing erased", r5.status);

        // flash read error while hashing: counted, never silent
        let mut s6 = Sim {
            d: before.clone(),
            erased: vec![],
            fail_write_at: None,
            fail_read_at: Some(0x3000),
        };
        let (_, e6) = sha256_range(&mut s6, 0, n, &mut || {});
        assert_eq!(e6, 1);
        println!("   read error while hashing -> read_errors={e6}");

        // sequence near wrap: nothing written
        let mut wrap = before.clone();
        set_ota(
            &mut wrap,
            1,
            0xFFFF_FF10 + if this == SLOT1 { 0 } else { 1 },
        );
        let mut s7 = Sim {
            d: wrap,
            erased: vec![],
            fail_write_at: None,
            fail_read_at: None,
        };
        assert_eq!(
            select_other(&mut s7, this, false).status,
            Status::SeqOverflow
        );
        assert!(s7.erased.is_empty());
    }
    // scratch test (stage 0's writer ladder): passes on a working flash and leaves the sector
    // erased; fails on a write error and on a flash that ignores writes
    let scratch = SLOT0 + SLOT_SIZE - SECTOR;
    let mut d = dump.clone();
    d[scratch as usize] = 0x12;
    let mut s = Sim {
        d,
        erased: vec![],
        fail_write_at: None,
        fail_read_at: None,
    };
    assert!(scratch_test(&mut s, scratch));
    assert!(
        s.d[scratch as usize..(scratch + SECTOR) as usize]
            .iter()
            .all(|&b| b == 0xFF)
    );
    let mut s = Sim {
        d: dump.clone(),
        erased: vec![],
        fail_write_at: Some(scratch),
        fail_read_at: None,
    };
    assert!(!scratch_test(&mut s, scratch));
    let mut s = Deaf(Sim {
        d: dump.clone(),
        erased: vec![],
        fail_write_at: None,
        fail_read_at: None,
    });
    assert!(!scratch_test(&mut s, scratch));
    let mut s = Sim {
        d: dump.clone(),
        erased: vec![],
        fail_write_at: None,
        fail_read_at: Some(scratch),
    };
    assert!(!scratch_test(&mut s, scratch));
    println!("scratch test: ok / write error / deaf flash / read error -> true/false/false/false");

    // Another layout, read from the partition table: otadata 0xE000, ota_0 0x20000+0x180000,
    // ota_1 0x1A0000+0x140000 (smaller), plus a factory app. Our image in ota_1, Xiaomi in ota_0.
    let xiaomi_len = {
        let mut s = Sim {
            d: dump.clone(),
            erased: vec![],
            fail_write_at: None,
            fail_read_at: None,
        };
        // the mock stock application starts in slot 0
        let lay = layout(&mut s).expect("stock layout");
        assert_eq!(
            (lay.otadata, lay.n, &lay.slot[..2], &lay.size[..2]),
            (OTADATA, 2, &[SLOT0, SLOT1][..], &[SLOT_SIZE; 2][..])
        );
        let mut probe = Sim {
            d: dump.clone(),
            erased: vec![],
            fail_write_at: None,
            fail_read_at: None,
        };
        let mut d = probe.d.clone();
        d[SLOT1 as usize..(SLOT1 + SLOT_SIZE) as usize].fill(0xFF);
        d[SLOT1 as usize..SLOT1 as usize + img.len()].copy_from_slice(&img);
        set_ota(&mut d, 0, 4);
        set_ota(&mut d, 1, 6);
        probe.d = d;
        let r = select_other(&mut probe, SLOT1, false);
        assert_eq!(r.status, Status::Selected);
        r.other_len
    };
    let build = |entries: &[fixture::Partition<'_>]| {
        let mut d = vec![0xFFu8; dump.len()];
        fixture::write_table(&mut d, entries);
        // Xiaomi in ota_0, ours in ota_1, otadata (0xE000) selects ota_1 with seq 2
        d[0x20000..0x20000 + xiaomi_len as usize]
            .copy_from_slice(&dump[SLOT0 as usize..(SLOT0 + xiaomi_len) as usize]);
        d[0x1A0000..0x1A0000 + img.len()].copy_from_slice(&img);
        let o = 0xF000;
        d[o..o + 4].copy_from_slice(&2u32.to_le_bytes());
        d[o + 28..o + 32].copy_from_slice(&otadata_crc(2).to_le_bytes());
        d
    };
    let good = [
        (1, 0x02, 0x9000, 0x5000, "nvs"),
        (1, 0x00, 0xE000, 0x2000, "otadata"),
        (0, 0x00, 0x10000, 0x10000, "factory"),
        (0, 0x10, 0x20000, 0x180000, "ota_0"),
        (0, 0x11, 0x1A0000, 0x140000, "ota_1"),
        (1, 0x81, 0x2E0000, 0x20000, "data"),
    ];
    let d = build(&good);
    let before = d.clone();
    let mut s = Sim {
        d,
        erased: vec![],
        fail_write_at: None,
        fail_read_at: None,
    };
    let lay = layout(&mut s).unwrap();
    assert_eq!(
        (lay.otadata, lay.n, &lay.slot[..2], &lay.size[..2]),
        (
            0xE000,
            2,
            &[0x20000, 0x1A0000][..],
            &[0x180000, 0x140000][..]
        )
    );
    assert_eq!(find_self(&mut s), Some(0x1A0000));
    assert_eq!(booted_slot(&mut s), Some(0x1A0000));
    let r = select_other(&mut s, 0x1A0000, false);
    assert_eq!(
        (r.status, r.other, r.other_len, r.new_seq),
        (Status::Selected, 0x20000, xiaomi_len, 3)
    );
    assert_eq!(booted_slot(&mut s), Some(0x20000));
    assert!(safe_to_replace(&mut s, 0x1A0000, 0x20000, xiaomi_len, true));
    assert_eq!(
        replace_self(&mut s, 0x1A0000, 0x20000, xiaomi_len, &mut || {}),
        CopyStatus::Done
    );
    assert_eq!(
        &s.d[0x1A0000..0x1A0000 + xiaomi_len as usize],
        &dump[SLOT0 as usize..(SLOT0 + xiaomi_len) as usize]
    );
    for (i, (x, y)) in before.iter().zip(&s.d).enumerate() {
        let i = i as u32;
        if x != y {
            assert!(
                (0x1A0000..0x2E0000).contains(&i) || (0xE000..0x10000).contains(&i),
                "changed {i:#x}"
            );
        }
    }
    assert!(find_self(&mut s).is_none());
    println!(
        "other layout (otadata 0xE000, slots 0x20000/0x1A0000, factory present): Selected, copy Done, nothing else touched"
    );

    // Xiaomi image larger than our slot: otadata still switched, copy refused, nothing erased
    let mut small = good;
    small[4].3 = 0x100000;
    let mut s = Sim {
        d: build(&small),
        erased: vec![],
        fail_write_at: None,
        fail_read_at: None,
    };
    let r = select_other(&mut s, 0x1A0000, false);
    assert_eq!(r.status, Status::Selected);
    assert!(!safe_to_replace(
        &mut s,
        0x1A0000,
        0x20000,
        r.other_len,
        true
    ));
    let n_erased = s.erased.len();
    assert_eq!(
        replace_self(&mut s, 0x1A0000, 0x20000, r.other_len, &mut || {}),
        CopyStatus::Skipped
    );
    assert_eq!(s.erased.len(), n_erased);
    println!(
        "   Xiaomi image larger than our slot: Selected, copy refused (Skipped), nothing erased"
    );

    // three OTA slots: ours is ota_1, the one before it (ota_0) holds Xiaomi; otadata must end
    // on ota_0: seq 2 -> 4 ((4 - 1) % 3 = 0)
    let mut three = good.to_vec();
    three.push((0, 0x12, 0x300000, 0x80000, "ota_2"));
    let mut s = Sim {
        d: build(&three),
        erased: vec![],
        fail_write_at: None,
        fail_read_at: None,
    };
    assert_eq!(layout(&mut s).unwrap().n, 3);
    let r = select_other(&mut s, 0x1A0000, false);
    assert_eq!(
        (r.status, r.other, r.new_seq),
        (Status::Selected, 0x20000, 4)
    );
    assert_eq!(booted_slot(&mut s), Some(0x20000));
    assert_eq!(
        replace_self(&mut s, 0x1A0000, 0x20000, r.other_len, &mut || {}),
        CopyStatus::Done
    );
    println!("   three OTA slots: previous slot ota_0 selected (seq 2 -> 4), copy Done");

    // no usable table at all: our image and the other valid one found by the 64 KiB scan
    let mut d = build(&good);
    for b in &mut d[0x1000..0x10000] {
        *b = 0xFF;
    }
    let mut s = Sim {
        d,
        erased: vec![],
        fail_write_at: None,
        fail_read_at: None,
    };
    assert!(layout(&mut s).is_none());
    assert_eq!(scan_self(&mut s, 0x40_0000), Some(0x1A0000));
    assert_eq!(
        scan_other_image(&mut s, 0x40_0000, 0x1A0000),
        Some((0x20000, xiaomi_len))
    );
    let mut d2 = s.d.clone();
    for b in &mut d2[0x20000..0x20020] {
        *b = 0;
    }
    let mut s2 = Sim {
        d: d2,
        erased: vec![],
        fail_write_at: None,
        fail_read_at: None,
    };
    assert_eq!(scan_other_image(&mut s2, 0x40_0000, 0x1A0000), None);
    println!(
        "   no table: scan finds us at 0x1A0000 and Xiaomi at 0x20000; none once Xiaomi's header is zeroed"
    );

    // the table elsewhere than 0x8000 (here 0x7000): found by the sector scan
    let mut d = build(&good);
    let t: Vec<u8> = d[0x8000..0x8C00].to_vec();
    d[0x7000..0x7C00].copy_from_slice(&t);
    for b in &mut d[0x8000..0x9000] {
        *b = 0xFF;
    }
    let mut s = Sim {
        d,
        erased: vec![],
        fail_write_at: None,
        fail_read_at: None,
    };
    let lay = layout(&mut s).unwrap();
    assert_eq!(lay.table, 0x7000);
    assert_eq!(
        select_other(&mut s, 0x1A0000, false).status,
        Status::Selected
    );
    println!("   partition table at 0x7000: found, Selected");

    // tables otasel refuses (nothing written; stage 0 then self-destructs instead): a gap in the
    // OTA slots, overlapping slots, otadata of the wrong size, a single OTA slot
    let mut gap: Vec<_> = good.iter().copied().filter(|e| e.1 != 0x11).collect();
    gap.push((0, 0x12, 0x1A0000, 0x140000, "ota_2"));
    let mut overlap = good;
    overlap[4].2 = 0x190000;
    let mut odsize = good;
    odsize[1].3 = 0x1000;
    let mut od3 = good;
    od3[1].3 = 0x3000;
    let missing: Vec<_> = good.iter().copied().filter(|e| e.1 != 0x11).collect();
    for (name, t) in [
        ("ota_0 + ota_2 (gap)", gap),
        ("overlapping slots", overlap.to_vec()),
        ("otadata 1 sector", odsize.to_vec()),
        ("otadata 3 sectors", od3.to_vec()),
        ("one OTA slot", missing),
    ] {
        let d = build(&t);
        let mut s = Sim {
            d: d.clone(),
            erased: vec![],
            fail_write_at: None,
            fail_read_at: None,
        };
        assert!(layout(&mut s).is_none(), "{name}");
        assert_eq!(
            select_other(&mut s, 0x1A0000, false).status,
            Status::BadTable,
            "{name}"
        );
        assert!(s.erased.is_empty() && s.d == d, "{name}: flash changed");
        // what self-destruct needs: us at one 64 KiB boundary, our length, another valid image
        assert_eq!(scan_self(&mut s, 0x40_0000), Some(0x1A0000), "{name}");
        assert_eq!(
            image_size(&mut s, 0x1A0000, 0x40_0000 - 0x1A0000),
            Some(img.len() as u32),
            "{name}"
        );
        assert_eq!(
            scan_other_image(&mut s, 0x40_0000, 0x1A0000),
            Some((0x20000, xiaomi_len)),
            "{name}"
        );
        println!(
            "   refused table: {name} -> BadTable, nothing written; self-destruct would find us and Xiaomi"
        );
    }

    // flash encryption: images unreadable raw (garbage); stage 0 takes its slot from otadata and
    // trusts the other slot: otadata switched, nothing checked, no copy
    let mut d = build(&good);
    for b in &mut d[0x20000..0x1A0000] {
        *b ^= 0xA5;
    }
    for b in &mut d[0x1A0000..0x2E0000] {
        *b ^= 0x3C;
    }
    let mut s = Sim {
        d,
        erased: vec![],
        fail_write_at: None,
        fail_read_at: None,
    };
    assert!(find_self(&mut s).is_none());
    let me = booted_slot(&mut s).unwrap();
    assert_eq!(me, 0x1A0000);
    let r = select_other(&mut s, me, true);
    assert_eq!((r.status, r.other_len), (Status::Selected, 0));
    assert_eq!(booted_slot(&mut s), Some(0x20000));
    assert!(!safe_to_replace(&mut s, me, 0x20000, r.other_len, true));
    println!("   encrypted flash: own slot from otadata, Selected, copy refused");
    // Cross-checked with Python hmac, with bytes 01..08 as a synthetic DID.
    const TEST_DID: u64 = 0x0102_0304_0506_0708;
    let key: [u8; 32] = core::array::from_fn(|i| i as u8);
    let nonce: [u8; 16] = core::array::from_fn(|i| 100 + i as u8);
    let hex = |b: [u8; 32]| hex(&b);
    assert_eq!(
        hex(auth::answer(&key, &nonce, TEST_DID)),
        "63aa84378b03b42503a16e53d5ce124a8595e0b6650a1d418335370f305e5ca4"
    );
    assert_eq!(
        hex(auth::hmac_sha256(&key, b"")),
        "d38b42096d80f45f826b44a9d5607de72496a415d3f4a1a8c88e3bb9da8dc1cb"
    );
    // 16-byte key (a miIO token): python3 -c "import hmac;print(hmac.new(bytes(range(16)),b'abc','sha256').hexdigest())"
    assert_eq!(
        hex(auth::hmac_sha256(&key[..16], b"abc")),
        "d601cc177559b0248459787f7e804ed7f27689b5995c59b661802d9682fdf8d2"
    );
    // Synthetic values first in isolation, then in a mock partition with overlapping reads.
    let mut t = [[0u8; 16]; auth::MAX_TOKENS];
    let mut n = 0;
    auth::scan_tokens(
        b"xx.psm_token0123456789abcdef0123456789abcdefU",
        &mut t,
        &mut n,
    );
    assert_eq!(n, 1);
    assert_eq!(t[0][..2], [0x01, 0x23]);
    auth::scan_tokens(b"token0123456789abcdef0123456789abcdef0", &mut t, &mut n); // 33 hex: no
    auth::scan_tokens(
        b"token\0\0\0\0ffffffffffffffffffffffffffffffff\0",
        &mut t,
        &mut n,
    );
    assert_eq!(n, 2);
    auth::scan_tokens(
        b"xx.psm_token0123456789abcdef0123456789abcdefU",
        &mut t,
        &mut n,
    ); // duplicate
    assert_eq!(n, 2);
    let mut n = 0;
    let psm = &dump[0x3F8000..0x3FC000];
    let mut at = 0;
    while at < psm.len() {
        let end = (at + 1024 + auth::SCAN_OVERLAP).min(psm.len());
        auth::scan_tokens(&psm[at..end], &mut t, &mut n);
        if end == psm.len() {
            break;
        }
        at = end - auth::SCAN_OVERLAP;
    }
    println!(
        "auth: HMAC answers match Python's hmac; {n} token candidate(s) in the synthetic partition"
    );
    assert!(n >= 1);
    println!("ALL OK");
}
