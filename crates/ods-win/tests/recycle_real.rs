//! Real Recycle Bin round trips (M3-06): recycle → `PostDeleteItem` ids → restore.
//!
//! Every test works only on files it creates in a fresh directory under `%TEMP%`, and a guard
//! permanently removes from the Recycle Bin exactly the items whose recorded original path lies
//! in that directory (also when the test fails), so the user's Recycle Bin ends as it was. The
//! bin is never emptied and no other item is touched. A test is skipped (passes with a note)
//! when `%TEMP%` is not on a fixed drive with a working Recycle Bin, or when the test's few
//! kilobytes could overflow the bin (which would make Windows purge the user's oldest items).

#![cfg(windows)]

use std::fs;
use std::path::{Path, PathBuf};

use ods_core::cloud::{SyncRoot, SyncRootSource, SyncRoots};
use ods_core::journal::{NotRunReason, Outcome};
use ods_core::pipeline::{Expected, Revalidator};
use ods_core::recycle::mock::unchecked_restore;
use ods_core::recycle::{
    BatchItem, ItemIdentity, NotRecyclableReason, Recyclability, RecycleBin, RecycleCandidate,
    RestoreCheck, RestoreError, assess, unchecked_items,
};
use ods_core::scan::CancelToken;
use ods_core::volume::DriveType;
use ods_win::recycle::{WinRecycleBin, list_bin, parse_info_file, purge_from_bin};
use ods_win::revalidate::WinRevalidator;

fn items(paths: &[PathBuf]) -> Vec<BatchItem> {
    unchecked_items(paths)
}

/// The item at `p` with its identity as it is now (what the pipeline passes after
/// re-validation).
fn checked(p: &Path) -> BatchItem {
    let o = WinRevalidator.observe(p).unwrap();
    BatchItem {
        path: p.to_path_buf(),
        identity: Some(ItemIdentity {
            expected: Expected {
                is_dir: o.attrs.is_dir(),
                attrs: o.attrs,
                reparse_tag: o.reparse_tag,
                size: o.size,
                modified: o.modified,
                fs_id: o.fs_id,
                link_count: o.link_count,
            },
            volume_serial: o.volume_serial.unwrap(),
            fs_id_stable: true,
            canonical: o.final_path.unwrap(),
        }),
    }
}

/// No recorded canonical path, this machine's denylist, no sync folders.
fn no_check() -> RestoreCheck<'static> {
    static DENYLIST: std::sync::LazyLock<ods_core::denylist::Denylist> =
        std::sync::LazyLock::new(|| {
            ods_core::denylist::Denylist::new(&ods_win::canon::system_locations())
        });
    RestoreCheck {
        denylist: &DENYLIST,
        ..unchecked_restore()
    }
}

fn key(p: &Path) -> String {
    let s = p.to_string_lossy().replace('/', "\\");
    let s = s.strip_prefix(r"\\?\").unwrap_or(&s).to_lowercase();
    s.trim_end_matches('\\').to_owned()
}

/// The test directory plus Recycle Bin cleanup.
struct Fixture {
    dir: PathBuf,
    root: PathBuf,
    bin: WinRecycleBin,
}

impl Fixture {
    /// `None` (skip) if the environment cannot run the test safely.
    fn new(name: &str) -> Option<Self> {
        let dir = std::env::temp_dir().join(format!(
            "ods-recycle-test-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let dir = dunce(&dir);
        let root: PathBuf = dir.components().take(2).collect();
        let bin = WinRecycleBin::new().unwrap();
        let f = Self { dir, root, bin };
        let canon = ods_win::canon::canonicalize(&f.dir).ok()?;
        let vb = f.bin.volume_bin(canon.volume());
        if vb.drive != DriveType::Fixed || vb.nuke_on_delete {
            eprintln!("SKIP {name}: temp dir not on a fixed drive with a Recycle Bin ({vb:?})");
            return None;
        }
        // 1 MiB of headroom for the test's items, else skip rather than risk a purge.
        let a = assess(
            &f.bin,
            &[RecycleCandidate::new(canon.volume(), 1024 * 1024)],
        );
        if !a.all_recyclable() {
            eprintln!(
                "SKIP {name}: Recycle Bin too full or unknown ({:?})",
                a.items
            );
            return None;
        }
        Some(f)
    }

    fn file(&self, rel: &str, content: &str) -> PathBuf {
        let p = self.dir.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, content).unwrap();
        p
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let prefix = key(&self.dir) + "\\";
        if let Ok(entries) = list_bin(&self.root) {
            for e in entries {
                if key(&e.info.original).starts_with(&prefix)
                    && let Err(err) = purge_from_bin(&e.recycle_id.to_string_lossy())
                {
                    eprintln!("cleanup: could not purge a test item: {err}");
                }
            }
        }
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// `%TEMP%` may contain an 8.3 alias (`C:\Users\LONGNA~1\…`); resolve it so expectations
/// compare long names.
fn dunce(p: &Path) -> PathBuf {
    let c = fs::canonicalize(p).unwrap();
    let s = c.to_string_lossy().into_owned();
    PathBuf::from(s.strip_prefix(r"\\?\").unwrap_or(&s))
}

fn id_of(o: &Outcome) -> String {
    match o {
        Outcome::Succeeded {
            recycle_id: Some(id),
            ..
        } => id.clone(),
        other => panic!("expected success with a recycle id, got {other:?}"),
    }
}

#[test]
fn recycle_files_and_directory_then_restore() {
    let Some(f) = Fixture::new("roundtrip") else {
        return;
    };
    let a = f.file("a.txt", "alpha");
    let b = f.file("B File.TXT", "bravo");
    f.file("tree/sub/c.txt", "charlie");
    f.file("tree/d.txt", "delta");
    let tree = f.dir.join("tree");
    let missing = f.dir.join("missing.txt");

    let r = f.bin.recycle(
        &items(&[a.clone(), b.clone(), tree.clone(), missing.clone()]),
        &CancelToken::new(),
    );
    assert_eq!(r.stop, None, "{r:?}");
    let ids: Vec<String> = r.outcomes[..3].iter().map(id_of).collect();
    assert!(
        matches!(r.outcomes[3], Outcome::Failed { .. }),
        "missing item: {:?}",
        r.outcomes[3]
    );
    for p in [&a, &b, &tree] {
        assert!(fs::symlink_metadata(p).is_err(), "{p:?} still exists");
    }
    for (id, orig) in ids.iter().zip([&a, &b, &tree]) {
        eprintln!("recycle id shape: {}", mask(id));
        let r = Path::new(id);
        assert!(r.exists(), "recycle id does not exist on disk");
        let name = r.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.starts_with("$R"), "{name}");
        let info = fs::read(r.with_file_name(format!("$I{}", &name[2..]))).unwrap();
        let info = parse_info_file(&info).unwrap();
        assert_eq!(key(&info.original), key(orig));
    }

    for (id, orig) in ids.iter().zip([&a, &b, &tree]) {
        let back = f.bin.restore(id, orig, &no_check()).unwrap();
        assert_eq!(key(&back), key(orig));
        assert!(!Path::new(id).exists(), "$R item left behind");
    }
    assert_eq!(fs::read_to_string(&a).unwrap(), "alpha");
    assert_eq!(fs::read_to_string(&b).unwrap(), "bravo");
    assert_eq!(
        fs::read_to_string(tree.join("sub").join("c.txt")).unwrap(),
        "charlie"
    );
    assert_eq!(fs::read_to_string(tree.join("d.txt")).unwrap(), "delta");

    // Restoring twice: the item is no longer in the bin.
    assert_eq!(
        f.bin.restore(&ids[0], &a, &no_check()),
        Err(RestoreError::NotInRecycleBin)
    );
}

/// Hides the user SID (privacy in logs) while showing the id's shape.
fn mask(id: &str) -> String {
    id.split('\\')
        .map(|c| if c.starts_with("S-1-") { "<SID>" } else { c })
        .collect::<Vec<_>>()
        .join("\\")
}

#[test]
fn long_path() {
    let Some(f) = Fixture::new("long") else {
        return;
    };
    let seg = "x".repeat(60);
    let rel = format!("{seg}\\{seg}\\{seg}\\{seg}\\{seg}\\long file.txt");
    let p = f.dir.join(&rel);
    assert!(p.as_os_str().len() > 300);
    let vp = PathBuf::from(format!(r"\\?\{}", p.display()));
    fs::create_dir_all(vp.parent().unwrap()).unwrap();
    fs::write(&vp, "long").unwrap();

    let r = f
        .bin
        .recycle(&items(std::slice::from_ref(&p)), &CancelToken::new());
    let id = id_of(&r.outcomes[0]);
    assert!(fs::symlink_metadata(&vp).is_err());
    // The journal path is the plain long path; restore accepts it.
    f.bin.restore(&id, &p, &no_check()).unwrap();
    assert_eq!(fs::read_to_string(&vp).unwrap(), "long");

    // A folder whose contents would be too long inside the bin: the shell would show its
    // modal "delete permanently?" dialog (FOF_WANTNUKEWARNING), so assessment must exclude it
    // beforehand. Not executed here (the dialog would block the test).
    let top = f.dir.join(&seg);
    let rel_len = rel.len() - seg.len() - 1; // path below `top`
    let canon = ods_win::canon::canonicalize(&top).unwrap();
    let a = assess(
        &f.bin,
        &[RecycleCandidate {
            subtree_rel_len: Some(rel_len as u32),
            ..RecycleCandidate::new(canon.volume(), 4)
        }],
    );
    assert_eq!(
        a.items[0],
        Recyclability::NotRecyclable(NotRecyclableReason::PathTooLong)
    );
    // The same tree minus two levels fits and is recycled as a whole.
    let shallow = f.dir.join(&seg).join(&seg).join(&seg);
    let a = assess(
        &f.bin,
        &[RecycleCandidate {
            subtree_rel_len: Some((rel_len - 3 * (seg.len() + 1)) as u32),
            ..RecycleCandidate::new(canon.volume(), 4)
        }],
    );
    assert!(a.all_recyclable(), "{:?}", a.items);
    let r = f
        .bin
        .recycle(&items(std::slice::from_ref(&shallow)), &CancelToken::new());
    let id = id_of(&r.outcomes[0]);
    assert!(fs::symlink_metadata(&vp).is_err());
    f.bin.restore(&id, &shallow, &no_check()).unwrap();
    assert_eq!(fs::read_to_string(&vp).unwrap(), "long");
}

#[test]
fn restore_refuses_to_overwrite_and_checks_the_id() {
    let Some(f) = Fixture::new("conflict") else {
        return;
    };
    let x = f.file("x.txt", "old");
    let r = f
        .bin
        .recycle(&items(std::slice::from_ref(&x)), &CancelToken::new());
    let id = id_of(&r.outcomes[0]);

    fs::write(&x, "new").unwrap();
    assert_eq!(
        f.bin.restore(&id, &x, &no_check()),
        Err(RestoreError::Conflict)
    );
    assert_eq!(
        fs::read_to_string(&x).unwrap(),
        "new",
        "existing file untouched"
    );
    assert!(Path::new(&id).exists(), "bin item untouched");

    let other = f.dir.join("other.txt");
    assert_eq!(
        f.bin.restore(&id, &other, &no_check()),
        Err(RestoreError::Mismatch)
    );
    assert_eq!(
        f.bin.restore(&x.to_string_lossy(), &x, &no_check()),
        Err(RestoreError::InvalidId)
    );

    // After the item leaves the bin (as when the user empties it): distinct error.
    purge_from_bin(&id).unwrap();
    assert_eq!(
        f.bin.restore(&id, &x, &no_check()),
        Err(RestoreError::NotInRecycleBin)
    );
}

#[test]
fn cancelled_batch_runs_nothing() {
    let Some(f) = Fixture::new("cancel") else {
        return;
    };
    let a = f.file("a.txt", "a");
    let c = CancelToken::new();
    c.cancel();
    let r = f.bin.recycle(&items(std::slice::from_ref(&a)), &c);
    assert_eq!(
        r.outcomes,
        vec![Outcome::NotRun {
            reason: NotRunReason::Cancelled
        }]
    );
    assert!(a.exists());
}

#[test]
fn short_name_input_maps_back() {
    let Some(f) = Fixture::new("short") else {
        return;
    };
    let p = f.file("A Rather Long File Name.text", "s");
    let out = std::process::Command::new("cmd")
        .arg("/C")
        .arg(format!("for %I in (\"{}\") do @echo %~sI", p.display()))
        .output()
        .unwrap();
    let short = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if short.is_empty() || key(Path::new(&short)) == key(&p) || !short.contains('~') {
        eprintln!("SKIP short_name_input_maps_back: no 8.3 names on this volume");
        return;
    }
    // Same item twice, short and long form: both name the same object (checked by opening
    // them), so one is recycled and the other fails (already gone); neither is lost or
    // misattributed.
    let r = f.bin.recycle(
        &items(&[PathBuf::from(&short), p.clone()]),
        &CancelToken::new(),
    );
    let id = id_of(&r.outcomes[0]);
    assert!(
        matches!(r.outcomes[1], Outcome::Failed { .. }),
        "{:?}",
        r.outcomes[1]
    );
    f.bin.restore(&id, &p, &no_check()).unwrap();
    assert_eq!(fs::read_to_string(&p).unwrap(), "s");
}

#[test]
fn permanent_delete_removes_test_files() {
    let Some(f) = Fixture::new("perm") else {
        return;
    };
    let a = f.file("p/a.txt", "a");
    let r = f.bin.delete_permanently(
        &items(&[f.dir.join("p")]),
        ods_core::recycle::PermanentDeleteConsent::granted_for_this_operation(),
        &CancelToken::new(),
    );
    assert_eq!(r.outcomes, vec![Outcome::succeeded(None)]);
    assert!(!a.exists());
    let prefix = key(&f.dir);
    assert!(
        list_bin(&f.root)
            .unwrap()
            .iter()
            .all(|e| !key(&e.info.original).starts_with(&prefix)),
        "nothing went to the Recycle Bin"
    );
}

/// H1: `foo.` (created verbatim next to `foo`) is never recycled: the shell would parse it as
/// `foo`. The item fails without being queued, and both files are untouched.
#[test]
fn trailing_dot_name_is_never_recycled_as_its_sibling() {
    let Some(f) = Fixture::new("dot") else {
        return;
    };
    let plain = f.file("foo", "plain");
    let v = |rel: &str| PathBuf::from(format!(r"\\?\{}\{rel}", f.dir.display()));
    fs::write(v("foo."), "dot").unwrap();
    fs::create_dir(v("bar ")).unwrap();
    let bar = f.file("bar", "plain bar");
    for requested in [f.dir.join("foo."), v("foo."), f.dir.join("bar ")] {
        let r = f.bin.recycle(
            &items(std::slice::from_ref(&requested)),
            &CancelToken::new(),
        );
        assert!(
            matches!(&r.outcomes[0], Outcome::Failed { .. }),
            "{requested:?}: {:?}",
            r.outcomes[0]
        );
    }
    assert_eq!(fs::read_to_string(&plain).unwrap(), "plain");
    assert_eq!(fs::read_to_string(v("foo.")).unwrap(), "dot");
    assert_eq!(fs::read_to_string(&bar).unwrap(), "plain bar");
    assert!(fs::symlink_metadata(v("bar ")).is_ok());
    // Verbatim names are removed by hand: remove_dir_all of the fixture normalizes them.
    fs::remove_file(v("foo.")).unwrap();
    fs::remove_dir(v("bar ")).unwrap();
}

/// M1: an item replaced after re-validation (atomic save) is skipped right before the engine
/// moves it; the items after it are still recycled (in a new round), and the new contents
/// stay where they are.
#[test]
fn changed_item_is_skipped_right_before_recycling() {
    let Some(f) = Fixture::new("changed") else {
        return;
    };
    let a = f.file("a.txt", "a");
    let b = f.file("b.txt", "version 1");
    let c = f.file("c.txt", "c");
    let batch = vec![checked(&a), checked(&b), checked(&c)];
    let tmp = f.file("b.tmp", "version 22");
    fs::rename(&tmp, &b).unwrap();

    let r = f.bin.recycle(&batch, &CancelToken::new());
    assert_eq!(r.stop, None, "{r:?}");
    id_of(&r.outcomes[0]);
    assert!(
        matches!(&r.outcomes[1], Outcome::Skipped { reason } if reason != "notRecyclable"),
        "{:?}",
        r.outcomes[1]
    );
    id_of(&r.outcomes[2]);
    assert!(!a.exists() && !c.exists());
    assert_eq!(fs::read_to_string(&b).unwrap(), "version 22");
}

/// L2: restoring refuses when the original location now resolves elsewhere (a parent folder
/// swapped for a junction) or lies in a protected location; nothing is moved.
#[test]
fn restore_checks_where_the_item_would_land() {
    let Some(f) = Fixture::new("restorecheck") else {
        return;
    };
    let x = f.file(r"sub\x.txt", "x");
    let canon = ods_win::canon::canonicalize(&x).unwrap().journal_form();
    let r = f
        .bin
        .recycle(&items(std::slice::from_ref(&x)), &CancelToken::new());
    let id = id_of(&r.outcomes[0]);
    let base = RestoreCheck {
        canonical: Some(&canon),
        ..no_check()
    };

    // The parent folder is now a junction to another folder.
    let elsewhere = f.dir.join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    fs::rename(f.dir.join("sub"), f.dir.join("moved")).unwrap();
    let st = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(f.dir.join("sub"))
        .arg(&elsewhere)
        .output()
        .unwrap();
    assert!(st.status.success(), "{st:?}");
    assert_eq!(
        f.bin.restore(&id, &x, &base),
        Err(RestoreError::PathChanged)
    );
    assert!(Path::new(&id).exists(), "bin item untouched");
    assert!(!elsewhere.join("x.txt").exists());
    fs::remove_dir(f.dir.join("sub")).unwrap(); // the junction only
    fs::rename(f.dir.join("moved"), f.dir.join("sub")).unwrap();

    // Inside a sync folder (as if one was set up there meanwhile).
    let sync = SyncRoots::new([SyncRoot {
        path: ods_win::canon::canonicalize(&f.dir).unwrap(),
        display_path: String::new(),
        provider: "Test".into(),
        display_name: "Test".into(),
        registered: true,
        source: SyncRootSource::CloudFiles,
    }]);
    let protected = RestoreCheck {
        sync_roots: &sync,
        ..base
    };
    assert_eq!(
        f.bin.restore(&id, &x, &protected),
        Err(RestoreError::Protected)
    );
    assert!(Path::new(&id).exists(), "bin item untouched");

    // Unchanged location: restored.
    f.bin.restore(&id, &x, &base).unwrap();
    assert_eq!(fs::read_to_string(&x).unwrap(), "x");
}

/// Read-only: prints this machine's Recycle Bin facts for the system volume (no paths).
#[test]
fn system_volume_bin_facts() {
    let windir = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| r"C:\Windows".into());
    let canon = ods_win::canon::canonicalize(&windir).unwrap();
    let bin = WinRecycleBin::new().unwrap();
    let vb = bin.volume_bin(canon.volume());
    eprintln!(
        "system volume: drive={:?} size={:?} nuke={} capacity={:?} ({:?}) used={:?} default_formula={:?}",
        vb.drive,
        vb.volume_size,
        vb.nuke_on_delete,
        vb.capacity,
        vb.capacity_source,
        vb.used,
        vb.volume_size.map(ods_core::recycle::default_capacity)
    );
    assert_eq!(vb.drive, DriveType::Fixed);
    assert!(vb.volume_size.is_some());
    assert!(vb.capacity.is_some());
    assert!(vb.used.is_some(), "SHQueryRecycleBinW");
}

/// The DACL of `p` (a link itself, not its target) as SDDL, without the auto-inherit flags,
/// which do not change who has access.
fn dacl(p: &Path) -> String {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::{HANDLE, HLOCAL, LocalFree};
    use windows::Win32::Security::Authorization::{
        ConvertSecurityDescriptorToStringSecurityDescriptorW, GetSecurityInfo, SDDL_REVISION_1,
        SE_FILE_OBJECT,
    };
    use windows::Win32::Security::{DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR};
    use windows::core::PWSTR;

    // READ_CONTROL; FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS
    let h = fs::OpenOptions::new()
        .access_mode(0x0002_0000)
        .custom_flags(0x0020_0000 | 0x0200_0000)
        .open(p)
        .unwrap();
    let mut sd = PSECURITY_DESCRIPTOR::default();
    let mut s = PWSTR::null();
    // SAFETY: valid handle; out pointers are writable; both buffers are freed once below.
    let sddl = unsafe {
        let r = GetSecurityInfo(
            HANDLE(h.as_raw_handle()),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            None,
            None,
            None,
            None,
            Some(&mut sd),
        );
        assert!(r.is_ok(), "{r:?}");
        ConvertSecurityDescriptorToStringSecurityDescriptorW(
            sd,
            SDDL_REVISION_1,
            DACL_SECURITY_INFORMATION,
            &mut s,
            None,
        )
        .unwrap();
        let text = s.to_string().unwrap();
        LocalFree(Some(HLOCAL(s.0.cast())));
        LocalFree(Some(HLOCAL(sd.0)));
        text
    };
    let (flags, aces) = sddl.split_at(sddl.find('(').unwrap_or(sddl.len()));
    format!("{}{aces}", if flags.contains('P') { "P" } else { "" })
}

fn icacls(p: &Path, args: &[&str]) {
    let out = std::process::Command::new("icacls")
        .arg(p)
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "icacls {args:?}: {out:?}");
}

/// Windows replaces inherited permissions by those of the Recycle Bin folder when it recycles
/// an item; restoring must bring back the ones inherited from the original folder.
#[test]
fn restore_brings_back_inherited_permissions() {
    let Some(f) = Fixture::new("acl") else {
        return;
    };
    // An inheritable entry the Recycle Bin folder does not have (Users: read), as on the root
    // of a data drive.
    icacls(&f.dir, &["/grant", "*S-1-5-32-545:(OI)(CI)RX"]);
    let plain = f.file("plain.txt", "plain");
    let explicit = f.file("explicit.txt", "explicit");
    icacls(&explicit, &["/grant", "*S-1-5-11:R"]);
    let protected = f.file("protected.txt", "protected");
    icacls(&protected, &["/inheritance:d"]);
    icacls(&protected, &["/remove:g", "*S-1-5-32-545"]);
    let child = f.file("tree/sub/child.txt", "child");
    let inner_protected = f.file("tree/locked/inner.txt", "inner");
    let locked = inner_protected.parent().unwrap().to_path_buf();
    icacls(&locked, &["/inheritance:d"]);
    icacls(&locked, &["/remove:g", "*S-1-5-32-545"]);
    // A junction inside the recycled folder: its target must never be touched.
    let outside = f.file("outside/kept.txt", "kept");
    icacls(&outside, &["/grant", "*S-1-5-11:R"]);
    let junction = f.dir.join("tree").join("link");
    let out = std::process::Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .arg(&junction)
        .arg(outside.parent().unwrap())
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");

    let tree = f.dir.join("tree");
    let sub = child.parent().unwrap().to_path_buf();
    let watched = [
        &plain,
        &explicit,
        &protected,
        &tree,
        &sub,
        &child,
        &locked,
        &inner_protected,
        &junction,
        &outside,
        &outside.parent().unwrap().to_path_buf(),
    ]
    .map(|p| (p.clone(), dacl(p)));

    let top = [
        plain.clone(),
        explicit.clone(),
        protected.clone(),
        tree.clone(),
    ];
    let r = f.bin.recycle(&items(&top), &CancelToken::new());
    let ids: Vec<String> = r.outcomes.iter().map(id_of).collect();
    for (id, orig) in ids.iter().zip(&top) {
        f.bin.restore(id, orig, &no_check()).unwrap();
    }
    let wrong: Vec<String> = watched
        .iter()
        .filter(|(p, before)| dacl(p) != *before)
        .map(|(p, before)| {
            let rel = p.strip_prefix(&f.dir).unwrap().display();
            format!("{rel}:\n  before {before}\n  after  {}", dacl(p))
        })
        .collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
