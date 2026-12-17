use std::collections::HashMap;
use std::path::PathBuf;

use super::mock::{MockAction, MockCall, MockRecycleBin};
use super::*;
use crate::journal::{NotRunReason, Outcome};

const GIB: u64 = 1024 * MIB;

fn fixed(volume: &str, capacity: u64, used: u64) -> VolumeBin {
    VolumeBin {
        volume: volume.into(),
        drive: DriveType::Fixed,
        volume_size: Some(1000 * GIB),
        nuke_on_delete: false,
        capacity: Some(capacity),
        capacity_source: CapacitySource::Volume,
        used: Some(used),
        bin_dir_len: Some(62),
        mount_path: Some("C:\\".into()),
    }
}

fn cand(volume: &str, size: u64) -> RecycleCandidate {
    RecycleCandidate::new(volume, size)
}

/// The largest file size whose estimated cost is at most `cost`.
fn size_costing(cost: u64) -> u64 {
    let (mut lo, mut hi) = (0u64, cost);
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        if cand("{x}", mid).cost() <= cost {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    assert!(cand("{x}", lo).cost() <= cost);
    lo
}

fn bins(list: &[VolumeBin]) -> HashMap<String, VolumeBin> {
    list.iter().map(|b| (b.volume.clone(), b.clone())).collect()
}

fn reason(r: Recyclability) -> Option<NotRecyclableReason> {
    match r {
        Recyclability::Recyclable => None,
        Recyclability::NotRecyclable(x) => Some(x),
    }
}

#[test]
fn default_capacity_formula() {
    assert_eq!(default_capacity(0), 0);
    // Small volumes: 10 %.
    assert_eq!(default_capacity(10 * GIB), 1024 * MIB);
    assert_eq!(default_capacity(40 * GIB), 4096 * MIB);
    // Large volumes: 4 GiB + 5 % of the rest.
    assert_eq!(default_capacity(140 * GIB), (4096 + 5120) * MIB);
    // A 1 TB (10^12 bytes) volume as reported by Windows: ~45.6 GiB.
    let c = default_capacity(1_000_000_000_000);
    assert_eq!(c / MIB, 4096 + (953_674 - 40_960) / 20);
}

#[test]
fn decision_table() {
    use NotRecyclableReason as R;
    let mut b = fixed("{v}", 100 * MIB, 0);
    let one = |b: &VolumeBin, size: u64| {
        reason(assess_with(&[cand(&b.volume, size)], &bins(std::slice::from_ref(b))).items[0])
    };
    assert_eq!(one(&b, MIB), None);

    b.drive = DriveType::Network;
    assert_eq!(one(&b, MIB), Some(R::Network));
    b.drive = DriveType::Removable;
    assert_eq!(one(&b, MIB), Some(R::Removable));
    for d in [DriveType::CdRom, DriveType::Ram, DriveType::Unknown] {
        b.drive = d;
        assert_eq!(one(&b, MIB), Some(R::UnsupportedDrive), "{d:?}");
    }
    b.drive = DriveType::Fixed;

    // Removable wins over nuke; nuke wins over capacity problems.
    b.nuke_on_delete = true;
    b.capacity = None;
    assert_eq!(one(&b, MIB), Some(R::NukeOnDelete));
    b.drive = DriveType::Removable;
    assert_eq!(one(&b, MIB), Some(R::Removable));
    b.drive = DriveType::Fixed;
    b.nuke_on_delete = false;
    assert_eq!(one(&b, MIB), Some(R::CapacityUnknown));

    // Folder path length inside the bin: 62 + 1 + 8 + 1 + rel must stay <= 259 - 16.
    let dir = |b: &VolumeBin, rel: u32| {
        let c = RecycleCandidate {
            subtree_rel_len: Some(rel),
            ..cand(&b.volume, MIB)
        };
        reason(assess_with(&[c], &bins(std::slice::from_ref(b))).items[0])
    };
    let limit = MAX_BIN_PATH - BIN_PATH_MARGIN - 72;
    assert_eq!(dir(&b, limit), Some(R::CapacityUnknown), "within the limit");
    assert_eq!(dir(&b, limit + 1), Some(R::PathTooLong));
    let mut nb = b.clone();
    nb.bin_dir_len = None;
    assert_eq!(
        dir(&nb, 10_000),
        Some(R::CapacityUnknown),
        "unknown bin dir: no check"
    );

    b.capacity = Some(100 * MIB);
    assert_eq!(one(&b, 100 * MIB), Some(R::TooLarge), "overhead counts");
    assert_eq!(one(&b, size_costing(100 * MIB)), None);
    assert_eq!(one(&b, size_costing(100 * MIB) + 1), Some(R::TooLarge));

    b.used = None;
    assert_eq!(
        one(&b, 200 * MIB),
        Some(R::TooLarge),
        "too large before usage"
    );
    assert_eq!(one(&b, MIB), Some(R::UsageUnknown));

    b.used = Some(99 * MIB);
    assert_eq!(one(&b, MIB), Some(R::Overflow));
    assert_eq!(one(&b, size_costing(MIB)), None);
    b.used = Some(500 * MIB); // already over capacity
    assert_eq!(one(&b, 0), Some(R::Overflow));
}

/// The cost counts allocation per file: a folder of many tiny files takes far more room in the
/// bin than its logical size, and the allocated size counts when it is larger.
#[test]
fn cost_counts_files_allocation_and_a_margin() {
    let file = cand("{a}", 100);
    assert!(file.cost() >= 100 + 2 * ITEM_OVERHEAD, "{}", file.cost());
    let tiny_files = RecycleCandidate {
        allocated: 10_000 * 4096,
        files: 10_000,
        ..cand("{a}", 10_000)
    };
    assert!(
        tiny_files.cost() > 10_000 * ITEM_OVERHEAD,
        "{}",
        tiny_files.cost()
    );
    let sparse = RecycleCandidate {
        allocated: 0,
        ..cand("{a}", 50 * MIB)
    };
    assert!(sparse.cost() > 50 * MIB);
    let compressed_or_slack = RecycleCandidate {
        allocated: 80 * MIB,
        ..cand("{a}", 50 * MIB)
    };
    assert!(compressed_or_slack.cost() > 80 * MIB);
    // The margin: more than the plain sum.
    let big = cand("{a}", 64 * MIB);
    assert!(big.cost() > 64 * MIB + 2 * ITEM_OVERHEAD);

    // A folder of 10 000 tiny files does not fit into 10 MiB of room although its logical
    // size is 10 kB.
    let v = fixed("{a}", GIB, GIB - 10 * MIB);
    let a = assess_with(&[tiny_files], &bins(&[v]));
    assert_eq!(
        a.items[0],
        Recyclability::NotRecyclable(NotRecyclableReason::Overflow)
    );
}

#[test]
fn network_volume_key_is_network_even_without_facts() {
    let a = assess_with(&[cand("unc:server:share", 1)], &HashMap::new());
    assert_eq!(
        a.items,
        vec![Recyclability::NotRecyclable(NotRecyclableReason::Network)]
    );
    let a = assess_with(&[cand("{missing}", 1)], &HashMap::new());
    assert_eq!(
        a.items,
        vec![Recyclability::NotRecyclable(
            NotRecyclableReason::UnsupportedDrive
        )]
    );
}

#[test]
fn overflow_is_first_fit_per_volume() {
    let cost = |mib: u64| size_costing(mib * MIB); // largest size costing at most `mib` MiB
    let v1 = fixed("{a}", 10 * MIB, 4 * MIB); // room 6 MiB
    let v2 = fixed("{b}", 10 * MIB, 0); // room 10 MiB
    let items = [
        cand("{a}", cost(4)), // fits, room 2
        cand("{b}", cost(9)), // fits, room 1
        cand("{a}", cost(3)), // overflow
        cand("{a}", cost(2)), // fits, room 0
        cand("{a}", 0),       // overflow (overhead alone)
        cand("{b}", cost(1)), // fits, room 0
    ];
    let a = assess_with(&items, &bins(&[v1, v2]));
    let r: Vec<_> = a.items.iter().map(|x| reason(*x)).collect();
    use NotRecyclableReason::Overflow as O;
    assert_eq!(r, vec![None, None, Some(O), None, Some(O), None]);
    assert!(!a.all_recyclable());

    assert_eq!(a.volumes.len(), 2);
    let sa = &a.volumes[0];
    assert_eq!(sa.bin.volume, "{a}");
    assert_eq!(
        (
            sa.items,
            sa.recyclable_items,
            sa.overflow_items,
            sa.other_items
        ),
        (4, 2, 2, 0)
    );
    assert_eq!(sa.recyclable_bytes, cost(4) + cost(2));
    assert_eq!(sa.overflow_bytes, cost(3));
    let sb = &a.volumes[1];
    assert_eq!(
        (sb.items, sb.recyclable_items, sb.overflow_items),
        (2, 2, 0)
    );
}

#[test]
fn other_reasons_are_counted_separately() {
    let mut v = fixed("{a}", 10 * MIB, 0);
    v.nuke_on_delete = true;
    let a = assess_with(&[cand("{a}", 5), cand("{a}", 7)], &bins(&[v]));
    let s = &a.volumes[0];
    assert_eq!(
        (s.other_items, s.other_bytes, s.recyclable_items),
        (2, 12, 0)
    );
}

#[test]
fn volumes_without_a_bin_are_flagged_in_the_summary() {
    use NotRecyclableReason as R;
    let fixed_nuke = {
        let mut v = fixed("{a}", 10 * MIB, 0);
        v.nuke_on_delete = true;
        v
    };
    let mut usb = fixed("{u}", 10 * MIB, 0);
    usb.drive = DriveType::Removable;
    let mut net = fixed("{n}", 10 * MIB, 0);
    net.drive = DriveType::Network;
    let mut cd = fixed("{c}", 10 * MIB, 0);
    cd.drive = DriveType::CdRom;
    let a = assess_with(
        &[
            cand("{a}", 1),
            cand("{u}", 1),
            cand("{n}", 1),
            cand("{c}", 1),
            cand("unc:\\\\srv\\s", 1),
        ],
        &bins(&[fixed_nuke, usb, net, cd]),
    );
    let got: Vec<_> = a.volumes.iter().map(|v| v.no_bin).collect();
    assert_eq!(
        got,
        [
            None, // NukeOnDelete still has a bin setting
            Some(R::Removable),
            Some(R::Network),
            Some(R::UnsupportedDrive),
            Some(R::Network),
        ]
    );
    assert_eq!(fixed("{f}", 1, 0).no_bin_reason(), None);
}

#[test]
fn free_room() {
    assert_eq!(fixed("{a}", 10, 4).free(), Some(6));
    assert_eq!(fixed("{a}", 10, 40).free(), Some(0));
    assert_eq!(VolumeBin::unknown("{a}").free(), None);
}

#[test]
fn assess_queries_each_volume_once() {
    let m = MockRecycleBin::new();
    m.set_bin(fixed("{a}", GIB, 0));
    let a = assess(&m, &[cand("{a}", 1), cand("{b}", 1), cand("{a}", 2)]);
    assert_eq!(a.items[0], Recyclability::Recyclable);
    assert_eq!(
        a.items[1],
        Recyclability::NotRecyclable(NotRecyclableReason::UnsupportedDrive)
    );
    let queried: Vec<_> = m
        .calls()
        .into_iter()
        .filter(|c| matches!(c, MockCall::VolumeBin(_)))
        .collect();
    assert_eq!(queried.len(), 2);
}

#[test]
fn serde_shapes_for_the_preview() {
    let s = serde_json::to_string(&Recyclability::NotRecyclable(NotRecyclableReason::Overflow))
        .unwrap();
    assert_eq!(s, r#"{"kind":"notRecyclable","reason":"overflow"}"#);
    let s = serde_json::to_string(&Recyclability::Recyclable).unwrap();
    assert_eq!(s, r#"{"kind":"recyclable"}"#);
}

fn paths(v: &[&str]) -> Vec<PathBuf> {
    v.iter().map(PathBuf::from).collect()
}

fn items(v: &[&str]) -> Vec<BatchItem> {
    unchecked_items(&paths(v))
}

#[test]
fn mock_recycle_and_restore() {
    let m = MockRecycleBin::new();
    m.script("b", MockAction::Fail(5));
    let r = m.recycle(&items(&["a", "b", "c"]), &CancelToken::new());
    assert!(r.stop.is_none());
    let Outcome::Succeeded {
        recycle_id: Some(id_a),
        ..
    } = r.outcomes[0].clone()
    else {
        panic!("{:?}", r.outcomes[0]);
    };
    assert!(matches!(r.outcomes[1], Outcome::Failed { code: 5, .. }));
    assert_eq!(m.recycled(), paths(&["a", "c"]));

    assert_eq!(
        m.restore(&id_a, Path::new("other"), &no_check()),
        Err(RestoreError::Mismatch)
    );
    m.occupy("a");
    assert_eq!(
        m.restore(&id_a, Path::new("a"), &no_check()),
        Err(RestoreError::Conflict)
    );
    let m2 = MockRecycleBin::new();
    let r = m2.recycle(&items(&["x"]), &CancelToken::new());
    let Outcome::Succeeded {
        recycle_id: Some(id),
        ..
    } = r.outcomes[0].clone()
    else {
        panic!()
    };
    assert_eq!(
        m2.restore(&id, Path::new("x"), &no_check()),
        Ok(PathBuf::from("x"))
    );
    assert_eq!(
        m2.restore(&id, Path::new("x"), &no_check()),
        Err(RestoreError::NotInRecycleBin)
    );
    let r = m2.recycle(&items(&["y"]), &CancelToken::new());
    let Outcome::Succeeded {
        recycle_id: Some(id),
        ..
    } = r.outcomes[0].clone()
    else {
        panic!()
    };
    m2.empty_bin();
    assert_eq!(
        m2.restore(&id, Path::new("y"), &no_check()),
        Err(RestoreError::NotInRecycleBin)
    );
}

fn no_check() -> RestoreCheck<'static> {
    mock::unchecked_restore()
}

/// The restore check (L2): the location must resolve to the journal's canonical path and must
/// not be denied or inside a sync folder.
#[test]
fn restore_check_refuses_changed_or_protected_locations() {
    use crate::canon::CanonicalPath;
    use crate::cloud::{SyncRoot, SyncRootSource, SyncRoots};
    use crate::denylist::{Denylist, SystemLocations};
    let v = "{00000000-0000-0000-0000-000000000001}";
    let c = |rel: &str| CanonicalPath::new(v, rel);
    let denylist = Denylist::new(&SystemLocations {
        windows: Some(c("Windows")),
        program_files: Some(c("Program Files")),
        program_files_x86: Some(c("Program Files (x86)")),
        program_data: Some(c("ProgramData")),
        other_profiles: Some(vec![]),
        ..SystemLocations::default()
    });
    let sync = SyncRoots::new(vec![SyncRoot {
        path: c("Users/Me/OneDrive"),
        display_path: r"C:\Users\Me\OneDrive".into(),
        provider: "OneDrive".into(),
        display_name: "OneDrive".into(),
        registered: true,
        source: SyncRootSource::CloudFiles,
    }]);
    let recorded = c("Users/Me/proj/a.txt").journal_form();
    let check = RestoreCheck {
        canonical: Some(&recorded),
        denylist: &denylist,
        sync_roots: &sync,
    };
    assert_eq!(check.check(&c("users/me/PROJ/a.txt")), Ok(()));
    assert_eq!(
        check.check(&c("Windows/System32/a.txt")),
        Err(RestoreError::PathChanged),
        "a junction on the way leads elsewhere"
    );
    let unrecorded = RestoreCheck {
        canonical: None,
        ..check
    };
    assert_eq!(unrecorded.check(&c("Users/Me/proj/a.txt")), Ok(()));
    assert_eq!(
        unrecorded.check(&c("Windows/System32/a.txt")),
        Err(RestoreError::Protected)
    );
    assert_eq!(
        unrecorded.check(&c("Users/Me/OneDrive/a.txt")),
        Err(RestoreError::Protected)
    );

    // The mock applies the check when it knows where the path resolves.
    let m = MockRecycleBin::new();
    let r = m.recycle(&items(&["a"]), &CancelToken::new());
    let Outcome::Succeeded {
        recycle_id: Some(id),
        ..
    } = r.outcomes[0].clone()
    else {
        panic!()
    };
    m.resolve_as("a", c("Windows/a"));
    assert_eq!(
        m.restore(&id, Path::new("a"), &check),
        Err(RestoreError::PathChanged)
    );
    m.resolve_as("a", c("Users/Me/proj/a.txt"));
    assert_eq!(
        m.restore(&id, Path::new("a"), &check),
        Ok(PathBuf::from("a"))
    );
}

#[test]
fn mock_changed_and_deleted_not_recycled() {
    let m = MockRecycleBin::new();
    m.script(
        "a",
        MockAction::ChangedBeforeAction(crate::pipeline::SkipCode::IdentityChanged),
    );
    m.script("b", MockAction::DeletedNotRecycled);
    let r = m.recycle(&items(&["a", "b", "c"]), &CancelToken::new());
    assert_eq!(r.stop, None);
    assert_eq!(
        r.outcomes[0],
        Outcome::Skipped {
            reason: "identityChanged".into()
        }
    );
    assert_eq!(r.outcomes[1], Outcome::deleted_not_recycled());
    assert!(matches!(
        r.outcomes[2],
        Outcome::Succeeded {
            recycle_id: Some(_),
            ..
        }
    ));
    assert_eq!(m.deleted(), paths(&["b"]));
    assert_eq!(m.recycled(), paths(&["c"]));
}

#[test]
fn mock_stops() {
    let m = MockRecycleBin::new();
    m.script("b", MockAction::Refuse);
    let r = m.recycle(&items(&["a", "b", "c"]), &CancelToken::new());
    assert_eq!(r.stop, Some(StopReason::Refused));
    assert!(matches!(r.outcomes[0], Outcome::Succeeded { .. }));
    assert_eq!(
        r.outcomes[1],
        Outcome::Skipped {
            reason: SKIP_NOT_RECYCLABLE.into()
        }
    );
    assert_eq!(
        r.outcomes[2],
        Outcome::NotRun {
            reason: NotRunReason::Aborted
        }
    );

    let m = MockRecycleBin::new();
    m.script("b", MockAction::VolumeGone);
    let r = m.recycle(&items(&["a", "b", "c"]), &CancelToken::new());
    assert_eq!(r.stop, Some(StopReason::VolumeGone));
    assert!(matches!(r.outcomes[1], Outcome::Failed { .. }));

    let m = MockRecycleBin::new();
    m.script("b", MockAction::CancelBefore);
    let cancel = CancelToken::new();
    let r = m.delete_permanently(
        &items(&["a", "b", "c"]),
        PermanentDeleteConsent::granted_for_this_operation(),
        &cancel,
    );
    assert_eq!(r.stop, Some(StopReason::Cancelled));
    assert_eq!(m.deleted(), paths(&["a"]));
    assert_eq!(
        &r.outcomes[1..],
        &[
            Outcome::NotRun {
                reason: NotRunReason::Cancelled
            },
            Outcome::NotRun {
                reason: NotRunReason::Cancelled
            }
        ]
    );
}

#[test]
fn not_run_report() {
    let r = BatchReport::not_run(2, StopReason::VolumeGone);
    assert_eq!(r.outcomes.len(), 2);
    assert_eq!(
        r.outcomes[0],
        Outcome::NotRun {
            reason: NotRunReason::Aborted
        }
    );
}
