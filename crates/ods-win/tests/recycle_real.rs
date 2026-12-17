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

use ods_core::journal::{NotRunReason, Outcome};
use ods_core::recycle::{
    NotRecyclableReason, Recyclability, RecycleBin, RecycleCandidate, RestoreError, assess,
};
use ods_core::scan::CancelToken;
use ods_core::volume::DriveType;
use ods_win::recycle::{WinRecycleBin, list_bin, parse_info_file, purge_from_bin};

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
        &[a.clone(), b.clone(), tree.clone(), missing.clone()],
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
        let back = f.bin.restore(id, orig).unwrap();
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
        f.bin.restore(&ids[0], &a),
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

    let r = f.bin.recycle(std::slice::from_ref(&p), &CancelToken::new());
    let id = id_of(&r.outcomes[0]);
    assert!(fs::symlink_metadata(&vp).is_err());
    // The journal path is the plain long path; restore accepts it.
    f.bin.restore(&id, &p).unwrap();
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
        .recycle(std::slice::from_ref(&shallow), &CancelToken::new());
    let id = id_of(&r.outcomes[0]);
    assert!(fs::symlink_metadata(&vp).is_err());
    f.bin.restore(&id, &shallow).unwrap();
    assert_eq!(fs::read_to_string(&vp).unwrap(), "long");
}

#[test]
fn restore_refuses_to_overwrite_and_checks_the_id() {
    let Some(f) = Fixture::new("conflict") else {
        return;
    };
    let x = f.file("x.txt", "old");
    let r = f.bin.recycle(std::slice::from_ref(&x), &CancelToken::new());
    let id = id_of(&r.outcomes[0]);

    fs::write(&x, "new").unwrap();
    assert_eq!(f.bin.restore(&id, &x), Err(RestoreError::Conflict));
    assert_eq!(
        fs::read_to_string(&x).unwrap(),
        "new",
        "existing file untouched"
    );
    assert!(Path::new(&id).exists(), "bin item untouched");

    let other = f.dir.join("other.txt");
    assert_eq!(f.bin.restore(&id, &other), Err(RestoreError::Mismatch));
    assert_eq!(
        f.bin.restore(&x.to_string_lossy(), &x),
        Err(RestoreError::InvalidId)
    );

    // After the item leaves the bin (as when the user empties it): distinct error.
    purge_from_bin(&id).unwrap();
    assert_eq!(f.bin.restore(&id, &x), Err(RestoreError::NotInRecycleBin));
}

#[test]
fn cancelled_batch_runs_nothing() {
    let Some(f) = Fixture::new("cancel") else {
        return;
    };
    let a = f.file("a.txt", "a");
    let c = CancelToken::new();
    c.cancel();
    let r = f.bin.recycle(std::slice::from_ref(&a), &c);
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
    // Same item twice, long and short form: one succeeds, the other fails (already gone);
    // neither is lost or misattributed.
    let r = f
        .bin
        .recycle(&[PathBuf::from(&short), p.clone()], &CancelToken::new());
    let id = id_of(&r.outcomes[0]);
    assert!(
        matches!(r.outcomes[1], Outcome::Failed { .. }),
        "{:?}",
        r.outcomes[1]
    );
    f.bin.restore(&id, &p).unwrap();
    assert_eq!(fs::read_to_string(&p).unwrap(), "s");
}

#[test]
fn permanent_delete_removes_test_files() {
    let Some(f) = Fixture::new("perm") else {
        return;
    };
    let a = f.file("p/a.txt", "a");
    let r = f.bin.delete_permanently(
        &[f.dir.join("p")],
        ods_core::recycle::PermanentDeleteConsent::granted_for_this_operation(),
        &CancelToken::new(),
    );
    assert_eq!(r.outcomes, vec![Outcome::Succeeded { recycle_id: None }]);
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
