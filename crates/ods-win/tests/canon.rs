//! Path canonicalization and system locations on the real system (M3-01). Non-elevated and
//! read-only except for files created in temporary directories.

#![cfg(windows)]

use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::process::Command;

use ods_core::canon::CanonicalPath;
use ods_core::denylist::{DenyDecision, DenyReason, Denylist};
use ods_win::canon::{canonicalize, hardlink_names, system_locations};
use windows::Win32::Storage::FileSystem::GetShortPathNameW;
use windows::core::PCWSTR;

fn canon(p: impl AsRef<Path>) -> CanonicalPath {
    let p = p.as_ref();
    canonicalize(p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

/// The 8.3 alias of an existing path, if short names are enabled on its volume.
fn short_path(p: &Path) -> Option<PathBuf> {
    let wide: Vec<u16> = p.as_os_str().encode_wide().chain([0]).collect();
    let mut buf = vec![0u16; 1024];
    // SAFETY: `wide` is NUL-terminated; `buf` is writable, its length passed by the wrapper.
    let n = unsafe { GetShortPathNameW(PCWSTR(wide.as_ptr()), Some(&mut buf)) } as usize;
    if n == 0 || n >= buf.len() {
        return None;
    }
    let s = PathBuf::from(std::ffi::OsString::from_wide(&buf[..n]));
    (s != p).then_some(s)
}

fn windows_dir() -> PathBuf {
    PathBuf::from(std::env::var_os("SystemRoot").expect("SystemRoot"))
}

#[test]
fn canon_real_forms_agree() {
    let win = windows_dir();
    let c = canon(&win);
    assert!(
        c.volume().starts_with('{') && c.volume().ends_with('}'),
        "{c:?}"
    );
    assert_eq!(c.volume(), c.volume().to_lowercase());
    assert_eq!(c.rel().to_lowercase(), "windows");

    let s = win.to_string_lossy().to_string();
    let forms = [
        s.to_uppercase(),
        s.to_lowercase(),
        format!(r"{s}\"),
        s.replace('\\', "/"),
        format!(r"\\?\{s}"),
        format!(r"\\.\{s}"),
        format!(r"{s}\System32\.."),
        format!(r"{s}\.\."),
    ];
    for f in &forms {
        assert_eq!(canon(f), c, "{f}");
    }
    // Volume GUID form.
    let v = format!(r"\\?\Volume{}\{}", c.volume().to_uppercase(), c.rel());
    assert_eq!(canon(&v).folded(), c.folded());
    // Case of the result comes from the file system, not from the input.
    assert_eq!(canon(s.to_uppercase()).rel(), c.rel());
}

#[test]
fn canon_real_missing_tail_kept() {
    let win = windows_dir();
    let c = canon(win.join(r"ods-no-such-dir\sub\File.TXT"));
    assert_eq!(c.volume(), canon(&win).volume());
    assert!(c.rel().ends_with("ods-no-such-dir/sub/File.TXT"), "{c:?}");
    // A missing drive-root child.
    let root = PathBuf::from(format!("{}\\", &win.to_string_lossy()[..2]));
    let c = canon(root.join("ods-no-such-root-dir"));
    assert_eq!(c.rel(), "ods-no-such-root-dir");
    assert_eq!(canon(&root).rel(), "");
}

#[test]
fn canon_real_short_names_resolved() {
    let dir = tempfile::tempdir().unwrap();
    let long = dir.path().join("Long Folder Name For Canon");
    std::fs::create_dir(&long).unwrap();
    std::fs::write(long.join("a file with a long name.txt"), b"x").unwrap();
    let Some(short) = short_path(&long) else {
        eprintln!("8.3 names disabled on the temp volume; skipping");
        return;
    };
    assert_ne!(short, long);
    assert_eq!(canon(&short), canon(&long));
    let f = long.join("a file with a long name.txt");
    if let Some(sf) = short_path(&f) {
        assert_eq!(canon(&sf), canon(&f));
    }
    // A missing tail below a short-named folder: the existing part is resolved.
    let c = canon(short.join("missing").join("x"));
    assert_eq!(c, canon(&long).join("missing").join("x"));
}

#[test]
fn canon_real_progra_1_does_not_evade_denylist() {
    let loc = system_locations();
    let list = Denylist::new(&loc);
    let pf = PathBuf::from(std::env::var_os("ProgramFiles").expect("ProgramFiles"));
    let Some(short) = short_path(&pf) else {
        eprintln!("8.3 names disabled on the system volume; skipping");
        return;
    };
    let c = canon(short.join(r"SomeVendor\app.exe"));
    assert_eq!(c, canon(&pf).join("SomeVendor").join("app.exe"));
    assert_eq!(list.check(&c), Some(DenyReason::ProgramFiles));
}

#[test]
fn canon_real_junction_resolved_in_ancestors() {
    let dir = tempfile::tempdir().unwrap();
    let r = dir.path();
    std::fs::create_dir(r.join("target")).unwrap();
    std::fs::write(r.join("target").join("f.txt"), b"x").unwrap();
    let ok = Command::new("cmd")
        .args(["/c", "mklink", "/J", "j", "target"])
        .current_dir(r)
        .output()
        .is_ok_and(|o| o.status.success());
    assert!(ok, "mklink /J failed");
    let target = canon(r.join("target"));
    // Through the junction: resolved to the target, also for a missing tail.
    assert_eq!(canon(r.join(r"j\f.txt")), target.join("f.txt"));
    assert_eq!(
        canon(r.join(r"j\missing\x")),
        target.join("missing").join("x")
    );
    // The junction itself is not followed.
    assert_eq!(canon(r.join("j")), canon(r).join("j"));
}

#[test]
fn canon_real_hardlink_names() {
    let dir = tempfile::tempdir().unwrap();
    let r = dir.path();
    std::fs::create_dir(r.join("a")).unwrap();
    std::fs::create_dir(r.join("Second Dir")).unwrap();
    let f = r.join("a").join("orig.bin");
    std::fs::write(&f, b"data").unwrap();
    let link = r.join("Second Dir").join("Link Name.bin");
    std::fs::hard_link(&f, &link).unwrap();

    let mut names = hardlink_names(&f).unwrap();
    names.sort();
    let mut expect = vec![canon(&f), canon(&link)];
    expect.sort();
    assert_eq!(names, expect);

    // Same set from the other name.
    let mut other = hardlink_names(&link).unwrap();
    other.sort();
    assert_eq!(other, expect);

    let single = r.join("single.bin");
    std::fs::write(&single, b"x").unwrap();
    assert_eq!(hardlink_names(&single).unwrap(), vec![canon(&single)]);
    assert!(hardlink_names(&r.join("missing.bin")).is_err());
}

#[test]
fn canon_real_system_locations_and_denylist() {
    let loc = system_locations();
    let windows = loc.windows.clone().expect("Windows");
    assert_eq!(windows, canon(windows_dir()));
    assert!(loc.program_files.is_some());
    assert!(loc.program_files_x86.is_some());
    assert!(loc.program_data.is_some());
    let profile = loc.current_profile.clone().expect("Profile");
    let root = loc.user_profiles_root.clone().expect("UserProfiles");
    assert!(profile.starts_with(&root) || profile.volume() != root.volume());
    let others = loc.other_profiles.clone().expect("ProfileList");
    assert!(!others.contains(&profile));
    // The system profile is listed (S-1-5-18).
    assert!(others.iter().any(|p| p.starts_with(&windows)), "{others:?}");
    assert!(loc.local_app_data.as_ref().unwrap().starts_with(&profile));
    assert!(loc.user_temp.is_some());

    let list = Denylist::new(&loc);
    let kernel = canon(windows_dir().join(r"System32\kernel32.dll"));
    assert_eq!(list.check(&kernel), Some(DenyReason::SystemRoot));
    let downloads = profile.join("Downloads").join("x.iso");
    assert_eq!(list.decide(&downloads), DenyDecision::Allowed);
    assert_eq!(
        list.decide(&canon(windows_dir().join(r"Temp\ods-x.tmp"))),
        DenyDecision::Exception(ods_core::denylist::DenyException::WindowsTemp)
    );
    // Boot volume root files.
    let boot_root = CanonicalPath::new(windows.volume(), "");
    assert_eq!(
        list.check(&boot_root.join("pagefile.sys")),
        Some(DenyReason::PagingFile)
    );
    assert_eq!(list.check(&boot_root), Some(DenyReason::VolumeRoot));
}

#[test]
fn canon_real_unsupported_forms() {
    assert!(canonicalize(Path::new(r"\\?\GLOBALROOT\Device\HarddiskVolume1\x")).is_err());
    assert!(canonicalize(Path::new("")).is_err());
}
