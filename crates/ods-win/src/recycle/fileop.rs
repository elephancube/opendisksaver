//! Recycling with `IFileOperation` and an `IFileOperationProgressSink` (§10.2). Must run on an
//! STA thread ([`super::sta`]).
//!
//! # Flags
//!
//! | flag | why |
//! | ---- | --- |
//! | `FOFX_RECYCLEONDELETE` | recycle instead of deleting |
//! | `FOF_NOCONFIRMATION` | no "are you sure" prompt (the preview is our confirmation); never used without `FOFX_RECYCLEONDELETE` |
//! | `FOF_WANTNUKEWARNING` | if the engine finds an item it cannot recycle, it asks before deleting permanently instead of silently doing so (overrides `FOF_NOCONFIRMATION` for that case) |
//! | `FOF_NOERRORUI` | per-item errors come back through the sink, not as dialogs |
//! | `FOF_SILENT` | no progress dialog; the app shows its own progress |
//! | `FOF_NO_CONNECTED_ELEMENTS` | do not also recycle "connected" files (e.g. the `name_files` folder next to `name.htm`) the user did not select |
//!
//! Deliberately **not** set: `FOFX_EARLYFAILURE` — an item that fails (in use, access denied)
//! must not stop the others; it is reported as failed and the batch goes on (§10.3 "in-use
//! files are skipped and reported"). Safety stops (refusal, cancel, volume gone) are enforced
//! by the sink instead, which refuses every later item. `FOFX_SHOWELEVATIONPROMPT` is not set
//! either: items that would need elevation fail instead of prompting (§4.1: no elevation for
//! actions).
//!
//! # Last line of defence
//!
//! `PreDeleteItem` refuses any item whose flags lack `TSF_DELETE_RECYCLE_IF_POSSIBLE` (the
//! engine would delete it permanently) by returning `COPYENGINE_E_USER_CANCELLED`; from then on
//! every further item is refused too, and the batch reports them as not run.
//!
//! Observed on Windows 11 (see the tests): the engine first calls `PreDeleteItem` for the
//! top-level item **with** the recycle flag even when it will not be able to recycle it. It
//! then reports `PostDeleteItem` with a success code but no Recycle Bin item
//! (`COPYENGINE_S_NOT_HANDLED`), shows its "delete permanently?" dialog (because of
//! `FOF_WANTNUKEWARNING`), and, if the user answers yes, deletes the **contents** one by one,
//! each announced by `PreDeleteItem` **without** the recycle flag. So the sink also stops the
//! batch on a "done without Recycle Bin item" notification, and refusals of items below a
//! queued folder count for that folder. On a `subst` drive (no Recycle Bin) without the nuke
//! warning, the engine goes straight to `PreDeleteItem` without the recycle flag, which is
//! refused before anything is deleted.
//!
//! The dialog is modal and blocks the batch until answered; "no" skips the item. To keep it
//! from appearing in normal use, everything the engine would refuse is excluded beforehand:
//! by assessment (`ods_core::recycle::assess`: drive type, `NukeOnDelete`, capacity, overflow,
//! folder path length in the bin) and by a drive guard here (UNC paths, and drive letters that
//! are not fixed or are `subst` aliases, which assessment cannot see because it works on
//! canonical volumes).

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use ods_core::journal::Outcome;
use ods_core::recycle::{BatchReport, StopReason};
use ods_core::scan::CancelToken;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree};
use windows::Win32::UI::Shell::{
    FOF_NO_CONNECTED_ELEMENTS, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FOF_WANTNUKEWARNING,
    FOFX_RECYCLEONDELETE, FileOperation, IFileOperation, IFileOperationProgressSink,
    IFileOperationProgressSink_Impl, IShellItem, SHCreateItemFromParsingName, SIGDN,
    SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_FILESYSPATH, TSF_DELETE_RECYCLE_IF_POSSIBLE,
};
use windows::core::{HRESULT, HSTRING, PCWSTR, Ref, implement};

use super::mapping::{
    DeleteEvent, HR_NO_RESULT, HR_USER_CANCELLED, Prepared, Refusal, SinkLog, is_volume_gone_hr,
    map_outcomes, path_key,
};
use super::path::shell_parsing_name;

/// Display name of a shell item (`SIGDN_FILESYSPATH`, else the desktop-absolute parsing name).
pub(crate) fn shell_item_name(item: &IShellItem) -> Option<String> {
    [SIGDN_FILESYSPATH, SIGDN_DESKTOPABSOLUTEPARSING]
        .into_iter()
        .find_map(|s| display_name(item, s))
}

fn display_name(item: &IShellItem, sigdn: SIGDN) -> Option<String> {
    // SAFETY: valid shell item; on success the returned string is CoTaskMemAlloc'ed.
    let p = unsafe { item.GetDisplayName(sigdn) }.ok()?;
    // SAFETY: NUL-terminated string returned above.
    let s = unsafe { p.to_string() }.ok();
    // SAFETY: freed exactly once, not used afterwards.
    unsafe { CoTaskMemFree(Some(p.0 as *const _)) };
    s
}

/// Creates the shell item of a file-system path.
pub(crate) fn shell_item(path: &Path) -> windows::core::Result<IShellItem> {
    let name = HSTRING::from(shell_parsing_name(path).as_os_str());
    // SAFETY: valid NUL-terminated path; no bind context.
    unsafe { SHCreateItemFromParsingName(PCWSTR(name.as_ptr()), None) }
}

#[implement(IFileOperationProgressSink)]
struct Sink {
    log: Mutex<SinkLog>,
    cancel: CancelToken,
}

impl Sink {
    fn lock(&self) -> std::sync::MutexGuard<'_, SinkLog> {
        self.log.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn refuse() -> windows::core::Result<()> {
    Err(HRESULT(HR_USER_CANCELLED).into())
}

#[allow(non_snake_case)]
impl IFileOperationProgressSink_Impl for Sink_Impl {
    fn StartOperations(&self) -> windows::core::Result<()> {
        Ok(())
    }

    fn FinishOperations(&self, _hrresult: HRESULT) -> windows::core::Result<()> {
        tracing::trace!(hr = format_args!("{:#x}", _hrresult.0), "FinishOperations");
        Ok(())
    }

    fn PreRenameItem(
        &self,
        _dwflags: u32,
        _psiitem: Ref<IShellItem>,
        _psznewname: &PCWSTR,
    ) -> windows::core::Result<()> {
        Ok(())
    }

    fn PostRenameItem(
        &self,
        _dwflags: u32,
        _psiitem: Ref<IShellItem>,
        _psznewname: &PCWSTR,
        _hrrename: HRESULT,
        _psinewlycreated: Ref<IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }

    fn PreMoveItem(
        &self,
        _dwflags: u32,
        _psiitem: Ref<IShellItem>,
        _psidestinationfolder: Ref<IShellItem>,
        _psznewname: &PCWSTR,
    ) -> windows::core::Result<()> {
        Ok(())
    }

    fn PostMoveItem(
        &self,
        _dwflags: u32,
        _psiitem: Ref<IShellItem>,
        _psidestinationfolder: Ref<IShellItem>,
        _psznewname: &PCWSTR,
        _hrmove: HRESULT,
        _psinewlycreated: Ref<IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }

    fn PreCopyItem(
        &self,
        _dwflags: u32,
        _psiitem: Ref<IShellItem>,
        _psidestinationfolder: Ref<IShellItem>,
        _psznewname: &PCWSTR,
    ) -> windows::core::Result<()> {
        Ok(())
    }

    fn PostCopyItem(
        &self,
        _dwflags: u32,
        _psiitem: Ref<IShellItem>,
        _psidestinationfolder: Ref<IShellItem>,
        _psznewname: &PCWSTR,
        _hrcopy: HRESULT,
        _psinewlycreated: Ref<IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }

    fn PreDeleteItem(&self, dwflags: u32, psiitem: Ref<IShellItem>) -> windows::core::Result<()> {
        let key = psiitem
            .as_ref()
            .and_then(shell_item_name)
            .map(|s| path_key(&s));
        tracing::trace!(flags = format_args!("{dwflags:#x}"), "PreDeleteItem");
        let mut log = self.lock();
        if log.stop.is_some() {
            log.refusals.push((key, Refusal::Stopped));
            return refuse();
        }
        if self.cancel.is_cancelled() {
            log.stop = Some(StopReason::Cancelled);
            log.refusals.push((key, Refusal::Stopped));
            return refuse();
        }
        if dwflags & (TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32) == 0 {
            tracing::warn!(
                dwflags,
                "PreDeleteItem without recycle flag: refused, batch aborted"
            );
            log.stop = Some(StopReason::Refused);
            log.refusals.push((key, Refusal::NotRecyclable));
            return refuse();
        }
        Ok(())
    }

    fn PostDeleteItem(
        &self,
        _dwflags: u32,
        psiitem: Ref<IShellItem>,
        hrdelete: HRESULT,
        psinewlycreated: Ref<IShellItem>,
    ) -> windows::core::Result<()> {
        let source = psiitem
            .as_ref()
            .and_then(shell_item_name)
            .map(|s| path_key(&s));
        let new_item = psinewlycreated.as_ref().and_then(shell_item_name);
        tracing::trace!(
            flags = format_args!("{_dwflags:#x}"),
            hr = format_args!("{:#x}", hrdelete.0),
            recycled = new_item.is_some(),
            "PostDeleteItem"
        );
        let mut log = self.lock();
        if is_volume_gone_hr(hrdelete.0) && log.stop.is_none() {
            log.stop = Some(StopReason::VolumeGone);
        }
        if hrdelete.0 >= 0 && new_item.is_none() {
            // "Done" without a Recycle Bin item: the engine did not recycle it (e.g.
            // COPYENGINE_S_NOT_HANDLED for a folder whose contents cannot be recycled; it then
            // falls back to deleting the contents one by one). Refuse everything from here on,
            // whatever flags the following PreDeleteItem calls carry.
            if log.stop.is_none() {
                tracing::warn!("item not recycled by the engine: batch aborted");
                log.stop = Some(StopReason::Refused);
            }
            log.refusals.push((source.clone(), Refusal::NotRecyclable));
        }
        log.events.push(DeleteEvent {
            source,
            hr: hrdelete.0,
            new_item,
        });
        Ok(())
    }

    fn PreNewItem(
        &self,
        _dwflags: u32,
        _psidestinationfolder: Ref<IShellItem>,
        _psznewname: &PCWSTR,
    ) -> windows::core::Result<()> {
        Ok(())
    }

    fn PostNewItem(
        &self,
        _dwflags: u32,
        _psidestinationfolder: Ref<IShellItem>,
        _psznewname: &PCWSTR,
        _psztemplatename: &PCWSTR,
        _dwfileattributes: u32,
        _hrnew: HRESULT,
        _psinewitem: Ref<IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }

    fn UpdateProgress(&self, _iworktotal: u32, _iworksofar: u32) -> windows::core::Result<()> {
        Ok(())
    }

    fn ResetTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }

    fn PauseTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }

    fn ResumeTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
}

fn failed(e: &windows::core::Error) -> Outcome {
    Outcome::Failed {
        code: e.code().0 as u32,
        message: None,
    }
}

/// Drive letter of a drive-letter path (`C:\…`, `\\?\C:\…`).
fn drive_letter(path: &Path) -> Option<char> {
    let s = path.as_os_str().to_string_lossy();
    let s = s.strip_prefix(r"\\?\").unwrap_or(&s);
    let b = s.as_bytes();
    (b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic())
        .then(|| char::from(b[0]).to_ascii_uppercase())
}

/// `true` for UNC paths (`\\server\share\…`, `\\?\UNC\…`): network, no Recycle Bin.
fn is_unc(path: &Path) -> bool {
    let s = path.as_os_str().to_string_lossy();
    let upper = s.to_ascii_uppercase();
    upper.starts_with(r"\\?\UNC\")
        || (s.starts_with(r"\\") && !s.starts_with(r"\\?\") && !s.starts_with(r"\\.\"))
}

/// Executor-side guard for paths the volume assessment cannot see: the **path's** drive letter
/// must be a fixed drive that is not a `subst` alias. (Assessment works on canonical volumes,
/// where a `subst` drive is its underlying volume; but the shell has no Recycle Bin on a
/// `subst` drive and would delete permanently — measured on Windows 11.) Paths of removable
/// and network drives are excluded the same way.
fn drive_has_recycle_bin(letter: char) -> bool {
    let root = HSTRING::from(format!("{letter}:\\"));
    // SAFETY: valid NUL-terminated string.
    let t = unsafe { windows::Win32::Storage::FileSystem::GetDriveTypeW(&root) };
    t == 3 /* DRIVE_FIXED */ && !crate::volume::is_subst(letter)
}

/// Recycles `items` (STA thread only).
pub(crate) fn recycle_batch(items: &[PathBuf], cancel: &CancelToken) -> BatchReport {
    recycle_batch_with(items, cancel, true, true)
}

/// [`recycle_batch`] with `FOF_WANTNUKEWARNING` and the drive guard optional: a test turns
/// both off to exercise the sink's refusal on a real engine without its modal dialog.
pub(crate) fn recycle_batch_with(
    items: &[PathBuf],
    cancel: &CancelToken,
    nuke_warning: bool,
    drive_guard: bool,
) -> BatchReport {
    if items.is_empty() {
        return BatchReport {
            outcomes: Vec::new(),
            stop: None,
        };
    }
    if cancel.is_cancelled() {
        return BatchReport::not_run(items.len(), StopReason::Cancelled);
    }
    // SAFETY: plain COM activation on an initialized STA.
    let op: IFileOperation = match unsafe { CoCreateInstance(&FileOperation, None, CLSCTX_ALL) } {
        Ok(op) => op,
        Err(e) => {
            return BatchReport::not_run(
                items.len(),
                StopReason::Failed {
                    code: e.code().0 as u32,
                },
            );
        }
    };
    let mut flags = FOFX_RECYCLEONDELETE
        | FOF_NOCONFIRMATION
        | FOF_NOERRORUI
        | FOF_SILENT
        | FOF_NO_CONNECTED_ELEMENTS;
    if nuke_warning {
        flags |= FOF_WANTNUKEWARNING;
    }
    // SAFETY: valid interface; flags are plain values.
    if let Err(e) = unsafe { op.SetOperationFlags(flags) } {
        return BatchReport::not_run(
            items.len(),
            StopReason::Failed {
                code: e.code().0 as u32,
            },
        );
    }

    let sink = windows::core::ComObject::new(Sink {
        log: Mutex::new(SinkLog::default()),
        cancel: cancel.clone(),
    });
    let sink_if: IFileOperationProgressSink = sink.to_interface();
    // SAFETY: valid interfaces; the cookie is released with Unadvise below.
    let cookie = match unsafe { op.Advise(&sink_if) } {
        Ok(c) => c,
        Err(e) => {
            return BatchReport::not_run(
                items.len(),
                StopReason::Failed {
                    code: e.code().0 as u32,
                },
            );
        }
    };

    let mut prepared = Vec::with_capacity(items.len());
    let mut queued = 0usize;
    let mut volume_gone = false;
    let mut drive_ok: std::collections::HashMap<char, bool> = std::collections::HashMap::new();
    for path in items {
        let no_bin = is_unc(path)
            || drive_letter(path).is_some_and(|letter| {
                !*drive_ok
                    .entry(letter)
                    .or_insert_with(|| drive_has_recycle_bin(letter))
            });
        if drive_guard && no_bin {
            // The engine would ask "delete permanently?" (or, without the nuke warning, go
            // straight to deleting): skip without involving it.
            prepared.push(Prepared::Done(Outcome::Skipped {
                reason: ods_core::recycle::SKIP_NOT_RECYCLABLE.into(),
            }));
            continue;
        }
        let p = match shell_item(path) {
            Ok(si) => match shell_item_name(&si) {
                Some(name) => {
                    // SAFETY: valid interfaces; no per-item sink (the advised sink sees all).
                    match unsafe { op.DeleteItem(&si, None) } {
                        Ok(()) => {
                            queued += 1;
                            Prepared::Queued(path_key(&name))
                        }
                        Err(e) => Prepared::Done(failed(&e)),
                    }
                }
                None => Prepared::Done(Outcome::Failed {
                    code: HR_NO_RESULT as u32,
                    message: Some("noShellPath".into()),
                }),
            },
            Err(e) => {
                if is_volume_gone_hr(e.code().0) {
                    volume_gone = true;
                }
                Prepared::Done(failed(&e))
            }
        };
        prepared.push(p);
        if volume_gone {
            break;
        }
    }

    let report = if volume_gone {
        // Nothing is executed: the volume of one item is gone (§10.3).
        let mut outcomes: Vec<Outcome> = prepared
            .into_iter()
            .map(|p| match p {
                Prepared::Done(o) => o,
                Prepared::Queued(_) => Outcome::NotRun {
                    reason: StopReason::VolumeGone.not_run_reason(),
                },
            })
            .collect();
        outcomes.resize(
            items.len(),
            Outcome::NotRun {
                reason: StopReason::VolumeGone.not_run_reason(),
            },
        );
        BatchReport {
            outcomes,
            stop: Some(StopReason::VolumeGone),
        }
    } else if queued == 0 {
        map_outcomes(&prepared, &SinkLog::default(), Ok(()), &|_| false)
    } else {
        // SAFETY: valid interface; runs the queued deletes synchronously on this STA thread.
        let perform = unsafe { op.PerformOperations() }.map_err(|e| e.code().0);
        if let Err(hr) = perform {
            tracing::info!(hr = format_args!("{hr:#010x}"), "PerformOperations failed");
        }
        let log = sink.lock().clone();
        let gone = |i: usize| {
            std::fs::symlink_metadata(&items[i])
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        };
        map_outcomes(&prepared, &log, perform, &gone)
    };
    // SAFETY: cookie from Advise above.
    let _ = unsafe { op.Unadvise(cookie) };
    report
}

#[cfg(test)]
mod tests {
    use super::super::sta::StaThread;
    use super::*;
    use ods_core::recycle::SKIP_NOT_RECYCLABLE;

    /// The last line of defence on a real engine: recycling where the engine can only delete
    /// permanently. Needs such a location (e.g. a `subst` drive, a FAT USB stick or a volume
    /// whose bin is set to "delete immediately"), so it is ignored by default:
    ///
    /// ```text
    /// subst Q: %TEMP%\scratch
    /// set ODS_NO_BIN_DIR=Q:\
    /// cargo test -p ods-win --lib sink_refuses_permanent_fallback -- --ignored --nocapture
    /// subst Q: /D
    /// ```
    ///
    /// Runs without `FOF_WANTNUKEWARNING` so that the engine does not show its modal dialog
    /// and goes straight to deleting, and without the executor's drive guard (which would
    /// skip a `subst` drive before the engine sees it); the sink must refuse before anything
    /// is deleted. Passed on a `subst` drive (Windows 11): first item skipped as not
    /// recyclable, the rest not run, nothing deleted. Only
    /// creates and deletes its own files in a new folder under `ODS_NO_BIN_DIR`.
    #[test]
    fn path_shapes() {
        assert_eq!(drive_letter(Path::new(r"c:\x")), Some('C'));
        assert_eq!(drive_letter(Path::new(r"\\?\d:\x")), Some('D'));
        assert_eq!(drive_letter(Path::new(r"\\?\Volume{x}\a")), None);
        assert!(is_unc(Path::new(r"\\srv\share\a")));
        assert!(is_unc(Path::new(r"\\?\unc\srv\share\a")));
        assert!(!is_unc(Path::new(r"\\?\C:\a")));
        assert!(!is_unc(Path::new(r"C:\a")));
    }

    #[test]
    #[ignore = "needs a location without a Recycle Bin (ODS_NO_BIN_DIR)"]
    fn sink_refuses_permanent_fallback() {
        let Some(dir) = std::env::var_os("ODS_NO_BIN_DIR") else {
            eprintln!("SKIP: ODS_NO_BIN_DIR not set");
            return;
        };
        let base = PathBuf::from(dir).join(format!("ods-sink-test-{}", std::process::id()));
        std::fs::create_dir_all(base.join("tree")).unwrap();
        let a = base.join("a.txt");
        let t = base.join("tree").join("t.txt");
        let b = base.join("b.txt");
        for p in [&a, &t, &b] {
            std::fs::write(p, "keep me").unwrap();
        }
        let sta = StaThread::spawn("sink-test").unwrap();
        let items = vec![a.clone(), base.join("tree"), b.clone()];
        let report = sta
            .run(move || recycle_batch_with(&items, &CancelToken::new(), false, false))
            .unwrap();
        eprintln!("report: {report:?}");
        let survived = [&a, &t, &b].map(|p| p.exists());
        if report.outcomes.iter().any(|o| {
            matches!(
                o,
                Outcome::Succeeded {
                    recycle_id: Some(_)
                }
            )
        }) {
            eprintln!("location has a Recycle Bin: test not applicable (items left in the bin)");
        } else {
            let _ = std::fs::remove_dir_all(&base);
        }
        assert_eq!(survived, [true; 3], "nothing may be deleted");
        assert_eq!(report.stop, Some(StopReason::Refused));
        assert_eq!(
            report.outcomes[0],
            Outcome::Skipped {
                reason: SKIP_NOT_RECYCLABLE.into()
            }
        );
        assert!(matches!(report.outcomes[2], Outcome::NotRun { .. }));
    }
}
