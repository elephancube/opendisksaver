//! Permanent deletion (only with the user's per-operation consent, §10.2).
//!
//! Implemented with plain Win32 file APIs (via `std::fs`: `DeleteFileW` / `RemoveDirectoryW`
//! with long-path support) rather than `IFileOperation` without `FOFX_RECYCLEONDELETE`:
//! - no shell UI can appear (elevation prompts, "connected files" handling);
//! - per-item results are direct, and nothing depends on the STA thread;
//! - the traversal is under our control, which matters for cloud placeholders: a directory
//!   marked `RECALL_ON_OPEN` / `RECALL_ON_DATA_ACCESS` is never enumerated (enumerating it
//!   would make the sync provider download its listing), the item fails instead.
//!
//! Links are never followed: a junction or symbolic link (top-level or inside a tree) is
//! removed itself, its target is untouched. Attributes are read without opening files
//! (`symlink_metadata` uses `FILE_FLAG_OPEN_REPARSE_POINT`; directory entries come from the
//! enumeration data), and each directory is re-checked right before descending. A race in
//! which a directory is swapped for a junction between that check and the enumeration cannot
//! gain anything: this process runs unelevated as the user who could delete the target anyway.
//!
//! Read-only files are deleted (their read-only attribute is cleared first), as Explorer does
//! after confirmation — consent was given in the preview.

use std::fs;
use std::io;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};

use ods_core::journal::Outcome;
use ods_core::recycle::{BatchReport, StopReason};
use ods_core::scan::CancelToken;

use super::mapping::is_volume_gone_win32;

const FILE_ATTRIBUTE_READONLY: u32 = 0x1;
const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
const FILE_ATTRIBUTE_RECALL_ON_OPEN: u32 = 0x4_0000;
const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;
/// Win32 `ERROR_CANT_ACCESS_FILE`, reported when a directory is a cloud placeholder that would
/// have to be enumerated (refused by us, not an OS failure).
const REFUSED_CLOUD: i32 = 1920;

/// Deletes a file, clearing the read-only attribute if that is what blocks it.
pub(crate) fn remove_file_forced(p: &Path) -> io::Result<()> {
    match fs::remove_file(p) {
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            let md = fs::symlink_metadata(p)?;
            if md.file_attributes() & FILE_ATTRIBUTE_READONLY == 0 {
                return Err(e);
            }
            let mut perm = md.permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            perm.set_readonly(false);
            fs::set_permissions(p, perm)?;
            fs::remove_file(p)
        }
        r => r,
    }
}

fn is_dir(attrs: u32) -> bool {
    attrs & FILE_ATTRIBUTE_DIRECTORY != 0
}

fn is_reparse(attrs: u32) -> bool {
    attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

fn is_cloud_dir(attrs: u32) -> bool {
    is_dir(attrs)
        && attrs & (FILE_ATTRIBUTE_RECALL_ON_OPEN | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS) != 0
}

fn refused_cloud() -> io::Error {
    io::Error::from_raw_os_error(REFUSED_CLOUD)
}

/// Removes a link or an empty-able directory entry without following it.
fn remove_entry(p: &Path, attrs: u32) -> io::Result<()> {
    if is_dir(attrs) {
        if is_reparse(attrs) && !is_cloud_dir(attrs) {
            // Junction / directory symlink: removes the link only.
            fs::remove_dir(p)
        } else if is_cloud_dir(attrs) {
            Err(refused_cloud())
        } else {
            delete_tree(p)
        }
    } else {
        remove_file_forced(p)
    }
}

fn delete_tree(dir: &Path) -> io::Result<()> {
    // Re-check right before enumerating (see module docs).
    let md = fs::symlink_metadata(dir)?;
    let a = md.file_attributes();
    if !is_dir(a) || is_reparse(a) || is_cloud_dir(a) {
        return remove_entry(dir, a);
    }
    for e in fs::read_dir(dir)? {
        let e = e?;
        // From the enumeration data: no open, no recall.
        let attrs = e.metadata()?.file_attributes();
        remove_entry(&e.path(), attrs)?;
    }
    match fs::remove_dir(dir) {
        Err(e)
            if e.kind() == io::ErrorKind::PermissionDenied && a & FILE_ATTRIBUTE_READONLY != 0 =>
        {
            let mut perm = md.permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            perm.set_readonly(false);
            fs::set_permissions(dir, perm)?;
            fs::remove_dir(dir)
        }
        r => r,
    }
}

/// Deletes one item (file, directory tree or link) permanently.
pub(crate) fn delete_item(p: &Path) -> io::Result<()> {
    let md = fs::symlink_metadata(p)?;
    remove_entry(p, md.file_attributes())
}

fn code_of(e: &io::Error) -> u32 {
    match e.raw_os_error() {
        Some(c) => 0x8007_0000 | (c as u32 & 0xFFFF),
        None => 0x8000_4005,
    }
}

/// Deletes `items` permanently, in order; stops on cancel and when a volume disappears.
pub(crate) fn delete_batch(items: &[PathBuf], cancel: &CancelToken) -> BatchReport {
    let mut outcomes = Vec::with_capacity(items.len());
    let mut stop = None;
    for p in items {
        if stop.is_none() && cancel.is_cancelled() {
            stop = Some(StopReason::Cancelled);
        }
        if let Some(s) = stop {
            outcomes.push(Outcome::NotRun {
                reason: StopReason::not_run_reason(s),
            });
            continue;
        }
        outcomes.push(match delete_item(p) {
            Ok(()) => Outcome::Succeeded { recycle_id: None },
            Err(e) => {
                if e.raw_os_error()
                    .is_some_and(|c| is_volume_gone_win32(c as u32))
                {
                    stop = Some(StopReason::VolumeGone);
                }
                Outcome::Failed {
                    code: code_of(&e),
                    message: (e.raw_os_error() == Some(REFUSED_CLOUD))
                        .then(|| "cloudPlaceholder".into()),
                }
            }
        });
    }
    BatchReport { outcomes, stop }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deletes_files_trees_readonly_and_links_without_following() {
        let t = tempfile::tempdir().unwrap();
        let keep = t.path().join("keep");
        fs::create_dir(&keep).unwrap();
        fs::write(keep.join("precious.txt"), b"x").unwrap();

        let f = t.path().join("f.txt");
        fs::write(&f, b"1").unwrap();
        let ro = t.path().join("ro.txt");
        fs::write(&ro, b"1").unwrap();
        let mut perm = fs::metadata(&ro).unwrap().permissions();
        perm.set_readonly(true);
        fs::set_permissions(&ro, perm.clone()).unwrap();

        let d = t.path().join("tree");
        fs::create_dir_all(d.join("a/b")).unwrap();
        fs::write(d.join("a/b/c.txt"), b"c").unwrap();
        fs::write(d.join("a/ro.txt"), b"r").unwrap();
        fs::set_permissions(d.join("a/ro.txt"), perm).unwrap();
        // A junction inside the tree pointing at `keep`: removed, target untouched.
        let j = d.join("a").join("junction");
        let st = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&j)
            .arg(&keep)
            .output()
            .unwrap();
        assert!(st.status.success(), "{st:?}");
        // A top-level junction as an item.
        let tj = t.path().join("topjunction");
        let st = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&tj)
            .arg(&keep)
            .output()
            .unwrap();
        assert!(st.status.success());

        let missing = t.path().join("missing");
        let r = delete_batch(
            &[f.clone(), ro.clone(), d.clone(), tj.clone(), missing],
            &CancelToken::new(),
        );
        assert_eq!(r.stop, None);
        assert!(matches!(
            r.outcomes[0],
            Outcome::Succeeded { recycle_id: None }
        ));
        assert!(
            matches!(r.outcomes[1], Outcome::Succeeded { .. }),
            "{:?}",
            r.outcomes[1]
        );
        assert!(
            matches!(r.outcomes[2], Outcome::Succeeded { .. }),
            "{:?}",
            r.outcomes[2]
        );
        assert!(
            matches!(r.outcomes[3], Outcome::Succeeded { .. }),
            "{:?}",
            r.outcomes[3]
        );
        assert!(matches!(
            r.outcomes[4],
            Outcome::Failed {
                code: 0x8007_0002,
                ..
            }
        ));
        assert!(!f.exists() && !ro.exists() && !d.exists() && fs::symlink_metadata(&tj).is_err());
        assert!(
            keep.join("precious.txt").exists(),
            "junction target must survive"
        );
    }

    #[test]
    fn cancel_stops_before_items() {
        let t = tempfile::tempdir().unwrap();
        let f = t.path().join("f");
        fs::write(&f, b"1").unwrap();
        let c = CancelToken::new();
        c.cancel();
        let r = delete_batch(std::slice::from_ref(&f), &c);
        assert_eq!(r.stop, Some(StopReason::Cancelled));
        assert!(f.exists());
    }

    #[test]
    fn cloud_dirs_are_not_entered() {
        assert!(is_cloud_dir(
            FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_RECALL_ON_OPEN
        ));
        assert!(!is_cloud_dir(FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS)); // a file
        let e = remove_entry(
            Path::new(r"C:\does-not-matter"),
            FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_RECALL_ON_OPEN,
        )
        .unwrap_err();
        assert_eq!(e.raw_os_error(), Some(REFUSED_CLOUD));
    }
}
