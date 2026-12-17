//! Handle-level facts and primitives on real files in a temp directory (no Recycle Bin).

use std::fs;
use std::os::windows::fs::OpenOptionsExt;

use super::*;

fn dir() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

#[test]
fn facts_of_a_held_pair() {
    let d = dir();
    let a = d.path().join("a.bin");
    let b = d.path().join("b.bin");
    fs::write(&a, b"same").unwrap();
    fs::write(&b, b"same").unwrap();
    let ops = WinHardlinkOps::new();
    let Ok(mut pair) = ops.open_pair(&a, &b) else {
        panic!("open");
    };
    let (k, r) = (pair.keep().clone(), pair.replace().clone());
    if !k.fs_name.eq_ignore_ascii_case("NTFS") {
        eprintln!("SKIP: temp dir not on NTFS ({})", k.fs_name);
        return;
    }
    assert_eq!(k.alternate_streams, Some(0));
    assert_eq!(r.alternate_streams, Some(0));
    let (ks, rs) = (k.security.unwrap(), r.security.unwrap());
    assert!(!ks.owner.is_empty());
    assert_eq!(
        ks, rs,
        "siblings created alike have the same owner and DACL"
    );
    assert_eq!(k.observed.link_count, Some(1));
    assert_ne!(k.observed.fs_id, r.observed.fs_id);
    assert!(pair.contents_equal(&CancelToken::new()).unwrap());

    // Held: nobody can open either for writing.
    for p in [&a, &b] {
        let w = fs::OpenOptions::new().write(true).open(p);
        assert_eq!(w.unwrap_err().raw_os_error(), Some(32), "{}", p.display());
    }
    drop(pair);
    assert!(fs::OpenOptions::new().write(true).open(&a).is_ok());
}

#[test]
fn alternate_streams_are_counted() {
    let d = dir();
    let a = d.path().join("a.bin");
    fs::write(&a, b"x").unwrap();
    let ads = format!("{}:extra", a.display());
    if fs::write(&ads, b"hidden").is_err() {
        eprintln!("SKIP: no alternate streams here");
        return;
    }
    let h = open(&a, FILE_READ_ATTRIBUTES).unwrap();
    assert_eq!(alternate_streams(&h), Some(1));
}

#[test]
fn a_one_byte_difference_anywhere_is_found() {
    let d = dir();
    let size = CHUNK * 2 + 7;
    for pos in [0, CHUNK - 1, CHUNK, size - 1] {
        let a = d.path().join(format!("a{pos}"));
        let b = d.path().join(format!("b{pos}"));
        let data = vec![0x11u8; size];
        let mut other = data.clone();
        other[pos] ^= 0x80;
        fs::write(&a, &data).unwrap();
        fs::write(&b, &other).unwrap();
        let ops = WinHardlinkOps::new();
        let mut pair = ops.open_pair(&a, &b).ok().unwrap();
        assert!(!pair.contents_equal(&CancelToken::new()).unwrap(), "{pos}");
    }
    // Different lengths with a common prefix.
    let a = d.path().join("short");
    let b = d.path().join("long");
    fs::write(&a, vec![1u8; CHUNK]).unwrap();
    fs::write(&b, vec![1u8; CHUNK + 1]).unwrap();
    let ops = WinHardlinkOps::new();
    let mut pair = ops.open_pair(&a, &b).ok().unwrap();
    assert!(!pair.contents_equal(&CancelToken::new()).unwrap());
    // Equal across chunk boundaries.
    let a = d.path().join("e1");
    let b = d.path().join("e2");
    fs::write(&a, vec![3u8; CHUNK * 2]).unwrap();
    fs::write(&b, vec![3u8; CHUNK * 2]).unwrap();
    let mut pair = ops.open_pair(&a, &b).ok().unwrap();
    assert!(pair.contents_equal(&CancelToken::new()).unwrap());
}

#[test]
fn a_file_open_for_writing_is_in_use() {
    let d = dir();
    let a = d.path().join("a.bin");
    let b = d.path().join("b.bin");
    fs::write(&a, b"same").unwrap();
    fs::write(&b, b"same").unwrap();
    let _writer = fs::OpenOptions::new()
        .write(true)
        .share_mode(7)
        .open(&b)
        .unwrap();
    let ops = WinHardlinkOps::new();
    assert!(matches!(
        ops.open_pair(&a, &b).err(),
        Some(HardlinkError::Refused(HardlinkRefusal::InUse))
    ));
}

#[test]
fn rename_and_unlink_check_identity_and_never_replace() {
    let d = dir();
    let a = d.path().join("a.bin");
    let b = d.path().join("b.bin");
    let t = d.path().join("t.bin");
    fs::write(&a, b"a").unwrap();
    fs::write(&b, b"b").unwrap();
    let ops = WinHardlinkOps::new();
    let oa = ops.inspect(&a).unwrap().unwrap();
    let ob = ops.inspect(&b).unwrap().unwrap();
    let serial = oa.volume_serial.unwrap();
    // Wrong id: refused, nothing renamed.
    assert!(matches!(
        ops.rename_file(&a, &t, ob.fs_id.unwrap(), serial),
        Err(HardlinkError::Mismatch(SkipCode::IdentityChanged))
    ));
    // Never replaces an existing name.
    assert!(matches!(
        ops.rename_file(&a, &b, oa.fs_id.unwrap(), serial),
        Err(HardlinkError::Os { .. })
    ));
    assert_eq!(fs::read(&b).unwrap(), b"b");
    ops.rename_file(&a, &t, oa.fs_id.unwrap(), serial).unwrap();
    assert!(!a.exists());
    assert_eq!(fs::read(&t).unwrap(), b"a");
    // A single-name file is never removed.
    assert!(matches!(
        ops.remove_link(&t, oa.fs_id.unwrap(), serial),
        Err(HardlinkError::Mismatch(SkipCode::LinkCountUnknown))
    ));
    fs::hard_link(&t, &a).unwrap();
    ops.remove_link(&a, oa.fs_id.unwrap(), serial).unwrap();
    assert!(!a.exists());
    assert_eq!(fs::read(&t).unwrap(), b"a");
    assert_eq!(ops.inspect(&a).unwrap(), None);
}

#[test]
fn hook_failures_happen_before_the_step() {
    let d = dir();
    let a = d.path().join("a.bin");
    let b = d.path().join("b.bin");
    fs::write(&a, b"same").unwrap();
    fs::write(&b, b"same").unwrap();
    let ops = WinHardlinkOps::with_hook(Arc::new(|p| (p == HookPoint::Link).then_some(1234)));
    let mut pair = ops.open_pair(&a, &b).ok().unwrap();
    let t = d.path().join("b.bin.tmp");
    pair.rename_replace(&t).unwrap();
    assert!(t.exists() && !b.exists());
    assert_eq!(
        pair.link(),
        Err(HardlinkError::Os {
            code: 1234,
            op: HardlinkOp::Link
        })
    );
    assert!(!b.exists());
    pair.rename_back().unwrap();
    assert!(b.exists() && !t.exists());
}
