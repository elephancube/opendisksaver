//! Maps the progress-sink notifications of one `IFileOperation` run back to the input items
//! (pure logic, unit-tested without COM).
//!
//! Items are matched by a **key**: the shell's file-system path of the `IShellItem`, taken the
//! same way for the item we queued and for the `psiItem` the sink receives, then normalized by
//! [`path_key`] (verbatim prefix removed, case folded, trailing separators dropped). Because
//! both sides come from the shell, 8.3 aliases or differing case in the caller's path do not
//! matter. Each notification is consumed by at most one item, in input order, so duplicate
//! inputs stay distinct. Notifications for anything else (children of a folder, connected
//! files) are ignored.
//!
//! The executor queues only items whose shell path has the **same key** as the requested path
//! (`fileop`), so a key always names the item the pipeline re-validated.
//!
//! # Rounds
//!
//! The sink re-checks each top-level item's identity in `PreDeleteItem` (right before the
//! engine moves it). Refusing one item makes the engine cancel the rest of the operation, so
//! after such a refusal ([`SinkLog::restart`]) every later item is refused as
//! [`Refusal::Deferred`] and reported as "retry"; the executor runs the remaining items in a
//! new operation. Each round settles at least the refused item, so rounds end.

use ods_core::journal::{NotRunReason, Outcome};
use ods_core::pipeline::SkipCode;
use ods_core::recycle::{BatchReport, SKIP_NOT_RECYCLABLE, StopReason};

/// `COPYENGINE_E_USER_CANCELLED`: what the sink returns to refuse an item.
pub(crate) const HR_USER_CANCELLED: i32 = 0x8027_0000_u32 as i32;
/// `E_ABORT`.
pub(crate) const HR_ABORT: i32 = 0x8000_4004_u32 as i32;
/// `E_UNEXPECTED`: an item queued but never reported (should not happen).
pub(crate) const HR_NO_RESULT: i32 = 0x8000_FFFF_u32 as i32;

/// Normalized comparison key of a path string.
pub(crate) fn path_key(p: &str) -> String {
    let p = if let Some(rest) = p.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = p.strip_prefix(r"\\?\") {
        rest.to_owned()
    } else {
        p.to_owned()
    };
    let p = p.replace('/', "\\");
    let trimmed = p.trim_end_matches('\\');
    // Keep the separator of a drive root (`C:\`) so roots stay distinguishable.
    let p = if trimmed.len() == 2 && trimmed.ends_with(':') {
        format!("{trimmed}\\")
    } else {
        trimmed.to_owned()
    };
    ods_core::canon::fold(&p)
}

/// `PostDeleteItem` notification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DeleteEvent {
    /// Key of the source item (`None` if its path could not be read).
    pub source: Option<String>,
    /// `hrDelete`.
    pub hr: i32,
    /// Identity of `psiNewlyCreated` (the item in the Recycle Bin), if any.
    pub new_item: Option<String>,
    /// Reported after an identity refusal ([`SinkLog::restart`]): a cancel code here is the
    /// engine winding down, not the user declining the nuke warning.
    pub after_restart: bool,
}

/// Why the sink refused an item in `PreDeleteItem`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// The engine would not have recycled it (`TSF_DELETE_RECYCLE_IF_POSSIBLE` missing).
    NotRecyclable,
    /// The batch had already stopped (cancel, earlier refusal, volume gone).
    Stopped,
    /// The item is no longer what was re-validated (checked right before the engine moves
    /// it): skipped with this code, and the rest of the batch goes to a new round.
    Changed(SkipCode),
    /// Refused only because an earlier item was refused as [`Refusal::Changed`] in this
    /// round: retried in the next round.
    Deferred,
}

/// Everything the sink observed.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct SinkLog {
    /// `PostDeleteItem` calls in order.
    pub events: Vec<DeleteEvent>,
    /// `PreDeleteItem` refusals in order.
    pub refusals: Vec<(Option<String>, Refusal)>,
    /// First stop reason.
    pub stop: Option<StopReason>,
    /// An item was refused as [`Refusal::Changed`]: the rest of this round is retried.
    pub restart: bool,
}

/// One input item after preparation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Prepared {
    /// Queued with this key.
    Queued(String),
    /// Not queued; final outcome already known (e.g. the shell item could not be created).
    Done(Outcome),
}

fn is_cancel_hr(hr: i32) -> bool {
    hr == HR_USER_CANCELLED || hr == HR_ABORT || hr == 0x8007_04C7_u32 as i32 // ERROR_CANCELLED
}

/// Builds the batch report of one round, plus per item whether it must be **retried** in a
/// new round (then its outcome in the report is a placeholder). `perform` is the `HRESULT` of
/// `PerformOperations` (`Err` when it failed). `gone(i)` tells whether input item `i` no longer
/// exists; it is asked only for items the engine did not recycle, so that one deleted anyway is
/// reported truthfully (as deleted without a Recycle Bin item) instead of as skipped.
///
/// Per queued item:
/// 1. its own `PostDeleteItem` succeeded **with** a Recycle Bin item → succeeded (with the id);
/// 2. refused as changed → skipped with the re-validation code;
/// 3. not recycled: a `NotRecyclable` refusal of the item or of anything below it (a folder the
///    engine could not recycle is deleted content by content, and the sink refuses those), its
///    own notification "done" without a Recycle Bin item (`COPYENGINE_S_NOT_HANDLED`), or a
///    cancel code we did not cause (the user answered "No" to the nuke warning) → skipped as
///    not recyclable (or deleted-not-recycled if it is gone);
/// 4. deferred after a "changed" refusal (or cancelled by the engine because of it, or never
///    reached) → retry, unless the batch stopped;
/// 5. refused because the batch had stopped → not run;
/// 6. its own notification failed → failed with that `HRESULT`;
/// 7. no notification: not run if the batch stopped, else failed.
pub(crate) fn map_outcomes(
    items: &[Prepared],
    log: &SinkLog,
    perform: Result<(), i32>,
    gone: &dyn Fn(usize) -> bool,
) -> (BatchReport, Vec<bool>) {
    let not_run = |stop: Option<StopReason>| Outcome::NotRun {
        reason: stop.map_or(NotRunReason::Aborted, StopReason::not_run_reason),
    };
    let can_retry = log.restart && log.stop.is_none();
    let mut used_events = vec![false; log.events.len()];
    let mut unresolved = false;
    let mut outcomes = Vec::with_capacity(items.len());
    let mut retry = vec![false; items.len()];

    for (idx, it) in items.iter().enumerate() {
        let key = match it {
            Prepared::Done(o) => {
                outcomes.push(o.clone());
                continue;
            }
            Prepared::Queued(k) => k,
        };
        let ev = find_event(log, &used_events, key).map(|j| {
            used_events[j] = true;
            &log.events[j]
        });
        if let Some(DeleteEvent {
            hr,
            new_item: Some(id),
            ..
        }) = ev
            && *hr >= 0
        {
            outcomes.push(Outcome::succeeded(Some(id.clone())));
            continue;
        }
        let refusal = refusal_for(log, key);
        if let Some(Refusal::Changed(code)) = refusal {
            outcomes.push(Outcome::Skipped {
                reason: code.code().into(),
            });
            continue;
        }
        let not_recyclable = refusal == Some(Refusal::NotRecyclable)
            || ev.is_some_and(|e| e.hr >= 0)
            || (refusal.is_none() && ev.is_some_and(|e| is_cancel_hr(e.hr) && !e.after_restart));
        if not_recyclable {
            outcomes.push(if gone(idx) {
                tracing::error!("an item the engine did not recycle is gone");
                Outcome::deleted_not_recycled()
            } else {
                Outcome::Skipped {
                    reason: SKIP_NOT_RECYCLABLE.into(),
                }
            });
            continue;
        }
        let wound_down = refusal == Some(Refusal::Deferred)
            || ev.is_none_or(|e| e.after_restart && is_cancel_hr(e.hr));
        if can_retry && wound_down {
            retry[idx] = true;
            outcomes.push(not_run(None));
            continue;
        }
        if matches!(refusal, Some(Refusal::Stopped | Refusal::Deferred)) {
            outcomes.push(not_run(log.stop));
            continue;
        }
        if let Some(ev) = ev {
            outcomes.push(Outcome::Failed {
                code: ev.hr as u32,
                message: None,
            });
            continue;
        }
        if log.stop.is_some() {
            outcomes.push(not_run(log.stop));
        } else {
            unresolved = true;
            let code = perform.err().unwrap_or(HR_NO_RESULT);
            if is_cancel_hr(code) {
                outcomes.push(not_run(None));
            } else {
                outcomes.push(Outcome::Failed {
                    code: code as u32,
                    message: Some("noCompletionNotice".into()),
                });
            }
        }
    }

    let stop = log.stop.or_else(|| {
        if unresolved {
            perform.err().map(|c| StopReason::Failed { code: c as u32 })
        } else {
            None
        }
    });
    (BatchReport { outcomes, stop }, retry)
}

/// The refusal concerning `key` (or, for `NotRecyclable`, anything below it). Precedence:
/// `NotRecyclable`, `Changed` (the item itself only), `Deferred`, `Stopped`.
fn refusal_for(log: &SinkLog, key: &str) -> Option<Refusal> {
    let below = if key.ends_with('\\') {
        key.to_owned()
    } else {
        format!("{key}\\")
    };
    let rank = |r: &Refusal| match r {
        Refusal::NotRecyclable => 3,
        Refusal::Changed(_) => 2,
        Refusal::Deferred => 1,
        Refusal::Stopped => 0,
    };
    let mut found: Option<Refusal> = None;
    for (k, why) in &log.refusals {
        let Some(k) = k.as_deref() else { continue };
        let own = k == key;
        let applies = own
            || (k.starts_with(&below) && matches!(why, Refusal::NotRecyclable | Refusal::Stopped));
        if applies && found.is_none_or(|f| rank(why) > rank(&f)) {
            found = Some(*why);
        }
    }
    found
}

fn find_event(log: &SinkLog, used: &[bool], key: &str) -> Option<usize> {
    log.events
        .iter()
        .enumerate()
        .find(|(i, e)| !used[*i] && e.source.as_deref() == Some(key))
        .map(|(i, _)| i)
}

/// `true` if `hr` means the volume is gone (removed, dismounted, not ready).
pub(crate) fn is_volume_gone_hr(hr: i32) -> bool {
    let hr = hr as u32;
    if hr & 0xFFFF_0000 != 0x8007_0000 {
        return false;
    }
    matches!(
        hr & 0xFFFF,
        21    // ERROR_NOT_READY
        | 55  // ERROR_DEV_NOT_EXIST
        | 1005 // ERROR_UNRECOGNIZED_VOLUME
        | 1112 // ERROR_NO_MEDIA_IN_DRIVE
        | 1167 // ERROR_DEVICE_NOT_CONNECTED
        | 1006 // ERROR_FILE_INVALID (volume externally altered)
        | 483 // ERROR_DEVICE_HARDWARE_ERROR
        | 1617 // ERROR_DEVICE_REMOVED
    )
}

/// `true` if Win32 error `code` means the volume is gone.
pub(crate) fn is_volume_gone_win32(code: u32) -> bool {
    is_volume_gone_hr((0x8007_0000 | (code & 0xFFFF)) as i32)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(src: &str, hr: i32, new: Option<&str>) -> DeleteEvent {
        DeleteEvent {
            source: Some(path_key(src)),
            hr,
            new_item: new.map(str::to_owned),
            after_restart: false,
        }
    }

    fn q(p: &str) -> Prepared {
        Prepared::Queued(path_key(p))
    }

    #[test]
    fn keys() {
        assert_eq!(path_key(r"\\?\C:\Foo\Bar\"), r"c:\foo\bar");
        assert_eq!(path_key(r"C:/Foo/BAR"), r"c:\foo\bar");
        assert_eq!(path_key(r"\\?\UNC\srv\Share\x"), r"\\srv\share\x");
        assert_eq!(path_key(r"C:\"), r"c:\");
        assert_eq!(path_key(r"\\?\C:\"), r"c:\");
        assert_eq!(path_key("C:\\Ä"), "c:\\ä");
    }

    #[test]
    fn success_failure_and_ignored_children() {
        let items = [q(r"C:\a"), q(r"C:\B"), q(r"C:\d")];
        let log = SinkLog {
            events: vec![
                ev(r"C:\a\child", 0, None), // child: ignored
                ev(r"c:\A", 0, Some(r"C:\$Recycle.Bin\S\$R1")),
                ev(r"C:\b", 0x8007_0020_u32 as i32, None),
                ev(r"\\?\C:\D", 0, Some("R3")),
            ],
            ..Default::default()
        };
        let (r, _) = map_outcomes(&items, &log, Ok(()), &|_| false);
        assert_eq!(r.stop, None);
        assert_eq!(
            r.outcomes,
            vec![
                Outcome::succeeded(Some(r"C:\$Recycle.Bin\S\$R1".into())),
                Outcome::Failed {
                    code: 0x8007_0020,
                    message: None
                },
                Outcome::succeeded(Some("R3".into())),
            ]
        );
    }

    #[test]
    fn refusal_aborts_the_rest() {
        let items = [
            Prepared::Done(Outcome::Failed {
                code: 2,
                message: None,
            }),
            q(r"C:\a"),
            q(r"C:\big"),
            q(r"C:\c"),
            q(r"C:\d"),
        ];
        let log = SinkLog {
            events: vec![
                ev(r"C:\a", 0, Some("R1")),
                ev(r"C:\big", HR_USER_CANCELLED, None),
                ev(r"C:\c", HR_USER_CANCELLED, None),
            ],
            refusals: vec![
                (Some(path_key(r"C:\big")), Refusal::NotRecyclable),
                (Some(path_key(r"C:\c")), Refusal::Stopped),
            ],
            stop: Some(StopReason::Refused),
            ..Default::default()
        };
        let (r, _) = map_outcomes(&items, &log, Err(HR_USER_CANCELLED), &|_| false);
        assert_eq!(r.stop, Some(StopReason::Refused));
        let aborted = Outcome::NotRun {
            reason: NotRunReason::Aborted,
        };
        assert_eq!(
            r.outcomes,
            vec![
                Outcome::Failed {
                    code: 2,
                    message: None
                },
                Outcome::succeeded(Some("R1".into())),
                Outcome::Skipped {
                    reason: SKIP_NOT_RECYCLABLE.into()
                },
                aborted.clone(),
                aborted, // never reached the sink at all
            ]
        );
    }

    #[test]
    fn cancel_maps_to_not_run_cancelled() {
        let items = [q(r"C:\a"), q(r"C:\b")];
        let log = SinkLog {
            events: vec![ev(r"C:\a", 0, Some("R1"))],
            refusals: vec![(Some(path_key(r"C:\b")), Refusal::Stopped)],
            stop: Some(StopReason::Cancelled),
            ..Default::default()
        };
        let (r, _) = map_outcomes(&items, &log, Err(HR_USER_CANCELLED), &|_| false);
        assert_eq!(
            r.outcomes[1],
            Outcome::NotRun {
                reason: NotRunReason::Cancelled
            }
        );
        assert_eq!(r.stop, Some(StopReason::Cancelled));
    }

    #[test]
    fn duplicates_consume_distinct_events() {
        let items = [q(r"C:\a"), q(r"C:\A")];
        let log = SinkLog {
            events: vec![
                ev(r"C:\a", 0, Some("R1")),
                ev(r"C:\a", 0x8007_0002_u32 as i32, None),
            ],
            ..Default::default()
        };
        let (r, _) = map_outcomes(&items, &log, Ok(()), &|_| false);
        assert!(matches!(r.outcomes[0], Outcome::Succeeded { .. }));
        assert!(matches!(
            r.outcomes[1],
            Outcome::Failed {
                code: 0x8007_0002,
                ..
            }
        ));
    }

    #[test]
    fn missing_notification_is_a_failure() {
        let (r, _) = map_outcomes(&[q(r"C:\a")], &SinkLog::default(), Ok(()), &|_| false);
        assert!(matches!(
            r.outcomes[0],
            Outcome::Failed {
                code: 0x8000_FFFF,
                ..
            }
        ));
        assert_eq!(r.stop, None);
        let (r, _) = map_outcomes(
            &[q(r"C:\a")],
            &SinkLog::default(),
            Err(0x8007_0005_u32 as i32),
            &|_| false,
        );
        assert_eq!(r.stop, Some(StopReason::Failed { code: 0x8007_0005 }));
    }

    /// What the engine reports for a folder it cannot recycle (contents with too-long names):
    /// "not handled" for the folder, then per-content deletes that the sink refuses.
    #[test]
    fn folder_not_recyclable() {
        let items = [q(r"C:\t\top"), q(r"C:\t\other")];
        let log = SinkLog {
            events: vec![
                ev(r"C:\t\top", 0x0027_0003, None),
                ev(r"C:\t\top\x\y", HR_USER_CANCELLED, None),
            ],
            refusals: vec![
                (Some(path_key(r"C:\t\top")), Refusal::NotRecyclable),
                (Some(path_key(r"C:\t\top\x\y")), Refusal::NotRecyclable),
                (Some(path_key(r"C:\t\other")), Refusal::Stopped),
            ],
            stop: Some(StopReason::Refused),
            ..Default::default()
        };
        let (r, _) = map_outcomes(&items, &log, Ok(()), &|_| false);
        assert_eq!(
            r.outcomes,
            vec![
                Outcome::Skipped {
                    reason: SKIP_NOT_RECYCLABLE.into()
                },
                Outcome::NotRun {
                    reason: NotRunReason::Aborted
                }
            ]
        );
        assert_eq!(r.stop, Some(StopReason::Refused));
        // Had it been deleted anyway, the report must say so.
        let (r, _) = map_outcomes(&items, &log, Ok(()), &|i| i == 0);
        assert_eq!(r.outcomes[0], Outcome::deleted_not_recycled());
        // A sibling whose name merely starts the same is not "below".
        let log2 = SinkLog {
            refusals: vec![(Some(path_key(r"C:\t\top2\z")), Refusal::NotRecyclable)],
            events: vec![ev(r"C:\t\top", 0, Some("R"))],
            ..Default::default()
        };
        let (r, _) = map_outcomes(&items[..1], &log2, Ok(()), &|_| false);
        assert!(matches!(
            r.outcomes[0],
            Outcome::Succeeded {
                recycle_id: Some(_),
                ..
            }
        ));
    }

    #[test]
    fn user_declined_nuke_warning() {
        let log = SinkLog {
            events: vec![ev(r"C:\a", HR_USER_CANCELLED, None)],
            ..Default::default()
        };
        let (r, _) = map_outcomes(&[q(r"C:\a")], &log, Ok(()), &|_| false);
        assert_eq!(
            r.outcomes[0],
            Outcome::Skipped {
                reason: SKIP_NOT_RECYCLABLE.into()
            }
        );
    }

    /// M1: an item that changed after re-validation is refused right before the move and
    /// skipped with its code; the items the engine then cancelled (or never reached) are
    /// retried, while finished ones keep their result.
    #[test]
    fn changed_item_is_skipped_and_the_rest_retried() {
        let items = [q(r"C:\a"), q(r"C:\b"), q(r"C:\c"), q(r"C:\d")];
        let mut cancelled_c = ev(r"C:\c", HR_USER_CANCELLED, None);
        cancelled_c.after_restart = true;
        let log = SinkLog {
            events: vec![
                ev(r"C:\a", 0, Some("R1")),
                ev(r"C:\b", HR_USER_CANCELLED, None),
                cancelled_c,
            ],
            refusals: vec![
                (
                    Some(path_key(r"C:\b")),
                    Refusal::Changed(SkipCode::IdentityChanged),
                ),
                (Some(path_key(r"C:\c")), Refusal::Deferred),
            ],
            stop: None,
            restart: true,
        };
        let (r, retry) = map_outcomes(&items, &log, Err(HR_USER_CANCELLED), &|_| false);
        assert_eq!(r.stop, None);
        assert_eq!(r.outcomes[0], Outcome::succeeded(Some("R1".into())));
        assert_eq!(
            r.outcomes[1],
            Outcome::Skipped {
                reason: SkipCode::IdentityChanged.code().into()
            }
        );
        assert_eq!(retry, vec![false, false, true, true]);

        // A stop in the same round wins: nothing is retried.
        let log = SinkLog {
            stop: Some(StopReason::Cancelled),
            ..log
        };
        let (r, retry) = map_outcomes(&items, &log, Err(HR_USER_CANCELLED), &|_| false);
        assert_eq!(retry, vec![false; 4]);
        assert!(matches!(r.outcomes[3], Outcome::NotRun { .. }));
        assert!(matches!(r.outcomes[1], Outcome::Skipped { .. }));
    }

    #[test]
    fn volume_gone_codes() {
        assert!(is_volume_gone_hr(0x8007_0015_u32 as i32));
        assert!(is_volume_gone_win32(55));
        assert!(is_volume_gone_win32(1617));
        assert!(!is_volume_gone_hr(0x8007_0005_u32 as i32));
        assert!(!is_volume_gone_hr(0x8027_0015_u32 as i32));
    }
}
