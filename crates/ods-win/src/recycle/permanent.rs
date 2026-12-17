//! Permanent deletion (only with the user's per-operation consent, §10.2).
//!
//! Everything goes through **handles**, never through a path once an item is opened:
//!
//! 1. The item is opened by its **verbatim** path (`\\?\C:\…`: no Win32 normalization, so
//!    `foo.` is never read as its sibling `foo`) with `DELETE | FILE_READ_ATTRIBUTES |
//!    FILE_WRITE_ATTRIBUTES` only (no data access, never a recall), `FILE_FLAG_OPEN_REPARSE_POINT`
//!    (a link is opened as the link), `FILE_FLAG_BACKUP_SEMANTICS` and
//!    `FILE_FLAG_OPEN_NO_RECALL`, sharing read and write but **not delete**: while the handle
//!    is open nobody can rename or delete the item (so a folder cannot be swapped for a
//!    junction underneath us).
//! 2. The item's identity is checked **on that handle** against the scan-time state
//!    ([`ItemIdentity`]: type, reparse tag, cloud markers, volume serial, file id, size, last
//!    write time, final path). A mismatch skips the item; the window between this check and
//!    the deletion is closed because the deletion uses the same handle.
//! 3. Files and links are deleted through the handle (`FileDispositionInfoEx` with
//!    `DELETE | POSIX_SEMANTICS | IGNORE_READONLY_ATTRIBUTE`; on file systems without POSIX
//!    semantics, such as FAT on removable drives, the classic delete-on-close after clearing
//!    the read-only attribute through the handle).
//! 4. Folders are enumerated through a second handle that is verified to be the **same
//!    object** (file id, volume) as the one held, and not a reparse point; a folder is
//!    verified not to be a reparse point and not to carry cloud markers before it is
//!    enumerated. Each entry is
//!    opened like the item itself (by the parent's path plus its name) and its final path is
//!    verified to be inside the parent we hold open; a mismatch stops the item. Links inside
//!    are removed as links (never followed); placeholders (cloud files, ProjFS, HSM, …) and
//!    folders with any other reparse point are never enumerated or deleted: the item fails.
//!
//! Read-only files are deleted, as Explorer does after confirmation — consent was given in
//! the preview.

use std::mem::size_of;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::path::Path;
use std::ptr;

use ods_core::attrs::FileAttrs;
use ods_core::cloud::has_cloud_markers;
use ods_core::journal::Outcome;
use ods_core::pipeline::{ObserveError, Observed, SkipCode};
use ods_core::recycle::{BatchItem, BatchReport, ItemIdentity, StopReason};
use ods_core::scan::CancelToken;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::{
    CreateFileW, DELETE, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_READONLY, FILE_BASIC_INFO,
    FILE_DISPOSITION_FLAG_DELETE, FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE,
    FILE_DISPOSITION_FLAG_POSIX_SEMANTICS, FILE_DISPOSITION_INFO, FILE_DISPOSITION_INFO_EX,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_NO_RECALL, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_FULL_DIR_INFO, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_WRITE_ATTRIBUTES, FileBasicInfo, FileDispositionInfo,
    FileDispositionInfoEx, FileFullDirectoryInfo, GetFileInformationByHandleEx, OPEN_EXISTING,
    SYNCHRONIZE, SetFileInformationByHandle,
};
use windows::core::PCWSTR;

use super::mapping::is_volume_gone_win32;
use super::path::verbatim_wide;
use crate::canon::canonical_of_handle;
use crate::revalidate::observe_handle;

/// Win32 `ERROR_CANT_ACCESS_FILE`: reported (with a message key) for items we refuse to touch.
const ERROR_CANT_ACCESS_FILE: u32 = 1920;
/// Win32 `ERROR_NO_MORE_FILES`.
const ERROR_NO_MORE_FILES: u32 = 18;
/// Win32 codes meaning "this disposition class / flag is not supported here".
const UNSUPPORTED: [u32; 3] = [
    1,  /* INVALID_FUNCTION */
    50, /* NOT_SUPPORTED */
    87,
];

/// Why one item could not be deleted.
#[derive(Debug, Clone, PartialEq, Eq)]
enum DelError {
    /// An OS call failed with this Win32 code.
    Os(u32),
    /// We refused to touch something (message key for the journal, path-free).
    Refused(&'static str),
    /// The top-level item is no longer what the scan saw: skipped, nothing touched.
    Changed(SkipCode),
    /// The volume went away.
    VolumeGone(u32),
}

fn os(e: &windows::core::Error) -> DelError {
    let code = (e.code().0 as u32) & 0xFFFF;
    if is_volume_gone_win32(code) {
        DelError::VolumeGone(code)
    } else {
        DelError::Os(code)
    }
}

fn hresult(win32: u32) -> u32 {
    0x8007_0000 | (win32 & 0xFFFF)
}

/// Opens `path` (NUL-terminated wide string) for deletion without data access, not following
/// a reparse point, sharing read and write but not delete.
fn open_for_delete(path: &[u16]) -> Result<OwnedHandle, DelError> {
    // SAFETY: `path` is NUL-terminated and outlives the call; no security attributes or
    // template handle.
    let h = unsafe {
        CreateFileW(
            PCWSTR(path.as_ptr()),
            DELETE.0 | FILE_READ_ATTRIBUTES.0 | FILE_WRITE_ATTRIBUTES.0 | SYNCHRONIZE.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_OPEN_NO_RECALL,
            None,
        )
    }
    .map_err(|e| os(&e))?;
    // SAFETY: a new valid handle, owned from here on and closed once on drop.
    Ok(unsafe { OwnedHandle::from_raw_handle(h.0 as RawHandle) })
}

fn raw(h: &OwnedHandle) -> HANDLE {
    HANDLE(h.as_raw_handle())
}

fn observe(h: &OwnedHandle) -> Result<Observed, DelError> {
    observe_handle(h).map_err(|e| match e {
        ObserveError::VolumeGone => DelError::VolumeGone(21),
        ObserveError::AccessDenied => DelError::Os(5),
        ObserveError::NotFound => DelError::Os(2),
        ObserveError::Other(c) => DelError::Os(c),
    })
}

/// Deletes the object behind `h` (file, link or empty folder) through the handle.
fn dispose(h: &OwnedHandle, attrs: FileAttrs) -> Result<(), DelError> {
    let ex = FILE_DISPOSITION_INFO_EX {
        Flags: windows::Win32::Storage::FileSystem::FILE_DISPOSITION_INFO_EX_FLAGS(
            FILE_DISPOSITION_FLAG_DELETE.0
                | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS.0
                | FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE.0,
        ),
    };
    // SAFETY: valid handle; `ex` is a readable struct of the passed size.
    let r = unsafe {
        SetFileInformationByHandle(
            raw(h),
            FileDispositionInfoEx,
            ptr::from_ref(&ex).cast(),
            size_of::<FILE_DISPOSITION_INFO_EX>() as u32,
        )
    };
    match r {
        Ok(()) => return Ok(()),
        Err(e) if UNSUPPORTED.contains(&((e.code().0 as u32) & 0xFFFF)) => {}
        Err(e) => return Err(os(&e)),
    }
    // No POSIX semantics (FAT, exFAT, older systems): classic delete-on-close, after clearing
    // the read-only attribute through the same handle.
    if attrs.contains(FileAttrs::READONLY) {
        let mut a = attrs.0 & !FILE_ATTRIBUTE_READONLY.0;
        if a == 0 {
            a = FILE_ATTRIBUTE_NORMAL.0;
        }
        let basic = FILE_BASIC_INFO {
            FileAttributes: a,
            ..FILE_BASIC_INFO::default()
        };
        // SAFETY: valid handle; `basic` is readable (zero times = unchanged).
        unsafe {
            SetFileInformationByHandle(
                raw(h),
                FileBasicInfo,
                ptr::from_ref(&basic).cast(),
                size_of::<FILE_BASIC_INFO>() as u32,
            )
        }
        .map_err(|e| os(&e))?;
    }
    let d = FILE_DISPOSITION_INFO {
        DeleteFile: true.into(),
    };
    // SAFETY: valid handle; `d` is readable.
    unsafe {
        SetFileInformationByHandle(
            raw(h),
            FileDispositionInfo,
            ptr::from_ref(&d).cast(),
            size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    }
    .map_err(|e| os(&e))
}

/// Names in the folder held open as `path` (observed as `o`), without `.` / `..`. The folder
/// is opened a second time for listing (`ReOpenFile` refuses directories) and must be the
/// same object (file id and volume): the held handle shares no delete access, so the folder cannot have been
/// renamed or replaced meanwhile, and the check makes sure of it.
fn list(path: &[u16], o: &Observed) -> Result<Vec<Vec<u16>>, DelError> {
    // SAFETY: `path` is NUL-terminated and outlives the call.
    let lh = unsafe {
        CreateFileW(
            PCWSTR(path.as_ptr()),
            FILE_LIST_DIRECTORY.0 | SYNCHRONIZE.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_OPEN_NO_RECALL,
            None,
        )
    }
    .map_err(|e| os(&e))?;
    // SAFETY: a new valid handle owned from here on.
    let lh = unsafe { OwnedHandle::from_raw_handle(lh.0 as RawHandle) };
    let lo = observe(&lh)?;
    if lo.fs_id.is_none()
        || lo.fs_id != o.fs_id
        || lo.volume_serial != o.volume_serial
        || lo.reparse_tag.is_some()
        || !lo.attrs.is_dir()
    {
        return Err(DelError::Refused("contentsChanged"));
    }
    let mut buf = vec![0u64; 8 * 1024]; // 64 KiB, 8-byte aligned
    let mut names = Vec::new();
    loop {
        // SAFETY: valid handle; `buf` is writable for the passed size.
        let r = unsafe {
            GetFileInformationByHandleEx(
                raw(&lh),
                FileFullDirectoryInfo,
                buf.as_mut_ptr().cast(),
                (buf.len() * 8) as u32,
            )
        };
        match r {
            Ok(()) => {}
            Err(e) if (e.code().0 as u32) & 0xFFFF == ERROR_NO_MORE_FILES => break,
            Err(e) => return Err(os(&e)),
        }
        let base = buf.as_ptr().cast::<u8>();
        let mut off = 0usize;
        loop {
            // SAFETY: the OS wrote a chain of FILE_FULL_DIR_INFO records into `buf`; `off`
            // follows their NextEntryOffset links and stays inside the buffer.
            let info = unsafe { &*base.add(off).cast::<FILE_FULL_DIR_INFO>() };
            let len = info.FileNameLength as usize / 2;
            // SAFETY: the name has `len` UTF-16 units starting at `FileName`.
            let name = unsafe { std::slice::from_raw_parts(info.FileName.as_ptr(), len) };
            if name != [u16::from(b'.')] && name != [u16::from(b'.'), u16::from(b'.')] {
                names.push(name.to_vec());
            }
            if info.NextEntryOffset == 0 {
                break;
            }
            off += info.NextEntryOffset as usize;
        }
    }
    Ok(names)
}

fn child_path(parent: &[u16], name: &[u16]) -> Vec<u16> {
    let mut p: Vec<u16> = parent.to_vec();
    if p.last() == Some(&0) {
        p.pop();
    }
    if p.last() != Some(&u16::from(b'\\')) {
        p.push(u16::from(b'\\'));
    }
    p.extend_from_slice(name);
    p.push(0);
    p
}

/// Deletes the object behind `h` (opened by `path`), whose observation is `o`. Folders are
/// emptied first, entry by entry, through handles.
fn delete_open(h: &OwnedHandle, path: &[u16], o: &Observed) -> Result<(), DelError> {
    let is_reparse = o.attrs.contains(FileAttrs::REPARSE_POINT) || o.reparse_tag.is_some();
    if is_reparse && o.reparse_tag.is_link() {
        // A junction or symbolic link: remove the link only.
        return dispose(h, o.attrs);
    }
    if has_cloud_markers(o.attrs, o.reparse_tag) {
        return Err(DelError::Refused("cloudPlaceholder"));
    }
    if !o.attrs.is_dir() {
        return dispose(h, o.attrs);
    }
    if is_reparse {
        // A folder with another reparse point: never enumerated.
        return Err(DelError::Refused("unsupportedReparsePoint"));
    }
    let me = canonical_of_handle(h).map_err(|_| DelError::Refused("pathUnverified"))?;
    for name in list(path, o)? {
        let cp = child_path(path, &name);
        let ch = open_for_delete(&cp)?;
        let co = observe(&ch)?;
        // The entry must be inside the folder we hold open (an ancestor of it may have been
        // renamed or swapped since the item was opened).
        let want = me.join(&String::from_utf16_lossy(&name));
        if co.final_path.as_ref().map(|p| p.folded()) != Some(want.folded()) {
            return Err(DelError::Refused("contentsChanged"));
        }
        delete_open(&ch, &cp, &co)?;
    }
    dispose(h, o.attrs)
}

/// Deletes one item permanently, checking `identity` on the handle first.
fn delete_item(path: &Path, identity: Option<&ItemIdentity>) -> Result<(), DelError> {
    let w = verbatim_wide(path);
    let h = match open_for_delete(&w) {
        Ok(h) => h,
        // Gone or replaced before we could open it: the scan's item is not there.
        Err(DelError::Os(2 | 3)) if identity.is_some() => {
            return Err(DelError::Changed(SkipCode::Missing));
        }
        Err(e) => return Err(e),
    };
    let o = observe(&h)?;
    if let Some(id) = identity {
        id.check(&o).map_err(DelError::Changed)?;
    }
    delete_open(&h, &w, &o)
}

/// Deletes `items` permanently, in order; stops on cancel and when a volume disappears.
pub(crate) fn delete_batch(items: &[BatchItem], cancel: &CancelToken) -> BatchReport {
    let mut outcomes = Vec::with_capacity(items.len());
    let mut stop = None;
    for it in items {
        if stop.is_none() && cancel.is_cancelled() {
            stop = Some(StopReason::Cancelled);
        }
        if let Some(s) = stop {
            outcomes.push(Outcome::NotRun {
                reason: StopReason::not_run_reason(s),
            });
            continue;
        }
        outcomes.push(match delete_item(&it.path, it.identity.as_ref()) {
            Ok(()) => Outcome::succeeded(None),
            Err(DelError::Changed(code)) => Outcome::Skipped {
                reason: code.code().into(),
            },
            Err(DelError::Os(c)) => Outcome::Failed {
                code: hresult(c),
                message: None,
            },
            Err(DelError::Refused(m)) => Outcome::Failed {
                code: hresult(ERROR_CANT_ACCESS_FILE),
                message: Some(m.into()),
            },
            Err(DelError::VolumeGone(c)) => {
                stop = Some(StopReason::VolumeGone);
                Outcome::Failed {
                    code: hresult(c),
                    message: None,
                }
            }
        });
    }
    BatchReport { outcomes, stop }
}

/// Deletes `path` (a file, or a link as a link), read-only or not, through a handle and
/// without following links (used for items in the user's own Recycle Bin).
pub(crate) fn remove_file_forced(path: &Path) -> std::io::Result<()> {
    match delete_item(path, None) {
        Ok(()) => Ok(()),
        Err(DelError::Os(c) | DelError::VolumeGone(c)) => {
            Err(std::io::Error::from_raw_os_error(c as i32))
        }
        Err(_) => Err(std::io::Error::other("refused")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ods_core::model::FsId;
    use ods_core::pipeline::Expected;
    use std::fs;
    use std::path::PathBuf;

    fn mklink(args: &[&str], link: &Path, target: &Path) {
        let st = std::process::Command::new("cmd")
            .args(["/C", "mklink"])
            .args(args)
            .arg(link)
            .arg(target)
            .output()
            .unwrap();
        assert!(st.status.success(), "{st:?}");
    }

    fn items(paths: &[PathBuf]) -> Vec<BatchItem> {
        paths.iter().cloned().map(BatchItem::unchecked).collect()
    }

    /// The identity of `p` as it is now (what the pipeline would pass).
    fn identity_of(p: &Path) -> ItemIdentity {
        let h = open_for_delete(&verbatim_wide(p)).unwrap();
        let o = observe(&h).unwrap();
        ItemIdentity {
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
        }
    }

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
        mklink(&["/J"], &d.join("a").join("junction"), &keep);
        // A top-level junction as an item.
        let tj = t.path().join("topjunction");
        mklink(&["/J"], &tj, &keep);

        let missing = t.path().join("missing");
        let r = delete_batch(
            &items(&[f.clone(), ro.clone(), d.clone(), tj.clone(), missing]),
            &CancelToken::new(),
        );
        assert_eq!(r.stop, None);
        for (i, o) in r.outcomes[..4].iter().enumerate() {
            assert_eq!(*o, Outcome::succeeded(None), "item {i}");
        }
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
        let r = delete_batch(&items(std::slice::from_ref(&f)), &c);
        assert_eq!(r.stop, Some(StopReason::Cancelled));
        assert!(f.exists());
    }

    /// H1: `foo.` is deleted as itself, never as its sibling `foo` (verbatim paths), both for
    /// a file and for a folder.
    #[test]
    fn trailing_dot_and_space_names_are_not_their_siblings() {
        let t = tempfile::tempdir().unwrap();
        let base = t.path().to_path_buf();
        let v = |rel: &str| PathBuf::from(format!(r"\\?\{}\{rel}", base.display()));
        fs::create_dir(base.join("foo")).unwrap();
        fs::write(base.join("foo").join("keep.txt"), b"keep").unwrap();
        fs::write(v("foo."), b"dot").unwrap();
        fs::write(base.join("bar"), b"keep").unwrap();
        fs::create_dir(v("bar ")).unwrap();
        fs::write(v(r"bar \in.txt"), b"x").unwrap();

        // Plain (journal-style) paths, as the pipeline would pass them.
        let dot = base.join("foo.");
        let space = base.join("bar ");
        let r = delete_batch(
            &[
                BatchItem {
                    path: dot.clone(),
                    identity: Some(identity_of(&dot)),
                },
                BatchItem {
                    path: space.clone(),
                    identity: Some(identity_of(&space)),
                },
            ],
            &CancelToken::new(),
        );
        assert_eq!(r.outcomes, vec![Outcome::succeeded(None); 2], "{r:?}");
        assert!(fs::symlink_metadata(v("foo.")).is_err());
        assert!(fs::symlink_metadata(v("bar ")).is_err());
        assert_eq!(
            fs::read(base.join("foo").join("keep.txt")).unwrap(),
            b"keep"
        );
        assert_eq!(fs::read(base.join("bar")).unwrap(), b"keep");
    }

    /// M1: an item replaced after re-validation (atomic save: new file under the same name)
    /// is skipped by the identity check on the handle, and nothing is deleted.
    #[test]
    fn replaced_item_is_skipped_on_the_handle() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("doc.txt");
        fs::write(&p, b"version 1").unwrap();
        let id = identity_of(&p);
        // Atomic save: write a temp file and rename it over the original.
        let tmp = t.path().join("doc.tmp");
        fs::write(&tmp, b"version 22").unwrap();
        fs::rename(&tmp, &p).unwrap();
        let r = delete_batch(
            &[BatchItem {
                path: p.clone(),
                identity: Some(id.clone()),
            }],
            &CancelToken::new(),
        );
        assert!(
            matches!(&r.outcomes[0], Outcome::Skipped { reason } if reason == "identityChanged" || reason == "sizeChanged"),
            "{:?}",
            r.outcomes[0]
        );
        assert_eq!(fs::read(&p).unwrap(), b"version 22");

        // Same size and id but another file id: identity, not size, decides.
        let mut other = id;
        other.expected.fs_id = Some(FsId(12345));
        other.expected.size = 10;
        other.expected.modified = identity_of(&p).expected.modified;
        let r = delete_batch(
            &[BatchItem {
                path: p.clone(),
                identity: Some(other),
            }],
            &CancelToken::new(),
        );
        assert_eq!(
            r.outcomes[0],
            Outcome::Skipped {
                reason: "identityChanged".into()
            }
        );
        assert!(p.exists());
    }

    /// M1: a folder swapped for a junction after re-validation is never followed: the
    /// junction is not the scanned folder (reparse/type check on the handle), and the
    /// junction's target is untouched.
    #[test]
    fn folder_swapped_for_a_junction_is_not_followed() {
        let t = tempfile::tempdir().unwrap();
        let keep = t.path().join("keep");
        fs::create_dir(&keep).unwrap();
        fs::write(keep.join("precious.txt"), b"x").unwrap();
        let d = t.path().join("cache");
        fs::create_dir(&d).unwrap();
        fs::write(d.join("junk.tmp"), b"j").unwrap();
        let id = identity_of(&d);
        // Swap: the folder moves away, a junction to `keep` takes its name.
        fs::rename(&d, t.path().join("moved")).unwrap();
        mklink(&["/J"], &d, &keep);
        let r = delete_batch(
            &[BatchItem {
                path: d.clone(),
                identity: Some(id),
            }],
            &CancelToken::new(),
        );
        assert!(
            matches!(&r.outcomes[0], Outcome::Skipped { .. }),
            "{:?}",
            r.outcomes[0]
        );
        assert!(keep.join("precious.txt").exists());
        assert!(fs::symlink_metadata(&d).is_ok(), "nothing deleted");
    }

    #[test]
    fn child_paths() {
        let p: Vec<u16> = r"\\?\C:\a".encode_utf16().chain([0]).collect();
        let n: Vec<u16> = "b.".encode_utf16().collect();
        assert_eq!(
            String::from_utf16_lossy(&child_path(&p, &n)),
            "\\\\?\\C:\\a\\b.\0"
        );
    }
}
