//! Handle-level facts and primitives on real files in a temp directory (no Recycle Bin).

use std::fs;
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;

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
        ops.remove_link(&t, oa.fs_id.unwrap(), serial, None),
        Err(HardlinkError::Mismatch(SkipCode::LinkCountUnknown))
    ));
    fs::hard_link(&t, &a).unwrap();
    ops.remove_link(&a, oa.fs_id.unwrap(), serial, None)
        .unwrap();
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

fn ntfs(p: &Path) -> bool {
    let ops = WinHardlinkOps::new();
    let a = p.join("probe-a");
    let b = p.join("probe-b");
    fs::write(&a, b"p").unwrap();
    fs::write(&b, b"p").unwrap();
    let ok = ops
        .open_pair(&a, &b)
        .map(|x| x.keep().fs_name.eq_ignore_ascii_case("NTFS"))
        .unwrap_or(false);
    fs::remove_file(&a).unwrap();
    fs::remove_file(&b).unwrap();
    ok
}

fn junction(link: &Path, target: &Path) -> bool {
    std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .output()
        .is_ok_and(|o| o.status.success())
}

fn id(p: &Path) -> Option<FsId> {
    WinHardlinkOps::new()
        .inspect(p)
        .unwrap()
        .and_then(|o| o.fs_id)
}

#[test]
fn link_and_renames_stay_in_the_held_folder_when_a_junction_is_retargeted() {
    // M3: B is reached through a junction; after B is held the junction is pointed elsewhere.
    // Link and rename back must still act in B's real folder.
    let d = dir();
    if !ntfs(d.path()) {
        eprintln!("SKIP: temp dir not on NTFS");
        return;
    }
    let (real1, real2, j) = (
        d.path().join("real1"),
        d.path().join("real2"),
        d.path().join("j"),
    );
    fs::create_dir(&real1).unwrap();
    fs::create_dir(&real2).unwrap();
    if !junction(&j, &real1) {
        eprintln!("SKIP: mklink /J not available");
        return;
    }
    let a = d.path().join("a.bin");
    fs::write(&a, b"same").unwrap();
    fs::write(real1.join("b.bin"), b"same").unwrap();
    let b_via_j = j.join("b.bin");
    let b_id = id(&b_via_j);
    let ops = WinHardlinkOps::new();
    let mut pair = ops.open_pair(&a, &b_via_j).ok().unwrap();
    pair.rename_replace(&j.join("b.bin.tmp")).unwrap();
    assert!(real1.join("b.bin.tmp").exists());
    // Retarget the junction.
    fs::remove_dir(&j).unwrap();
    assert!(junction(&j, &real2));
    pair.link().unwrap();
    assert_eq!(
        id(&real1.join("b.bin")),
        id(&a),
        "linked in the held folder"
    );
    assert!(
        !real2.join("b.bin").exists(),
        "never through the retargeted junction"
    );
    // Roll back in the same folder.
    pair.release_keep();
    let serial = pair.keep().observed.volume_serial.unwrap();
    let keep_id = pair.keep().observed.fs_id.unwrap();
    ops.remove_link(&real1.join("b.bin"), keep_id, serial, None)
        .unwrap();
    pair.rename_back().unwrap();
    drop(pair);
    assert_eq!(id(&real1.join("b.bin")), b_id);
    assert!(!real1.join("b.bin.tmp").exists());
    assert!(!real2.join("b.bin").exists());
}

#[test]
fn rename_file_refuses_a_target_outside_the_source_folder() {
    // M3: `rename_file` only renames within the folder that holds the source (checked on
    // handles), so a junction pointing elsewhere cannot move the file out.
    let d = dir();
    if !ntfs(d.path()) {
        eprintln!("SKIP: temp dir not on NTFS");
        return;
    }
    let (real1, real2, j) = (
        d.path().join("real1"),
        d.path().join("real2"),
        d.path().join("j"),
    );
    fs::create_dir(&real1).unwrap();
    fs::create_dir(&real2).unwrap();
    let t = real1.join("b.bin.tmp");
    fs::write(&t, b"x").unwrap();
    let o = WinHardlinkOps::new().inspect(&t).unwrap().unwrap();
    let ops = WinHardlinkOps::new();
    let (fid, serial) = (o.fs_id.unwrap(), o.volume_serial.unwrap());
    assert_eq!(
        ops.rename_file(&t, &real2.join("b.bin"), fid, serial),
        Err(HardlinkError::Mismatch(SkipCode::PathChanged))
    );
    if junction(&j, &real2) {
        // `j` names real2, not real1: refused too.
        assert_eq!(
            ops.rename_file(&t, &j.join("b.bin"), fid, serial),
            Err(HardlinkError::Mismatch(SkipCode::PathChanged))
        );
    }
    assert!(t.exists());
    ops.rename_file(&t, &real1.join("b.bin"), fid, serial)
        .unwrap();
    assert_eq!(fs::read(real1.join("b.bin")).unwrap(), b"x");
}

#[test]
fn remove_link_refuses_an_edited_file() {
    // L1: the size / last write time are compared on the deleting handle.
    let d = dir();
    let a = d.path().join("a.bin");
    let b = d.path().join("b.bin");
    fs::write(&a, b"abc").unwrap();
    fs::hard_link(&a, &b).unwrap();
    let ops = WinHardlinkOps::new();
    let o = ops.inspect(&b).unwrap().unwrap();
    let (fid, serial) = (o.fs_id.unwrap(), o.volume_serial.unwrap());
    let then = LinkedState {
        size: o.size,
        modified: o.modified,
    };
    fs::write(&a, b"abcd").unwrap();
    assert_eq!(
        ops.remove_link(&b, fid, serial, Some(then)),
        Err(HardlinkError::Mismatch(SkipCode::SizeChanged))
    );
    assert!(b.exists());
    let now = ops.inspect(&b).unwrap().unwrap();
    let older = LinkedState {
        size: now.size,
        modified: now.modified - 10_000_000,
    };
    assert_eq!(
        ops.remove_link(&b, fid, serial, Some(older)),
        Err(HardlinkError::Mismatch(SkipCode::ModifiedChanged))
    );
    let same = LinkedState {
        size: now.size,
        modified: now.modified,
    };
    ops.remove_link(&b, fid, serial, Some(same)).unwrap();
    assert!(!b.exists() && a.exists());
}

/// Adds one extended attribute to `path` through `NtSetEaFile` (no admin needed).
fn add_ea(path: &Path) -> bool {
    type SetEa = unsafe extern "system" fn(HANDLE, *mut [usize; 2], *const c_void, u32) -> i32;
    // SAFETY: ntdll is always loaded; static NUL-terminated names.
    let Ok(m) = (unsafe { GetModuleHandleW(w!("ntdll.dll")) }) else {
        return false;
    };
    // SAFETY: as above.
    let Some(f) = (unsafe { GetProcAddress(m, s!("NtSetEaFile")) }) else {
        return false;
    };
    // SAFETY: the documented signature of NtSetEaFile.
    let f = unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, SetEa>(f) };
    let h = fs::OpenOptions::new()
        .access_mode(0x0010 | 0x0008 | 0x0010_0000) // FILE_WRITE_EA | FILE_READ_EA | SYNCHRONIZE
        .open(path)
        .unwrap();
    // FILE_FULL_EA_INFORMATION: next(4) flags(1) name_len(1) value_len(2) name\0 value
    let name = b"ODSTEST";
    let value = b"v";
    let mut buf = vec![0u8; 8 + name.len() + 1 + value.len() + 8];
    buf[5] = name.len() as u8;
    buf[6] = value.len() as u8;
    buf[8..8 + name.len()].copy_from_slice(name);
    buf[9 + name.len()..9 + name.len() + value.len()].copy_from_slice(value);
    let mut iosb = [0usize; 2];
    // SAFETY: valid handle with FILE_WRITE_EA; `buf` holds one well-formed entry.
    let st = unsafe {
        f(
            HANDLE(h.as_raw_handle()),
            &mut iosb,
            buf.as_ptr().cast(),
            buf.len() as u32,
        )
    };
    st >= 0
}

#[test]
fn extended_attributes_and_integrity_labels_are_read() {
    // L2
    let d = dir();
    if !ntfs(d.path()) {
        eprintln!("SKIP: temp dir not on NTFS");
        return;
    }
    let a = d.path().join("a.bin");
    let b = d.path().join("b.bin");
    fs::write(&a, b"same").unwrap();
    fs::write(&b, b"same").unwrap();
    let ops = WinHardlinkOps::new();
    {
        let pair = ops.open_pair(&a, &b).ok().unwrap();
        assert_eq!(pair.keep().extended_attributes, Some(0));
        assert_eq!(
            pair.keep().security.as_ref().unwrap().label,
            Vec::<Vec<u8>>::new()
        );
    }
    if add_ea(&b) {
        let pair = ops.open_pair(&a, &b).ok().unwrap();
        assert!(pair.replace().extended_attributes.unwrap() > 0);
    } else {
        eprintln!("NOTE: NtSetEaFile failed; EA case not checked");
    }
    let low = std::process::Command::new("icacls")
        .arg(&a)
        .args(["/setintegritylevel", "low"])
        .output()
        .is_ok_and(|o| o.status.success());
    if low {
        let pair = ops.open_pair(&a, &b).ok().unwrap();
        let (ka, kb) = (
            pair.keep().security.clone().unwrap(),
            pair.replace().security.clone().unwrap(),
        );
        assert_eq!(ka.label.len(), 1, "{ka:?}");
        assert_ne!(ka.label, kb.label);
    } else {
        eprintln!("NOTE: icacls /setintegritylevel failed; label case not checked");
    }
}

#[test]
fn a_file_mapped_writable_is_in_use() {
    // L3: a writable view outlives the handle it was created from; the share check of the
    // pair's open (write sharing denied) must still see it.
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateFileMappingW(
            file: *mut c_void,
            attrs: *const c_void,
            protect: u32,
            high: u32,
            low: u32,
            name: *const u16,
        ) -> *mut c_void;
        fn MapViewOfFile(
            section: *mut c_void,
            access: u32,
            high: u32,
            low: u32,
            len: usize,
        ) -> *mut c_void;
        fn UnmapViewOfFile(base: *const c_void) -> i32;
        fn CloseHandle(h: *mut c_void) -> i32;
    }
    const PAGE_READWRITE: u32 = 0x04;
    const FILE_MAP_WRITE: u32 = 0x0002;
    let d = dir();
    let a = d.path().join("a.bin");
    let b = d.path().join("b.bin");
    fs::write(&a, vec![7u8; 8192]).unwrap();
    fs::write(&b, vec![7u8; 8192]).unwrap();
    let f = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(7)
        .open(&b)
        .unwrap();
    // SAFETY: valid file handle; no security attributes; mapping of the whole file.
    let section = unsafe {
        CreateFileMappingW(
            f.as_raw_handle(),
            ptr::null(),
            PAGE_READWRITE,
            0,
            0,
            ptr::null(),
        )
    };
    assert!(!section.is_null());
    // SAFETY: valid section handle; whole view.
    let view = unsafe { MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, 0) };
    assert!(!view.is_null());
    // Only the view is left: the section and the file handle are closed.
    // SAFETY: the section handle is closed once; the view keeps the section alive.
    unsafe { CloseHandle(section) };
    drop(f);
    let r = WinHardlinkOps::new().open_pair(&a, &b).err();
    // SAFETY: the view mapped above, unmapped once.
    unsafe { UnmapViewOfFile(view) };
    assert_eq!(r, Some(HardlinkError::Refused(HardlinkRefusal::InUse)));
}
