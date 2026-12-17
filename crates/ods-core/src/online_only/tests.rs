use std::path::{Path, PathBuf};
use std::time::Duration;

use super::mock::checks::*;
use super::mock::{MockCall, MockOnlineOnly};
use super::*;
use crate::attrs::{FileAttrs, ReparseTag};
use crate::pipeline::ObserveError;

const DEFAULT: UnpinPolicy = UnpinPolicy {
    allow_pinned: false,
};
const WITH_PINNED: UnpinPolicy = UnpinPolicy { allow_pinned: true };

fn p(s: &str) -> PathBuf {
    PathBuf::from(format!(r"C:\root\{s}"))
}

fn refused(r: Refusal) -> Result<UnpinReport, OnlineOnlyError> {
    Err(OnlineOnlyError::Refused(r))
}

fn run(
    m: &MockOnlineOnly,
    path: &Path,
    is_dir: bool,
    policy: UnpinPolicy,
) -> Result<UnpinReport, OnlineOnlyError> {
    unpin(m, path, is_dir, policy, &CancelToken::new())
}

// --- eligibility -----------------------------------------------------------------------------

#[test]
fn eligibility_table() {
    let cases: Vec<(PlaceholderCheck, UnpinPolicy, Option<Refusal>)> = vec![
        (local_in_sync(10, 1), DEFAULT, None),
        (plain(10, 1), DEFAULT, Some(Refusal::NotPlaceholder)),
        (not_in_sync(10, 1), DEFAULT, Some(Refusal::NotInSync)),
        (pinned(10, 1), DEFAULT, Some(Refusal::Pinned)),
        (pinned(10, 1), WITH_PINNED, None),
        (excluded(10, 1), DEFAULT, Some(Refusal::Excluded)),
        (excluded(10, 1), WITH_PINNED, Some(Refusal::Excluded)),
        (online_only(10, 1), DEFAULT, Some(Refusal::NothingToFree)),
        (
            placeholder(FileAttrs::NONE, 10, 1, PinState::Inherit, true, 10),
            WITH_PINNED,
            Some(Refusal::PinInherited),
        ),
        (
            placeholder(FileAttrs::NONE, 10, 1, PinState::Other(9), true, 10),
            DEFAULT,
            Some(Refusal::UnknownPinState),
        ),
        // Already unpinned but still on disk: setting it again is harmless.
        (
            placeholder(FileAttrs::UNPINNED, 10, 1, PinState::Unpinned, true, 10),
            DEFAULT,
            None,
        ),
        // Attributes say excluded even if the pin state claims otherwise.
        (
            placeholder(
                FileAttrs::PINNED | FileAttrs::UNPINNED,
                10,
                1,
                PinState::Unspecified,
                true,
                10,
            ),
            WITH_PINNED,
            Some(Refusal::Excluded),
        ),
        // Attributes say pinned.
        (
            placeholder(FileAttrs::PINNED, 10, 1, PinState::Unspecified, true, 10),
            DEFAULT,
            Some(Refusal::Pinned),
        ),
    ];
    for (i, (c, policy, want)) in cases.into_iter().enumerate() {
        assert_eq!(c.unpin_refusal(policy), want, "case {i}: {c:?}");
    }
}

#[test]
fn unknown_state_and_foreign_reparse_are_refused() {
    let mut c = local_in_sync(10, 1);
    c.placeholder = PlaceholderStatus::Unknown { code: 5 };
    assert_eq!(c.unpin_refusal(WITH_PINNED), Some(Refusal::StateUnknown));

    let mut c = local_in_sync(10, 1);
    c.observed.reparse_tag = ReparseTag::MOUNT_POINT;
    assert_eq!(c.unpin_refusal(WITH_PINNED), Some(Refusal::NotCloudReparse));
}

#[test]
fn parent_folder_state_is_respected() {
    let mut c = local_in_sync(10, 1);
    c.parent_attrs = Some(FileAttrs::DIRECTORY | FileAttrs::PINNED);
    assert_eq!(c.unpin_refusal(DEFAULT), Some(Refusal::ParentPinned));
    assert_eq!(c.unpin_refusal(WITH_PINNED), None);

    c.parent_attrs = Some(FileAttrs::DIRECTORY | FileAttrs::PINNED | FileAttrs::UNPINNED);
    assert_eq!(c.unpin_refusal(WITH_PINNED), Some(Refusal::Excluded));

    c.parent_attrs = Some(FileAttrs::DIRECTORY | FileAttrs::UNPINNED);
    assert_eq!(c.unpin_refusal(DEFAULT), None);

    c.parent_attrs = None;
    assert_eq!(c.unpin_refusal(WITH_PINNED), Some(Refusal::StateUnknown));
}

#[test]
fn folder_refusals() {
    assert_eq!(folder(1).folder_refusal(DEFAULT), None);
    let mut f = folder(1);
    f.observed.attrs |= FileAttrs::RECALL_ON_OPEN;
    assert_eq!(f.folder_refusal(WITH_PINNED), Some(Refusal::RecallOnOpen));
    let mut f = folder(1);
    f.placeholder = PlaceholderStatus::NotPlaceholder;
    assert_eq!(f.folder_refusal(WITH_PINNED), Some(Refusal::NotPlaceholder));
    let f = placeholder(
        FileAttrs::DIRECTORY | FileAttrs::PINNED,
        0,
        1,
        PinState::Pinned,
        true,
        0,
    );
    assert_eq!(f.folder_refusal(DEFAULT), Some(Refusal::Pinned));
    assert_eq!(f.folder_refusal(WITH_PINNED), None);
    let f = placeholder(FileAttrs::DIRECTORY, 0, 1, PinState::Excluded, true, 0);
    assert_eq!(f.folder_refusal(WITH_PINNED), Some(Refusal::Excluded));
}

#[test]
fn unsupported_names() {
    assert!(!path_has_unsupported_name(Path::new(r"C:\a\b.txt")));
    assert!(!path_has_unsupported_name(Path::new(r"\\?\C:\a\b.txt")));
    assert!(path_has_unsupported_name(Path::new(r"C:\a\b.")));
    assert!(path_has_unsupported_name(Path::new(r"C:\a\..\b")));
    assert!(path_has_unsupported_name(Path::new(r"C:\con\b")));
}

// --- single file -----------------------------------------------------------------------------

#[test]
fn eligible_file_is_unpinned_with_an_undo_record() {
    let m = MockOnlineOnly::new();
    m.add(p("a"), local_in_sync(100, 42));
    let r = run(&m, &p("a"), false, DEFAULT).unwrap();
    assert_eq!(r.unpinned.len(), 1);
    assert!(r.skipped.is_empty());
    let rec = r.unpinned[0].record;
    assert_eq!(rec.previous, PinState::Unspecified);
    assert_eq!(rec.fs_id, Some(crate::model::FsId(42)));
    assert_eq!(rec.volume_serial, Some(7));
    let c = m.check(&p("a")).unwrap();
    assert_eq!(c.info().unwrap().pin, PinState::Unpinned);
    assert!(c.observed.attrs.contains(FileAttrs::UNPINNED));
}

#[test]
fn ineligible_files_never_reach_unpin_file() {
    let m = MockOnlineOnly::new();
    m.add(p("plain"), plain(10, 1));
    m.add(p("dirty"), not_in_sync(10, 2));
    m.add(p("pinned"), pinned(10, 3));
    m.add(p("excluded"), excluded(10, 4));
    m.add(p("online"), online_only(10, 5));
    for (name, want) in [
        ("plain", Refusal::NotPlaceholder),
        ("dirty", Refusal::NotInSync),
        ("pinned", Refusal::Pinned),
        ("excluded", Refusal::Excluded),
        ("online", Refusal::NothingToFree),
    ] {
        assert_eq!(run(&m, &p(name), false, DEFAULT), refused(want), "{name}");
    }
    assert_eq!(
        run(&m, &p("missing"), false, DEFAULT),
        Err(OnlineOnlyError::Observe(ObserveError::NotFound))
    );
    assert!(m.unpin_calls().is_empty(), "{:?}", m.calls());
}

#[test]
fn type_change_and_bad_names_are_refused_before_checking() {
    let m = MockOnlineOnly::new();
    m.add(p("a"), local_in_sync(10, 1));
    m.add(p("d"), folder(2));
    assert_eq!(
        run(&m, &p("a"), true, DEFAULT),
        Err(OnlineOnlyError::TypeChanged)
    );
    assert_eq!(
        run(&m, &p("d"), false, DEFAULT),
        Err(OnlineOnlyError::TypeChanged)
    );
    assert_eq!(
        run(&m, &p("a."), false, DEFAULT),
        Err(OnlineOnlyError::NameNotSupported)
    );
    assert!(m.unpin_calls().is_empty());
}

#[test]
fn in_handle_recheck_refuses_a_state_change_after_the_check() {
    // `check` says eligible, but by the time the platform opens the handle the file is no
    // longer in sync: `unpin_file` itself must refuse.
    let m = MockOnlineOnly::new();
    m.add(p("a"), not_in_sync(10, 1));
    assert_eq!(
        m.unpin_file(&p("a"), DEFAULT, &UnpinExpect::NONE),
        Err(OnlineOnlyError::Refused(Refusal::NotInSync))
    );
    assert_eq!(
        m.check(&p("a")).unwrap().info().unwrap().pin,
        PinState::Unspecified
    );
}

#[test]
fn platform_failure_is_reported() {
    let m = MockOnlineOnly::new();
    m.add(p("a"), local_in_sync(10, 1));
    let err = OnlineOnlyError::Os {
        op: OsOp::SetPinState,
        code: 32,
    };
    m.edit(&p("a"), |n| n.unpin_error = Some(err));
    assert_eq!(run(&m, &p("a"), false, DEFAULT), Err(err));
}

#[test]
fn pinned_file_with_opt_in_records_pinned_for_undo() {
    let m = MockOnlineOnly::new();
    m.add(p("a"), pinned(10, 1));
    let r = run(&m, &p("a"), false, WITH_PINNED).unwrap();
    let rec = r.unpinned[0].record;
    assert_eq!(rec.previous, PinState::Pinned);
    m.repin(&p("a"), &rec).unwrap();
    let c = m.check(&p("a")).unwrap();
    assert_eq!(c.info().unwrap().pin, PinState::Pinned);
    assert!(c.observed.attrs.contains(FileAttrs::PINNED));
    assert!(!c.observed.attrs.contains(FileAttrs::UNPINNED));
}

// --- folders ---------------------------------------------------------------------------------

fn tree() -> MockOnlineOnly {
    let m = MockOnlineOnly::new();
    m.add(p("d"), folder(1));
    m.add(p(r"d\ok1"), local_in_sync(10, 2));
    m.add(p(r"d\pinned"), pinned(10, 3));
    m.add(p(r"d\excluded"), excluded(10, 4));
    m.add(p(r"d\dirty"), not_in_sync(10, 5));
    m.add(p(r"d\plain"), plain(10, 6));
    m.add(p(r"d\online"), online_only(10, 7));
    m.add(p(r"d\fails"), local_in_sync(10, 8));
    m.edit(&p(r"d\fails"), |n| {
        n.unpin_error = Some(OnlineOnlyError::Os {
            op: OsOp::SetPinState,
            code: 5,
        });
    });
    m.add(p(r"d\sub"), folder(9));
    m.add(p(r"d\sub\ok2"), local_in_sync(10, 10));
    m
}

#[test]
fn folder_walk_unpins_only_eligible_files_and_continues_after_failures() {
    let m = tree();
    let r = run(&m, &p("d"), true, DEFAULT).unwrap();
    let mut done: Vec<_> = r.unpinned.iter().map(|i| i.path.clone()).collect();
    done.sort();
    assert_eq!(done, vec![p(r"d\ok1"), p(r"d\sub\ok2")]);
    let reasons: std::collections::BTreeMap<_, _> = r
        .skipped
        .iter()
        .map(|s| (s.path.clone(), s.reason.code()))
        .collect();
    assert_eq!(reasons[&p(r"d\pinned")], "pinned");
    assert_eq!(reasons[&p(r"d\excluded")], "excluded");
    assert_eq!(reasons[&p(r"d\dirty")], "notInSync");
    assert_eq!(reasons[&p(r"d\plain")], "notPlaceholder");
    assert_eq!(reasons[&p(r"d\online")], "nothingToFree");
    assert_eq!(reasons[&p(r"d\fails")], "osError");
    assert_eq!(reasons.len(), 6);
    assert!(!r.cancelled);
    // `unpin_file` was only called for items whose check passed.
    let mut calls = m.unpin_calls();
    calls.sort();
    assert_eq!(calls, vec![p(r"d\fails"), p(r"d\ok1"), p(r"d\sub\ok2")]);
    // The folder's own pin state is untouched; pinned and excluded children keep theirs.
    assert_eq!(
        m.check(&p("d")).unwrap().info().unwrap().pin,
        PinState::Unspecified
    );
    assert_eq!(
        m.check(&p(r"d\pinned")).unwrap().info().unwrap().pin,
        PinState::Pinned
    );
    assert_eq!(
        m.check(&p(r"d\excluded")).unwrap().info().unwrap().pin,
        PinState::Excluded
    );
}

#[test]
fn folder_walk_does_not_follow_links_or_list_recall_on_open_folders() {
    let m = MockOnlineOnly::new();
    m.add(p("d"), folder(1));
    let mut junction = folder(2);
    junction.observed.reparse_tag = ReparseTag::MOUNT_POINT;
    m.add(p(r"d\junction"), junction);
    let mut lazy = folder(3);
    lazy.observed.attrs |= FileAttrs::RECALL_ON_OPEN;
    m.add(p(r"d\lazy"), lazy);
    m.add(p(r"d\bad."), local_in_sync(10, 4));
    let r = run(&m, &p("d"), true, DEFAULT).unwrap();
    assert!(r.unpinned.is_empty());
    let codes: Vec<_> = r.skipped.iter().map(|s| s.reason.code()).collect();
    assert_eq!(
        codes,
        vec!["notCloudReparse", "recallOnOpen", "nameNotSupported"]
    );
    let listed: Vec<_> = m
        .calls()
        .into_iter()
        .filter(|c| matches!(c, MockCall::ListDir(_)))
        .collect();
    assert_eq!(listed, vec![MockCall::ListDir(p("d"))]);
}

#[test]
fn subfolder_rechecked_before_listing() {
    let m = tree();
    // The subfolder became excluded after the listing of its parent.
    m.edit(&p(r"d\sub"), |n| {
        n.check = Ok(placeholder(
            FileAttrs::DIRECTORY,
            0,
            9,
            PinState::Excluded,
            true,
            0,
        ));
    });
    let r = run(&m, &p("d"), true, DEFAULT).unwrap();
    assert!(!r.unpinned.iter().any(|i| i.path.starts_with(p(r"d\sub"))));
    assert!(!m.calls().contains(&MockCall::ListDir(p(r"d\sub"))));
}

#[test]
fn folder_listing_failure_is_skipped_not_fatal() {
    let m = tree();
    m.edit(&p(r"d\sub"), |n| {
        n.list_error = Some(OnlineOnlyError::Os {
            op: OsOp::ListDir,
            code: 5,
        });
    });
    let r = run(&m, &p("d"), true, DEFAULT).unwrap();
    assert_eq!(r.unpinned.len(), 1);
    assert!(r.skipped.iter().any(|s| s.path == p(r"d\sub")));
}

#[test]
fn ineligible_folder_is_an_error() {
    let m = MockOnlineOnly::new();
    m.add(p("d"), excluded(0, 1));
    m.edit(&p("d"), |n| {
        if let Ok(c) = &mut n.check {
            c.observed.attrs |= FileAttrs::DIRECTORY;
        }
    });
    assert_eq!(
        run(&m, &p("d"), true, WITH_PINNED),
        refused(Refusal::Excluded)
    );
    let m = MockOnlineOnly::new();
    let mut plain_dir = plain(0, 1);
    plain_dir.observed.attrs = FileAttrs::DIRECTORY;
    m.add(p("d"), plain_dir);
    assert_eq!(
        run(&m, &p("d"), true, DEFAULT),
        refused(Refusal::NotPlaceholder)
    );
    assert!(m.calls().iter().all(|c| matches!(c, MockCall::Check(_))));
}

#[test]
fn cancellation_stops_the_walk() {
    let m = tree();
    let cancel = CancelToken::new();
    cancel.cancel();
    let r = unpin(&m, &p("d"), true, DEFAULT, &cancel).unwrap();
    assert!(r.cancelled);
    assert!(r.unpinned.is_empty());
    assert!(m.unpin_calls().is_empty());
}

// --- undo ------------------------------------------------------------------------------------

#[test]
fn repin_restores_exactly_the_previous_state() {
    let m = MockOnlineOnly::new();
    m.add(p("a"), local_in_sync(10, 1));
    let rec = run(&m, &p("a"), false, DEFAULT).unwrap().unpinned[0].record;
    assert!(m.provider_dehydrate(&p("a")));
    m.repin(&p("a"), &rec).unwrap();
    let c = m.check(&p("a")).unwrap();
    assert_eq!(c.info().unwrap().pin, PinState::Unspecified);
    assert!(
        !c.observed
            .attrs
            .intersects(FileAttrs::PINNED | FileAttrs::UNPINNED)
    );
}

#[test]
fn repin_refuses_another_file_or_a_changed_pin_state() {
    let m = MockOnlineOnly::new();
    m.add(p("a"), local_in_sync(10, 1));
    let rec = run(&m, &p("a"), false, DEFAULT).unwrap().unpinned[0].record;

    // The user pinned it again in Explorer: do not overwrite.
    m.set_pin(&p("a"), PinState::Pinned);
    assert_eq!(
        m.repin(&p("a"), &rec),
        Err(OnlineOnlyError::PinChanged(PinState::Pinned))
    );

    // Another file now has the name.
    m.add(p("a"), local_in_sync(10, 99));
    m.set_pin(&p("a"), PinState::Unpinned);
    assert_eq!(
        m.repin(&p("a"), &rec),
        Err(OnlineOnlyError::IdentityChanged)
    );

    let unknown = PinRecord { fs_id: None, ..rec };
    assert_eq!(
        m.repin(&p("a"), &unknown),
        Err(OnlineOnlyError::IdentityUnknown)
    );

    let other_volume = PinRecord {
        volume_serial: Some(8),
        fs_id: Some(crate::model::FsId(99)),
        ..rec
    };
    assert_eq!(
        m.repin(&p("a"), &other_volume),
        Err(OnlineOnlyError::IdentityChanged)
    );
}

// --- dehydration status ----------------------------------------------------------------------

fn record(id: u128) -> PinRecord {
    PinRecord {
        previous: PinState::Unspecified,
        fs_id: Some(crate::model::FsId(id)),
        volume_serial: Some(7),
        method: UnpinMethod::PinState,
        unexpected_file: false,
    }
}

#[test]
fn dehydration_classification() {
    let rec = record(1);
    let unpinned = |attrs: FileAttrs, in_sync: bool, on_disk: u64| {
        Ok(placeholder(
            attrs | FileAttrs::UNPINNED,
            10,
            1,
            PinState::Unpinned,
            in_sync,
            on_disk,
        ))
    };
    use DehydrationStatus::*;
    assert_eq!(
        classify_dehydration(&unpinned(FileAttrs::RECALL_ON_DATA_ACCESS, true, 0), &rec),
        Freed
    );
    assert_eq!(
        classify_dehydration(&unpinned(FileAttrs::NONE, true, 10), &rec),
        Pending(PendingReason::AwaitingProvider)
    );
    // RECALL_ON_DATA_ACCESS but data still on disk: not freed yet.
    assert_eq!(
        classify_dehydration(&unpinned(FileAttrs::RECALL_ON_DATA_ACCESS, true, 4), &rec),
        Pending(PendingReason::AwaitingProvider)
    );
    assert_eq!(
        classify_dehydration(&unpinned(FileAttrs::NONE, false, 10), &rec),
        Pending(PendingReason::NotInSync)
    );
    assert_eq!(
        classify_dehydration(&Ok(local_in_sync(10, 1)), &rec),
        Failed(FailReason::PinChanged)
    );
    assert_eq!(
        classify_dehydration(&Ok(plain(10, 1)), &rec),
        Failed(FailReason::NotPlaceholder)
    );
    assert_eq!(
        classify_dehydration(&unpinned(FileAttrs::NONE, true, 10), &record(2)),
        Failed(FailReason::IdentityChanged)
    );
    assert_eq!(
        classify_dehydration(&Err(OnlineOnlyError::Observe(ObserveError::NotFound)), &rec),
        Failed(FailReason::Missing)
    );
    assert_eq!(
        classify_dehydration(
            &Err(OnlineOnlyError::Observe(ObserveError::AccessDenied)),
            &rec
        ),
        Failed(FailReason::CheckFailed)
    );
}

#[test]
fn poll_through_the_mock() {
    let m = MockOnlineOnly::new();
    m.add(p("a"), local_in_sync(10, 1));
    let rec = run(&m, &p("a"), false, DEFAULT).unwrap().unpinned[0].record;
    assert_eq!(
        m.poll(&p("a"), &rec),
        DehydrationStatus::Pending(PendingReason::AwaitingProvider)
    );
    m.provider_dehydrate(&p("a"));
    assert_eq!(m.poll(&p("a"), &rec), DehydrationStatus::Freed);
}

#[test]
fn status_serializes_with_tag() {
    let s = serde_json::to_string(&DehydrationStatus::Pending(PendingReason::AwaitingProvider))
        .unwrap();
    assert_eq!(s, r#"{"status":"pending","reason":"awaitingProvider"}"#);
    assert_eq!(
        serde_json::to_string(&DehydrationStatus::Freed).unwrap(),
        r#"{"status":"freed"}"#
    );
}

// --- schedule --------------------------------------------------------------------------------

const S: fn(u64) -> Duration = Duration::from_secs;

#[test]
fn tracker_schedule_with_fake_clock() {
    let cfg = PollConfig {
        first_delay: S(3),
        interval: S(10),
        total: S(30),
    };
    let mut t = DehydrationTracker::new(cfg, ["a", "b", "c"], S(100));
    assert_eq!(t.next_due(), Some(S(103)));
    // Not due yet: the probe must not run.
    assert!(!t.poll_due(S(102), |_| unreachable!()));

    let mut probes = Vec::new();
    assert!(t.poll_due(S(103), |k| {
        probes.push(*k);
        match *k {
            "a" => DehydrationStatus::Freed,
            "b" => DehydrationStatus::Failed(FailReason::PinChanged),
            _ => DehydrationStatus::Pending(PendingReason::AwaitingProvider),
        }
    }));
    assert_eq!(probes, ["a", "b", "c"]);
    assert_eq!(t.next_due(), Some(S(113)));

    // Later rounds only probe pending items.
    let mut probed = Vec::new();
    assert!(t.poll_due(S(113), |k| {
        probed.push(*k);
        DehydrationStatus::Pending(PendingReason::AwaitingProvider)
    }));
    assert_eq!(probed, ["c"]);
    assert_eq!(t.next_due(), Some(S(123)));
    // A late tick polls once and reschedules from then, capped at the deadline.
    assert!(t.poll_due(S(125), |_| DehydrationStatus::Pending(
        PendingReason::NotInSync
    )));
    assert_eq!(t.next_due(), Some(S(130)));
    assert!(t.poll_due(S(130), |_| DehydrationStatus::Pending(
        PendingReason::NotInSync
    )));
    assert!(t.is_finished());
    assert_eq!(t.rounds(), 4);
    assert_eq!(
        t.counts(),
        DehydrationCounts {
            freed: 1,
            pending: 1,
            failed: 1
        }
    );
    assert_eq!(
        t.statuses()["c"],
        DehydrationStatus::Pending(PendingReason::NotInSync)
    );
    assert!(!t.poll_due(S(1000), |_| unreachable!()));
}

#[test]
fn tracker_finishes_early_when_everything_is_final() {
    let mut t = DehydrationTracker::new(PollConfig::default(), [1, 2], S(0));
    assert_eq!(t.next_due(), Some(S(3)));
    assert!(t.poll_due(S(3), |_| DehydrationStatus::Freed));
    assert!(t.is_finished());
    assert_eq!(t.counts().freed, 2);
}

#[test]
fn tracker_edge_configs() {
    let empty: DehydrationTracker<u8> = DehydrationTracker::new(PollConfig::default(), [], S(0));
    assert!(empty.is_finished());

    // Zero interval is raised to 1 s; first delay is capped at the total.
    let cfg = PollConfig {
        first_delay: S(60),
        interval: Duration::ZERO,
        total: S(5),
    };
    let mut t = DehydrationTracker::new(cfg, [1], S(0));
    assert_eq!(t.next_due(), Some(S(5)));
    assert!(t.poll_due(S(5), |_| DehydrationStatus::Pending(
        PendingReason::AwaitingProvider
    )));
    assert!(t.is_finished());

    let cfg = PollConfig {
        first_delay: S(0),
        interval: Duration::ZERO,
        total: S(3),
    };
    let mut t = DehydrationTracker::new(cfg, [1], S(0));
    let mut n = 0;
    let mut now = S(0);
    while let Some(due) = t.next_due() {
        now = now.max(due);
        t.poll_due(now, |_| {
            DehydrationStatus::Pending(PendingReason::AwaitingProvider)
        });
        n += 1;
    }
    assert_eq!(n, 4); // at 0, 1, 2, 3 s
}

#[test]
fn default_config_matches_spec() {
    let c = PollConfig::default();
    assert_eq!(c.total, S(300));
    assert!(c.first_delay >= S(2) && c.first_delay <= S(5));
}

// --- review fixes (M4 data safety) -------------------------------------------------------------

#[test]
fn unpin_expect_refuses_another_file() {
    let c = local_in_sync(10, 1);
    let o = &c.observed;
    assert_eq!(UnpinExpect::NONE.refusal(o), None);
    assert_eq!(UnpinExpect::of(o).refusal(o), None);
    let other = local_in_sync(10, 2);
    assert_eq!(
        UnpinExpect::of(&other.observed).refusal(o),
        Some(OnlineOnlyError::IdentityChanged)
    );
    let vol = UnpinExpect {
        volume_serial: o.volume_serial.map(|v| v + 1),
        ..UnpinExpect::of(o)
    };
    assert_eq!(vol.refusal(o), Some(OnlineOnlyError::IdentityChanged));
    let path = UnpinExpect {
        final_path: Some(crate::canon::CanonicalPath::new("{v}", "elsewhere")),
        ..UnpinExpect::NONE
    };
    assert_eq!(path.refusal(o), Some(OnlineOnlyError::PathChanged));
    // Unknown identity on the handle is never taken as a match.
    let mut blind = o.clone();
    blind.fs_id = None;
    blind.final_path = None;
    let want_id = UnpinExpect {
        fs_id: o.fs_id,
        ..UnpinExpect::NONE
    };
    assert_eq!(
        want_id.refusal(&blind),
        Some(OnlineOnlyError::IdentityUnknown)
    );
    let want_path = UnpinExpect {
        final_path: Some(crate::canon::CanonicalPath::new("{v}", "x")),
        ..UnpinExpect::NONE
    };
    assert_eq!(
        want_path.refusal(&blind),
        Some(OnlineOnlyError::PathChanged)
    );
}

#[test]
fn mock_unpin_file_refuses_another_file_before_changing_it() {
    let m = MockOnlineOnly::new();
    m.add(p("a"), local_in_sync(10, 1));
    let other = local_in_sync(10, 2);
    assert_eq!(
        m.unpin_file(&p("a"), DEFAULT, &UnpinExpect::of(&other.observed)),
        Err(OnlineOnlyError::IdentityChanged)
    );
    assert_eq!(
        m.check(&p("a")).unwrap().info().unwrap().pin,
        PinState::Unspecified
    );
}

#[test]
fn a_file_unpinned_before_is_left_to_the_provider() {
    let mut rec = record(1);
    rec.previous = PinState::Unpinned;
    let mut c = local_in_sync(10, 1);
    if let PlaceholderStatus::Placeholder(i) = &mut c.placeholder {
        i.pin = PinState::Unpinned;
    }
    let st = classify_dehydration(&Ok(c.clone()), &rec);
    assert_eq!(
        st,
        DehydrationStatus::Pending(PendingReason::ProviderSchedule)
    );
    assert!(st.is_final(), "not waited for");
    // A file this action unpinned is waited for.
    let st = classify_dehydration(&Ok(c), &record(1));
    assert_eq!(
        st,
        DehydrationStatus::Pending(PendingReason::AwaitingProvider)
    );
    assert!(!st.is_final());
    let s = serde_json::to_string(&DehydrationStatus::Pending(PendingReason::ProviderSchedule))
        .unwrap();
    assert_eq!(s, r#"{"status":"pending","reason":"providerSchedule"}"#);
}

#[test]
fn pin_record_marks_an_unexpected_file_only_when_set() {
    let rec = record(1);
    let s = serde_json::to_string(&rec).unwrap();
    assert!(!s.contains("unexpectedFile"));
    let back: PinRecord = serde_json::from_str(&s).unwrap();
    assert!(!back.unexpected_file);
    let marked = PinRecord {
        unexpected_file: true,
        ..rec
    };
    let s = serde_json::to_string(&marked).unwrap();
    assert!(s.contains(r#""unexpectedFile":true"#));
    assert_eq!(serde_json::from_str::<PinRecord>(&s).unwrap(), marked);
}
