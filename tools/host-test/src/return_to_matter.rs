//! Exercise the real slot selector, copy and hash on in-memory flash.
use super::*;

fn pair(app: &[u8], utility: &[u8]) {
    for (this, previous) in [(SLOT0, SLOT1), (SLOT1, SLOT0)] {
        let (mut d, _) = fixture::backup_case();
        d[SLOT0 as usize..(SLOT1 + SLOT_SIZE) as usize].fill(0xff);
        d[this as usize..this as usize + utility.len()].copy_from_slice(utility);
        d[previous as usize..previous as usize + app.len()].copy_from_slice(app);
        set_ota(&mut d, 0, if this == SLOT0 { 5 } else { 6 });
        let before = d.clone();
        let mut f = Sim {
            d,
            erased: vec![],
            fail_write_at: None,
            fail_read_at: None,
        };
        assert_eq!(find_self(&mut f), Some(this));
        let r = select_other(&mut f, this, false);
        assert_eq!(r.status, Status::Selected);
        assert_eq!(r.other, previous);
        assert_eq!(booted_slot(&mut f), Some(previous));
        let (start, size) = matter::source(&mut f, this, previous, r.other_len).unwrap();
        assert_eq!((start, size as usize), (previous, app.len()));
        assert!(safe_to_replace(&mut f, this, previous, r.other_len, true));
        assert_eq!(
            replace_self(&mut f, this, previous, r.other_len, &mut || {}),
            CopyStatus::Done
        );
        assert_eq!(booted_slot(&mut f), Some(previous));
        assert_eq!(find_self(&mut f), None);
        assert_eq!(sha256_range(&mut f, start, size, &mut || {}), (sha(app), 0));
        let whole_flash = sha(&f.d);
        let flash_bytes = f.d.len() as u32;
        assert_eq!(
            sha256_range(&mut f, 0, flash_bytes, &mut || {}),
            (whole_flash, 0)
        );
        for slot in [this, previous] {
            assert_eq!(&f.d[slot as usize..slot as usize + app.len()], app);
        }
        for (i, (&a, &b)) in before.iter().zip(&f.d).enumerate() {
            if a != b {
                let i = i as u32;
                assert!(
                    (this..this + SLOT_SIZE).contains(&i)
                        || (OTADATA..OTADATA + 2 * SECTOR).contains(&i)
                );
            }
        }
        f.d[previous as usize + 80] = 0;
        assert_eq!(matter::source(&mut f, this, previous, r.other_len), None);
        assert_eq!(matter::source(&mut f, this, previous, u32::MAX), None);
    }
}

#[test]
fn signed_image_extent_and_return() {
    let util = fixture::mock_image("xdumper-matter", 65536);
    // Stand-in trailer crosses the sector boundary. Both ends must survive.
    for name in [
        "airpurifier_3h_matter",
        "robot_rvc_matter",
        "airpurifier_meb1_matter",
        "airpurifier_mb5_matter",
        "airpurifier_vb4_matter",
        "airpurifier_za1_matter",
    ] {
        let mut app = fixture::mock_image(name, 0x10fa0);
        app.extend([0; 4]);
        app.extend([0x45; 64]);
        pair(&app, &util);
    }
}

pub fn run() {
    let mut args = std::env::args_os().skip(1);
    let utility = std::fs::read(args.next().expect("signed maintenance application")).unwrap();
    let mut count = 0;
    for path in args {
        let app = std::fs::read(&path).unwrap();
        pair(&app, &utility);
        count += 1;
        println!(
            "PASS {:?} · both slot orders, signed backup digest, return selection, preserved storage",
            std::path::Path::new(&path).file_name().unwrap()
        );
    }
    assert!(count > 0);
}
