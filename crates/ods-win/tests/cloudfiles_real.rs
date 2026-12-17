//! End-to-end tests of the online-only primitives (`ods_win::cloudfiles`, spec §9.3) against a
//! temporary sync root registered by the test itself (M4-07). Only files inside that root are
//! touched; the root is unregistered and deleted afterwards. Skipped (with a message) where
//! the Cloud Files filter is unavailable.

#![cfg(windows)]
#![allow(clippy::print_stdout, clippy::print_stderr)]

mod test_sync_provider;

use std::os::windows::fs::MetadataExt;
use std::path::Path;
use std::time::Duration;

use ods_core::attrs::FileAttrs;
use ods_core::online_only::{
    DehydrationStatus, DehydrationTracker, OnlineOnlyError, OnlineOnlyOps, PendingReason, PinState,
    PlaceholderStatus, PollConfig, Refusal, UnpinExpect, UnpinMethod, UnpinPolicy, unpin,
};
use ods_core::scan::CancelToken;
use ods_win::cloudfiles::WinOnlineOnly;
use test_sync_provider::*;
use windows::Win32::Storage::CloudFilters::*;

const DEFAULT: UnpinPolicy = UnpinPolicy {
    allow_pinned: false,
};

fn attrs(p: &Path) -> u32 {
    std::fs::symlink_metadata(p)
        .map(|m| m.file_attributes())
        .unwrap_or(0)
}

fn pin_of(p: &Path) -> Option<i32> {
    raw_placeholder_info(p).map(|i| i.PinState.0)
}

fn on_disk(p: &Path) -> Option<i64> {
    raw_placeholder_info(p).map(|i| i.OnDiskDataSize)
}

fn run(p: &Path, is_dir: bool) -> Result<ods_core::online_only::UnpinReport, OnlineOnlyError> {
    unpin(
        &WinOnlineOnly::new(),
        p,
        is_dir,
        DEFAULT,
        &CancelToken::new(),
    )
}

#[test]
fn in_sync_local_file_is_unpinned_then_freed_and_repinned() {
    let Some(r) = provider_or_skip() else { return };
    let ops = WinOnlineOnly::new();
    let f = r.write_local("a.bin", 64 * 1024, true);

    let c = ops.check(&f).unwrap();
    let info = *c.info().expect("placeholder");
    assert_eq!(info.pin, PinState::Unspecified);
    assert!(info.in_sync);
    assert_eq!(info.on_disk_bytes, 64 * 1024);
    assert!(c.observed.reparse_tag.is_cloud(), "{c:?}");
    assert!(c.observed.fs_id.is_some() && c.observed.volume_serial.is_some());
    assert!(c.observed.final_path.is_some());
    assert_eq!(c.unpin_refusal(DEFAULT), None);

    let report = run(&f, false).unwrap();
    assert_eq!(report.unpinned.len(), 1);
    let rec = report.unpinned[0].record;
    assert_eq!(rec.previous, PinState::Unspecified);
    assert_eq!(rec.method, UnpinMethod::PinState);
    assert_eq!(pin_of(&f), Some(CF_PIN_STATE_UNPINNED.0));
    assert_ne!(attrs(&f) & FileAttrs::UNPINNED.0, 0);

    // The provider has not acted yet.
    assert_eq!(
        ops.poll(&f, &rec),
        DehydrationStatus::Pending(PendingReason::AwaitingProvider)
    );
    let (done, failed) = r.provider_sweep();
    assert_eq!(done, vec![f.clone()], "{failed:?}");
    assert_eq!(ops.poll(&f, &rec), DehydrationStatus::Freed);
    assert_ne!(attrs(&f) & FileAttrs::RECALL_ON_DATA_ACCESS.0, 0);
    assert_eq!(on_disk(&f), Some(0));

    // Undo restores exactly the previous state and downloads nothing.
    ops.repin(&f, &rec).unwrap();
    assert_eq!(pin_of(&f), Some(CF_PIN_STATE_UNSPECIFIED.0));
    assert_eq!(attrs(&f) & (FileAttrs::PINNED.0 | FileAttrs::UNPINNED.0), 0);
    assert_eq!(on_disk(&f), Some(0));
    // A second undo is refused: the state is no longer the one this app set.
    assert_eq!(
        ops.repin(&f, &rec),
        Err(OnlineOnlyError::PinChanged(PinState::Unspecified))
    );
    assert_eq!(r.own_fetches(), 0, "our calls must not hydrate");
}

#[test]
fn ineligible_items_are_refused_and_left_unchanged() {
    let Some(r) = provider_or_skip() else { return };
    let ops = WinOnlineOnly::new();
    let dirty = r.write_local("dirty.bin", 4096, false);
    let plain = r.write_plain("plain.bin", 4096);
    let pinned = r.write_local("pinned.bin", 4096, true);
    r.set_pin(&pinned, CF_PIN_STATE_PINNED, CF_SET_PIN_FLAG_NONE);
    let excluded = r.write_local("excluded.bin", 4096, true);
    r.set_pin(&excluded, CF_PIN_STATE_EXCLUDED, CF_SET_PIN_FLAG_NONE);
    r.create_placeholders("", &[("online.bin", Some(4096))]);
    let online = r.path("online.bin");

    let cases = [
        (&dirty, Refusal::NotInSync),
        (&plain, Refusal::NotPlaceholder),
        (&pinned, Refusal::Pinned),
        (&excluded, Refusal::Excluded),
        (&online, Refusal::NothingToFree),
    ];
    let before: Vec<_> = cases.iter().map(|(p, _)| (attrs(p), pin_of(p))).collect();
    for (p, want) in &cases {
        assert_eq!(
            ops.check(p).unwrap().unpin_refusal(DEFAULT),
            Some(*want),
            "{p:?}"
        );
        // Through the core entry point (checks first) ...
        assert_eq!(run(p, false), Err(OnlineOnlyError::Refused(*want)), "{p:?}");
        // ... and directly: the platform's in-handle re-check refuses on its own.
        assert_eq!(
            ops.unpin_file(p, DEFAULT, &UnpinExpect::NONE),
            Err(OnlineOnlyError::Refused(*want)),
            "{p:?}"
        );
    }
    // Excluded and unsynced also with the pinned opt-in.
    let opt_in = UnpinPolicy { allow_pinned: true };
    assert_eq!(
        ops.unpin_file(&excluded, opt_in, &UnpinExpect::NONE),
        Err(OnlineOnlyError::Refused(Refusal::Excluded))
    );
    assert_eq!(
        ops.unpin_file(&dirty, opt_in, &UnpinExpect::NONE),
        Err(OnlineOnlyError::Refused(Refusal::NotInSync))
    );
    let after: Vec<_> = cases.iter().map(|(p, _)| (attrs(p), pin_of(p))).collect();
    assert_eq!(before, after);
    assert_eq!(
        ops.check(&plain).unwrap().placeholder,
        PlaceholderStatus::NotPlaceholder
    );
    assert_eq!(r.own_fetches(), 0);
}

#[test]
fn folder_walk_skips_protected_children_and_continues() {
    let Some(r) = provider_or_skip() else { return };
    let d = r.mkdir_placeholder("d");
    let ok1 = r.write_local(r"d\ok1.bin", 8192, true);
    let pinned = r.write_local(r"d\pinned.bin", 8192, true);
    r.set_pin(&pinned, CF_PIN_STATE_PINNED, CF_SET_PIN_FLAG_NONE);
    let excluded = r.write_local(r"d\excluded.bin", 8192, true);
    r.set_pin(&excluded, CF_PIN_STATE_EXCLUDED, CF_SET_PIN_FLAG_NONE);
    let dirty = r.write_local(r"d\dirty.bin", 8192, false);
    let plain = r.write_plain(r"d\plain.bin", 8192);
    r.create_placeholders("d", &[("online.bin", Some(8192))]);
    // A name Win32 would alter (trailing dot), created through the verbatim form.
    let mut bad = std::ffi::OsString::from(r"\\?\");
    bad.push(d.join("bad."));
    std::fs::write(&bad, b"x").unwrap();
    r.mkdir_placeholder(r"d\sub");
    let ok2 = r.write_local(r"d\sub\ok2.bin", 8192, true);

    let report = run(&d, true).unwrap();
    let mut done: Vec<_> = report.unpinned.iter().map(|i| i.path.clone()).collect();
    done.sort();
    assert_eq!(done, vec![ok1.clone(), ok2.clone()]);
    let mut skipped: Vec<_> = report
        .skipped
        .iter()
        .map(|s| {
            (
                s.path.file_name().unwrap().to_string_lossy().into_owned(),
                s.reason.code(),
            )
        })
        .collect();
    skipped.sort();
    assert_eq!(
        skipped,
        vec![
            ("bad.".to_owned(), "nameNotSupported"),
            ("dirty.bin".to_owned(), "notInSync"),
            ("excluded.bin".to_owned(), "excluded"),
            ("online.bin".to_owned(), "nothingToFree"),
            ("pinned.bin".to_owned(), "pinned"),
            ("plain.bin".to_owned(), "notPlaceholder"),
        ]
    );
    // Unlike CF_SET_PIN_FLAG_RECURSE, nothing protected changed.
    assert_eq!(pin_of(&d), Some(CF_PIN_STATE_UNSPECIFIED.0));
    assert_eq!(pin_of(&pinned), Some(CF_PIN_STATE_PINNED.0));
    assert_eq!(pin_of(&excluded), Some(CF_PIN_STATE_EXCLUDED.0));
    assert_eq!(pin_of(&dirty), Some(CF_PIN_STATE_UNSPECIFIED.0));
    assert_eq!(attrs(&plain) & FileAttrs::UNPINNED.0, 0);

    r.provider_sweep();
    let ops = WinOnlineOnly::new();
    for i in &report.unpinned {
        assert_eq!(ops.poll(&i.path, &i.record), DehydrationStatus::Freed);
    }
    assert_eq!(on_disk(&pinned), Some(8192));
    assert_eq!(on_disk(&excluded), Some(8192));
    assert_eq!(r.own_fetches(), 0);
}

#[test]
fn recurse_flag_overwrites_protected_children() {
    // Documents why `unpin` walks folders itself (see `ods_core::online_only`): the API's
    // recursion does not respect pinned / excluded / unsynced / plain children.
    let Some(r) = provider_or_skip() else { return };
    let d = r.mkdir_placeholder("d");
    let pinned = r.write_local(r"d\pinned.bin", 4096, true);
    r.set_pin(&pinned, CF_PIN_STATE_PINNED, CF_SET_PIN_FLAG_NONE);
    let excluded = r.write_local(r"d\excluded.bin", 4096, true);
    r.set_pin(&excluded, CF_PIN_STATE_EXCLUDED, CF_SET_PIN_FLAG_NONE);
    let plain = r.write_plain(r"d\plain.bin", 4096);
    r.set_pin(&d, CF_PIN_STATE_UNPINNED, CF_SET_PIN_FLAG_RECURSE);
    assert_eq!(pin_of(&pinned), Some(CF_PIN_STATE_UNPINNED.0));
    assert_eq!(pin_of(&excluded), Some(CF_PIN_STATE_UNPINNED.0));
    assert_ne!(attrs(&plain) & FileAttrs::UNPINNED.0, 0);
}

#[test]
fn attribute_fallback_unpins_and_repins() {
    let Some(r) = provider_or_skip() else { return };
    let ops = WinOnlineOnly::attributes_only();
    let f = r.write_local("a.bin", 16384, true);
    let report = unpin(&ops, &f, false, DEFAULT, &CancelToken::new()).unwrap();
    let rec = report.unpinned[0].record;
    assert_eq!(rec.method, UnpinMethod::Attributes);
    assert_eq!(rec.previous, PinState::Unspecified);
    assert_eq!(pin_of(&f), Some(CF_PIN_STATE_UNPINNED.0));
    let info = raw_placeholder_info(&f).unwrap();
    assert_eq!(
        info.InSyncState, CF_IN_SYNC_STATE_IN_SYNC,
        "setting the pin attribute must not make the file look modified"
    );
    r.provider_sweep();
    assert_eq!(ops.poll(&f, &rec), DehydrationStatus::Freed);
    ops.repin(&f, &rec).unwrap();
    assert_eq!(pin_of(&f), Some(CF_PIN_STATE_UNSPECIFIED.0));
    assert_eq!(attrs(&f) & (FileAttrs::PINNED.0 | FileAttrs::UNPINNED.0), 0);
    // Refusals apply to the fallback too.
    let dirty = r.write_local("dirty.bin", 4096, false);
    assert_eq!(
        ops.unpin_file(&dirty, DEFAULT, &UnpinExpect::NONE),
        Err(OnlineOnlyError::Refused(Refusal::NotInSync))
    );
    assert_eq!(r.own_fetches(), 0);
}

#[test]
fn pinned_opt_in_records_pinned_and_undo_pins_again() {
    let Some(r) = provider_or_skip() else { return };
    let ops = WinOnlineOnly::new();
    let f = r.write_local("p.bin", 4096, true);
    r.set_pin(&f, CF_PIN_STATE_PINNED, CF_SET_PIN_FLAG_NONE);
    let opt_in = UnpinPolicy { allow_pinned: true };
    let report = unpin(&ops, &f, false, opt_in, &CancelToken::new()).unwrap();
    let rec = report.unpinned[0].record;
    assert_eq!(rec.previous, PinState::Pinned);
    assert_eq!(pin_of(&f), Some(CF_PIN_STATE_UNPINNED.0));
    ops.repin(&f, &rec).unwrap();
    assert_eq!(pin_of(&f), Some(CF_PIN_STATE_PINNED.0));
    assert_ne!(attrs(&f) & FileAttrs::PINNED.0, 0);
}

#[test]
fn files_below_a_pinned_folder_are_refused_by_default() {
    let Some(r) = provider_or_skip() else { return };
    let d = r.mkdir_placeholder("d");
    let f = r.write_local(r"d\a.bin", 4096, true);
    r.set_pin(&d, CF_PIN_STATE_PINNED, CF_SET_PIN_FLAG_NONE);
    assert_eq!(pin_of(&f), Some(CF_PIN_STATE_UNSPECIFIED.0));
    assert_eq!(
        run(&f, false),
        Err(OnlineOnlyError::Refused(Refusal::ParentPinned))
    );
    assert_eq!(
        run(&d, true),
        Err(OnlineOnlyError::Refused(Refusal::Pinned))
    );
    assert_eq!(pin_of(&f), Some(CF_PIN_STATE_UNSPECIFIED.0));
}

#[test]
fn undo_refuses_a_replaced_file() {
    let Some(r) = provider_or_skip() else { return };
    let ops = WinOnlineOnly::new();
    let f = r.write_local("a.bin", 4096, true);
    let rec = run(&f, false).unwrap().unpinned[0].record;
    std::fs::remove_file(&f).unwrap();
    r.write_local("a.bin", 4096, true);
    r.set_pin(&f, CF_PIN_STATE_UNPINNED, CF_SET_PIN_FLAG_NONE);
    assert_eq!(ops.repin(&f, &rec), Err(OnlineOnlyError::IdentityChanged));
    assert_eq!(pin_of(&f), Some(CF_PIN_STATE_UNPINNED.0));
}

#[test]
fn checks_and_polls_never_hydrate_online_only_files() {
    let Some(r) = provider_or_skip() else { return };
    let ops = WinOnlineOnly::new();
    r.create_placeholders("", &[("online.bin", Some(1 << 20))]);
    let f = r.path("online.bin");
    let rec = ods_core::online_only::PinRecord {
        previous: PinState::Unspecified,
        fs_id: None,
        volume_serial: None,
        method: UnpinMethod::PinState,
        unexpected_file: false,
    };
    for _ in 0..20 {
        let c = ops.check(&f).unwrap();
        assert!(c.observed.attrs.contains(FileAttrs::RECALL_ON_DATA_ACCESS));
        let _ = ops.poll(&f, &rec);
        let _ = ops.unpin_file(&f, DEFAULT, &UnpinExpect::NONE);
    }
    let _ = ops.list_dir(&r.root).unwrap();
    assert_eq!(on_disk(&f), Some(0));
    assert_eq!(r.own_fetches(), 0);

    // Positive control: reading the data does go through the provider, so the counter works.
    let data = std::fs::read(&f).unwrap();
    assert_eq!(data.len(), 1 << 20);
    assert!(
        data.iter()
            .enumerate()
            .all(|(i, &b)| b == pattern_byte(i as i64))
    );
    assert!(r.own_fetches() > 0);
}

#[test]
fn open_file_and_tracker_follow_up() {
    let Some(r) = provider_or_skip() else { return };
    let ops = WinOnlineOnly::new();
    let a = r.write_local("a.bin", 4096, true);
    let b = r.write_local("b.bin", 4096, true);
    let ra = run(&a, false).unwrap().unpinned[0].record;
    let rb = run(&b, false).unwrap().unpinned[0].record;

    // `b` is open in "another program" while the provider tries to free it.
    let held = std::fs::File::open(&b).unwrap();
    let (_, failed) = r.provider_sweep();
    println!("dehydration with an open handle: {failed:?}");

    let cfg = PollConfig {
        first_delay: Duration::from_secs(3),
        interval: Duration::from_secs(10),
        total: Duration::from_secs(60),
    };
    let mut t = DehydrationTracker::new(cfg, [a.clone(), b.clone()], Duration::ZERO);
    let probe = |p: &std::path::PathBuf| ops.poll(p, if *p == a { &ra } else { &rb });
    assert!(t.poll_due(Duration::from_secs(3), probe));
    assert_eq!(t.statuses()[&a], DehydrationStatus::Freed);
    let b_status = t.statuses()[&b];
    // Whatever the provider managed, the status must match the file's real state.
    if on_disk(&b) == Some(0) {
        assert_eq!(b_status, DehydrationStatus::Freed);
    } else {
        assert_eq!(
            b_status,
            DehydrationStatus::Pending(PendingReason::AwaitingProvider)
        );
    }
    drop(held);
    r.provider_sweep();
    assert!(t.poll_due(Duration::from_secs(13), probe) || t.is_finished());
    assert_eq!(t.statuses()[&b], DehydrationStatus::Freed);
    assert!(t.is_finished());
    assert_eq!(t.counts().freed, 2);
}
