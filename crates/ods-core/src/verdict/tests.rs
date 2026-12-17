use std::sync::atomic::AtomicU64;

use super::*;
use crate::aggregate::{AggregatedTree, SizeMode, aggregate};
use crate::attrs::{FileAttrs, ReparseTag};
use crate::canon::CanonicalPath;
use crate::cloud::{DiscoveryWarning, SyncRoot, SyncRootSource, SyncRoots};
use crate::denylist::{DenyReason, Denylist, SystemLocations};
use crate::model::{FileTime, NodeFlags, NodeId, Times};
use crate::rules::{PathVars, RuleSet, RuleSource};
use crate::scan::mock::*;
use crate::scan::{BuildLimits, CancelToken, ScanProgress, ScanRoot, run_scan_with};
use crate::settings::ReviewCondition;
use crate::verdict::CloudReason;

const C: &str = "{c0000000-0000-0000-0000-00000000000c}";
const GIB: u64 = 1 << 30;
const DAY: i64 = 864_000_000_000;
/// 2026-01-01 as FILETIME (any fixed instant works).
const NOW: FileTime = 134_116_992_000_000_000;

fn c(rel: &str) -> CanonicalPath {
    CanonicalPath::new(C, rel)
}

fn locations() -> SystemLocations {
    SystemLocations {
        windows: Some(c("Windows")),
        program_files: Some(c("Program Files")),
        program_files_x86: Some(c("Program Files (x86)")),
        additional_program_files: vec![],
        program_data: Some(c("ProgramData")),
        user_profiles_root: Some(c("Users")),
        current_profile: Some(c("Users/Me")),
        other_profiles: Some(vec![c("Users/Other")]),
        local_app_data: Some(c("Users/Me/AppData/Local")),
        roaming_app_data: Some(c("Users/Me/AppData/Roaming")),
        user_temp: Some(c("Users/Me/AppData/Local/Temp")),
    }
}

struct Vars;

impl PathVars for Vars {
    fn resolve(&self, name: &str) -> Option<CanonicalPath> {
        match name.to_lowercase().as_str() {
            "localappdata" => Some(c("Users/Me/AppData/Local")),
            "systemroot" => Some(c("Windows")),
            _ => None,
        }
    }
}

const RULES: &str = r#"
schema_version = 1

[[rule]]
id = "t.cache"
pattern = "%LOCALAPPDATA%/App/Cache/**"
category = "SafeToDelete"
risk = "low"
regenerable = true
description = { en = "App cache", ja = "アプリのキャッシュ" }

[[rule]]
id = "t.nm"
pattern = "**/node_modules/**"
category = "SafeToDelete"
risk = "low"
regenerable = true
description = { en = "npm packages" }

[[rule]]
id = "t.dump"
pattern = "**/*.dmp"
category = "Review"
risk = "medium"
regenerable = false
description = { en = "Crash dumps" }

[[rule]]
id = "t.wintemp"
pattern = "%SystemRoot%/Temp/**"
category = "SafeToDelete"
risk = "low"
regenerable = true
description = { en = "Windows temp" }

[[rule]]
id = "t.unresolved"
pattern = "%NOPE%/x/**"
category = "SafeToDelete"
risk = "low"
regenerable = true
description = { en = "Disabled" }
"#;

fn rules() -> RuleSet {
    RuleSet::from_sources(
        &[RuleSource {
            name: "test.toml",
            text: RULES,
        }],
        &Vars,
    )
    .unwrap()
}

fn sync_root(rel: &str, registered: bool) -> SyncRoot {
    SyncRoot {
        path: c(rel),
        display_path: format!("C:\\{}", rel.replace('/', "\\")),
        provider: if registered { "OneDrive" } else { "Dropbox" }.into(),
        display_name: rel.rsplit('/').next().unwrap().into(),
        registered,
        source: if registered {
            SyncRootSource::CloudFiles
        } else {
            SyncRootSource::DropboxInfo
        },
    }
}

fn review() -> ReviewCondition {
    ReviewCondition {
        min_age_days: 365,
        min_size_bytes: GIB,
    }
}

fn old() -> Times {
    Times {
        created: NOW - 400 * DAY,
        modified: NOW - 400 * DAY,
        accessed: NOW - 400 * DAY,
    }
}

fn scan_limited(tree: MockNode, max_nodes: usize) -> AggregatedTree {
    let t = run_scan_with(
        &MockScanner::new(mock_volume(true), tree),
        &ScanRoot::new("/"),
        &ScanProgress::new(),
        &CancelToken::new(),
        BuildLimits { max_nodes },
    )
    .unwrap();
    aggregate(t)
}

fn scan(tree: MockNode) -> AggregatedTree {
    scan_limited(tree, BuildLimits::default().max_nodes)
}

struct Env {
    denylist: Denylist,
    roots: SyncRoots,
    rules: RuleSet,
    root: CanonicalPath,
    warnings: Vec<DiscoveryWarning>,
}

impl Env {
    fn new(roots: Vec<SyncRoot>) -> Self {
        Self {
            denylist: Denylist::new(&locations()),
            roots: SyncRoots::new(roots),
            rules: rules(),
            root: c(""),
            warnings: vec![],
        }
    }

    fn classify(&self, tree: &AggregatedTree) -> Classification {
        classify(
            &ClassifyInput {
                tree,
                root: &self.root,
                denylist: &self.denylist,
                sync_roots: &self.roots,
                sync_warnings: &self.warnings,
                rules: &self.rules,
                review: review(),
                now: NOW,
            },
            &CancelToken::new(),
            &AtomicU64::new(0),
        )
        .unwrap()
    }
}

/// Node at a `/`-separated path below the root.
fn find(t: &AggregatedTree, path: &str) -> NodeId {
    let mut cur = t.root();
    for part in path.split('/').filter(|p| !p.is_empty()) {
        cur = *t
            .children(cur, SizeMode::Allocated)
            .iter()
            .find(|&&c| t.table().name_bytes(c) == part.as_bytes())
            .unwrap_or_else(|| panic!("{path}: no {part}"));
    }
    cur
}

fn rule_id(c: &Classification, id: NodeId) -> Option<&str> {
    match c.reason(id) {
        Reason::Rule(i) => Some(c.rules()[i].id.as_str()),
        _ => None,
    }
}

/// The main fixture: every precedence layer appears at least once.
fn fixture() -> MockNode {
    dir(
        "",
        [
            dir(
                "Windows",
                [
                    dir("System32", [file("k.dll", 10)]),
                    dir("Temp", [file("t.tmp", 5)]),
                    file("MEMORY.DMP", 100),
                ],
            ),
            dir(
                "Users",
                [
                    dir(
                        "Me",
                        [
                            dir(
                                "AppData",
                                [dir(
                                    "Local",
                                    [dir(
                                        "App",
                                        [dir(
                                            "Cache",
                                            [file("c1", 10), dir("sub", [file("c2", 20)])],
                                        )],
                                    )],
                                )],
                            ),
                            dir(
                                "Dropbox",
                                [
                                    dir("node_modules", [file("a.js", 1)]),
                                    file("big.iso", 2 * GIB).times(old()),
                                ],
                            ),
                            dir(
                                "OneDrive",
                                [
                                    dir("node_modules", [file("b.js", 1)]),
                                    dir("$RECYCLE.BIN", [file("r", 1)]),
                                    dir("Legacy", [file("l", 1)]),
                                ],
                            ),
                            dir(
                                "Stray",
                                [
                                    online_only("ph", 4),
                                    file("pinned", 4).attrs(FileAttrs::PINNED),
                                    dir("cd", [file("inner", 3)]).attrs(FileAttrs::UNPINNED),
                                ],
                            ),
                            dir(
                                "proj",
                                [
                                    dir(
                                        "node_modules",
                                        [
                                            dir("x", [file("i.js", 3)]),
                                            file("cloudy.js", 2).reparse(ReparseTag::cloud(1)),
                                            file("huge.bin", 3 * GIB).times(old()),
                                        ],
                                    ),
                                    file("crash.dmp", 2 * GIB).times(old()),
                                    file("old.iso", 2 * GIB).times(old()),
                                    file("readme.txt", 1),
                                    dir("bigdir", []).allocated(2 * GIB).times(old()),
                                ],
                            ),
                        ],
                    ),
                    dir("Other", [file("x", 1)]),
                ],
            ),
        ],
    )
}

fn fixture_env() -> Env {
    Env::new(vec![
        sync_root("Users/Me/Dropbox", false),
        sync_root("Users/Me/OneDrive", true),
        sync_root("Users/Me/OneDrive/Legacy", false),
        sync_root("Users/Me/NotScanned", true),
    ])
}

#[test]
fn precedence_table() {
    let t = scan(fixture());
    let cls = fixture_env().classify(&t);
    let v = |p: &str| (cls.verdict(find(&t, p)), cls.reason(find(&t, p)));
    use Verdict as V;

    // 1. Denylist beats everything; exceptions only lift it for rules.
    assert_eq!(
        v("Windows/System32/k.dll"),
        (V::Keep, Reason::Denied(DenyReason::SystemRoot))
    );
    assert_eq!(
        v("Windows/Temp"),
        (V::Keep, Reason::Denied(DenyReason::SystemRoot))
    );
    assert_eq!(v("Windows/Temp/t.tmp").0, V::SafeToDelete);
    assert_eq!(
        rule_id(&cls, find(&t, "Windows/Temp/t.tmp")),
        Some("t.wintemp")
    );
    assert_eq!(v("Windows/MEMORY.DMP").0, V::Review);
    assert_eq!(
        rule_id(&cls, find(&t, "Windows/MEMORY.DMP")),
        Some("t.dump")
    );
    assert_eq!(
        v("Users/Other/x"),
        (V::Keep, Reason::Denied(DenyReason::OtherUserProfile))
    );
    // Denylist beats a registered sync folder.
    assert_eq!(
        v("Users/Me/OneDrive/$RECYCLE.BIN/r"),
        (V::Keep, Reason::Denied(DenyReason::RecycleBin))
    );

    // 2. Unregistered sync folder beats rules and the review condition.
    let dropbox = Reason::UnregisteredSyncFolder(Some(0));
    assert_eq!(v("Users/Me/Dropbox"), (V::Keep, dropbox));
    assert_eq!(v("Users/Me/Dropbox/node_modules/a.js"), (V::Keep, dropbox));
    assert_eq!(v("Users/Me/Dropbox/big.iso"), (V::Keep, dropbox));
    // ... and an unregistered folder nested in a registered one wins.
    assert_eq!(
        v("Users/Me/OneDrive/Legacy/l"),
        (V::Keep, Reason::UnregisteredSyncFolder(Some(2)))
    );

    // 3. Registered sync root: by cloud state, never a rule (b.js is no placeholder).
    assert_eq!(
        v("Users/Me/OneDrive/node_modules/b.js"),
        (
            V::Keep,
            Reason::CloudFile {
                root: Some(1),
                reason: CloudReason::Unknown
            }
        )
    );
    assert_eq!(
        v("Users/Me/OneDrive/node_modules"),
        (V::Keep, Reason::SyncFolder(Some(1)))
    );
    // Cloud markers outside detected sync folders.
    for p in [
        "Users/Me/Stray/ph",
        "Users/Me/Stray/pinned",
        "Users/Me/Stray/cd",
        "Users/Me/Stray/cd/inner",
        "Users/Me/proj/node_modules/cloudy.js",
    ] {
        assert_eq!(v(p), (V::Keep, Reason::CloudPlaceholder), "{p}");
    }

    // 4. Rules beat the review condition.
    assert_eq!(v("Users/Me/AppData/Local/App/Cache/c1").0, V::SafeToDelete);
    assert_eq!(
        rule_id(&cls, find(&t, "Users/Me/AppData/Local/App/Cache/sub/c2")),
        Some("t.cache")
    );
    assert_eq!(v("Users/Me/proj/node_modules/x/i.js").0, V::SafeToDelete);
    assert_eq!(v("Users/Me/proj/node_modules/huge.bin").0, V::SafeToDelete);
    assert_eq!(v("Users/Me/proj/crash.dmp").0, V::Review);
    assert_eq!(
        rule_id(&cls, find(&t, "Users/Me/proj/crash.dmp")),
        Some("t.dump")
    );

    // 5. Review condition; directories never get it.
    assert_eq!(
        v("Users/Me/proj/old.iso"),
        (V::Review, Reason::ReviewCondition)
    );
    assert_eq!(v("Users/Me/proj/bigdir"), (V::Unclassified, Reason::None));

    // 6. Unclassified.
    assert_eq!(
        v("Users/Me/proj/readme.txt"),
        (V::Unclassified, Reason::None)
    );
    assert_eq!(v("Users/Me/proj"), (V::Unclassified, Reason::None));

    // Profile folders as entries; the root.
    assert_eq!(
        v("Users/Me"),
        (V::Keep, Reason::Denied(DenyReason::ProfileFolder))
    );
    assert_eq!(cls.verdict(t.root()), V::Keep);

    // Every node got a code; sync roots found in the tree are recorded.
    assert_eq!(cls.len(), t.len());
    let found: Vec<_> = cls.sync_root_nodes().iter().map(|&(r, _)| r).collect();
    assert_eq!(found, [0, 1, 2]);
    assert_eq!(cls.disabled_rules(), 1);
}

#[test]
fn info_resolves_rules_and_roots() {
    let t = scan(fixture());
    let cls = fixture_env().classify(&t);
    let info = cls
        .info(find(&t, "Users/Me/AppData/Local/App/Cache/c1"))
        .unwrap();
    assert_eq!(info.verdict, Verdict::SafeToDelete);
    assert_eq!(
        info.reason,
        ReasonInfo::Rule {
            rule_id: "t.cache".into(),
            description_en: "App cache".into(),
            description_ja: Some("アプリのキャッシュ".into()),
        }
    );
    let info = cls.info(find(&t, "Users/Me/Dropbox/big.iso")).unwrap();
    assert_eq!(
        info.reason,
        ReasonInfo::UnregisteredSyncFolder {
            provider: Some("Dropbox".into()),
            name: Some("Dropbox".into()),
        }
    );
    let json = serde_json::to_value(&info).unwrap();
    assert_eq!(json["verdict"], "keep");
    assert_eq!(json["reason"]["kind"], "unregisteredSyncFolder");
    assert!(cls.info(NodeId(u32::MAX - 1)).is_none());
}

#[test]
fn review_condition_boundaries() {
    let cond = review();
    let m = |age_days: i64, extra_ticks: i64| NOW - age_days * DAY - extra_ticks;
    use super::classify::review_matches as r;
    assert!(r(&cond, GIB, m(365, 0), NOW), "both bounds inclusive");
    assert!(!r(&cond, GIB - 1, m(365, 0), NOW), "one byte too small");
    assert!(!r(&cond, GIB, m(365, -1), NOW), "one tick too new");
    assert!(r(&cond, GIB, m(10_000, 0), NOW));
    assert!(!r(&cond, GIB, 0, NOW), "unknown time");
    assert!(!r(&cond, GIB, NOW + DAY, NOW), "future time");
    let zero = ReviewCondition {
        min_age_days: 0,
        min_size_bytes: 0,
    };
    assert!(r(&zero, 0, NOW, NOW));

    // The allocated size counts, not the logical size.
    let t = scan(dir(
        "",
        [dir(
            "data",
            [
                file("sparse.vhdx", 10 * GIB)
                    .allocated(GIB - 1)
                    .times(old()),
                file("dense.vhdx", GIB - 1).allocated(GIB).times(old()),
            ],
        )],
    ));
    let cls = Env::new(vec![]).classify(&t);
    assert_eq!(
        cls.verdict(find(&t, "data/sparse.vhdx")),
        Verdict::Unclassified
    );
    assert_eq!(cls.verdict(find(&t, "data/dense.vhdx")), Verdict::Review);
}

#[test]
fn sync_folder_subtree_is_keep_everywhere() {
    let t = scan(dir(
        "",
        [dir(
            "Users",
            [dir(
                "Me",
                [dir(
                    "OneDrive",
                    [dir(
                        "a",
                        [dir(
                            "node_modules",
                            [file("x.js", 1), file("big", 5 * GIB).times(old())],
                        )],
                    )],
                )],
            )],
        )],
    ));
    let cls = Env::new(vec![sync_root("Users/Me/OneDrive", true)]).classify(&t);
    let root = find(&t, "Users/Me/OneDrive");
    let mut stack = vec![root];
    let mut n = 0;
    while let Some(id) = stack.pop() {
        assert_eq!(cls.verdict(id), Verdict::Keep);
        assert!(matches!(
            cls.reason(id),
            Reason::SyncFolder(Some(0))
                | Reason::CloudFile {
                    root: Some(0),
                    reason: CloudReason::Unknown
                }
        ));
        stack.extend_from_slice(t.children(id, SizeMode::Allocated));
        n += 1;
    }
    assert_eq!(n, 5);
}

#[test]
fn scan_root_inside_a_sync_folder() {
    let t = scan(dir("", [dir("node_modules", [file("x.js", 1)])]));
    let mut env = Env::new(vec![sync_root("Users/Me/Dropbox", false)]);
    env.root = c("Users/Me/Dropbox/project");
    let cls = env.classify(&t);
    let x = find(&t, "node_modules/x.js");
    assert_eq!(cls.reason(x), Reason::UnregisteredSyncFolder(Some(0)));
    assert_eq!(cls.sync_root_nodes(), &[(0, t.root())]);
}

#[test]
fn unresolvable_scan_root_denies_everything() {
    let t = scan(fixture());
    let mut env = fixture_env();
    env.root = CanonicalPath::new("unknown", "");
    let cls = env.classify(&t);
    for i in 0..t.len() {
        assert_eq!(
            cls.reason(NodeId(i as u32)),
            Reason::Denied(DenyReason::UnknownVolume)
        );
    }
}

#[test]
fn cloud_markers_without_any_detected_root() {
    let t = scan(dir(
        "",
        [dir(
            "Data",
            [
                dir("node_modules", [file("p.js", 1).attrs(FileAttrs::PINNED)]),
                unexpanded("CloudDir"),
                file("tagged", 1).reparse(ReparseTag::cloud(0xF)),
                file("plain", 1),
                file("offline", 1).attrs(FileAttrs::OFFLINE),
            ],
        )],
    ));
    let cls = Env::new(vec![]).classify(&t);
    for p in ["Data/node_modules/p.js", "Data/CloudDir", "Data/tagged"] {
        assert_eq!(cls.reason(find(&t, p)), Reason::CloudPlaceholder, "{p}");
    }
    assert_eq!(cls.verdict(find(&t, "Data/plain")), Verdict::Unclassified);
    // `OFFLINE` is not a cloud marker.
    assert_eq!(cls.verdict(find(&t, "Data/offline")), Verdict::Unclassified);
}

#[test]
fn hardlink_denied_if_any_name_is_denied() {
    let t = scan(dir(
        "",
        [
            dir("Windows", [dir("WinSxS", [hardlink("a.dll", 7, 100)])]),
            dir("Data", [hardlink("a.dll", 7, 100)]),
        ],
    ));
    assert!(t.hardlinks_merged());
    let cls = Env::new(vec![]).classify(&t);
    let data = find(&t, "Data/a.dll");
    let sxs = find(&t, "Windows/WinSxS/a.dll");
    // `Data/a.dll` is the owner (smaller path) and allowed on its own; its other name is not.
    assert!(!t.table().flags(data).contains(NodeFlags::LINK_EXTRA));
    assert_eq!(cls.reason(data), Reason::Denied(DenyReason::SystemRoot));
    assert_eq!(cls.reason(sxs), Reason::Denied(DenyReason::SystemRoot));
}

#[test]
fn hardlink_rule_needs_every_name() {
    let t = scan(dir(
        "",
        [
            dir("a", [dir("node_modules", [hardlink("x.js", 1, 10)])]),
            dir("b", [dir("node_modules", [hardlink("x.js", 1, 10)])]),
            dir("c", [dir("node_modules", [hardlink("y.js", 2, 10)])]),
            dir("d", [hardlink("y.js", 2, 10)]),
        ],
    ));
    let cls = Env::new(vec![]).classify(&t);
    for p in ["a/node_modules/x.js", "b/node_modules/x.js"] {
        assert_eq!(rule_id(&cls, find(&t, p)), Some("t.nm"), "{p}");
    }
    for p in ["c/node_modules/y.js", "d/y.js"] {
        assert_eq!(cls.verdict(find(&t, p)), Verdict::Unclassified, "{p}");
    }
}

#[test]
fn folder_only_synthetic_nodes_are_not_actionable() {
    let tree = dir(
        "",
        [
            dir("Data", [file("a", 1), file("b", 2), file("c", 3)]),
            dir(
                "Users",
                [dir("Me", [dir("Dropbox", [file("d", 4), file("e", 5)])])],
            ),
            dir("Windows", [file("w1", 1), file("w2", 1)]),
        ],
    );
    let t = scan_limited(tree, 4);
    assert!(t.is_folder_only());
    let cls = Env::new(vec![sync_root("Users/Me/Dropbox", false)]).classify(&t);
    assert!(cls.is_folder_only());
    let mut synthetic = 0;
    for i in 0..t.len() {
        let id = NodeId(i as u32);
        if !t.table().flags(id).contains(NodeFlags::FOLDED_FILES) {
            continue;
        }
        synthetic += 1;
        let parent = t.table().display_name(t.table().parent(id)).into_owned();
        let expected = match parent.as_str() {
            "Data" => Reason::NotIndividuallyScanned,
            "Dropbox" => Reason::UnregisteredSyncFolder(Some(0)),
            "Windows" => Reason::Denied(DenyReason::SystemRoot),
            other => panic!("unexpected folded row in {other}"),
        };
        assert_eq!(cls.reason(id), expected);
        assert_eq!(cls.verdict(id), Verdict::Keep);
    }
    assert_eq!(synthetic, 3);
    let s = summarize(&t, &cls);
    assert!(s.folder_only);
    assert_eq!(s.keep.not_individually_scanned.files, 3);
    assert_eq!(s.keep.unregistered_sync_folder.files, 2);
    assert_eq!(s.totals[3].tally.files, 7);
}

#[test]
fn summary_counts_files_once() {
    let t = scan(fixture());
    let env = fixture_env();
    let cls = env.classify(&t);
    let s = summarize(&t, &cls);
    let get = |v: Verdict| s.totals.iter().find(|x| x.verdict == v).unwrap().tally;
    assert_eq!(s.totals.len(), 5);
    // SafeToDelete: t.tmp 5, c1 10, c2 20, i.js 3, huge.bin 3 GiB.
    let safe = get(Verdict::SafeToDelete);
    assert_eq!(safe.files, 5);
    assert_eq!(safe.logical, 38 + 3 * GIB);
    // Review: MEMORY.DMP and crash.dmp by rule, old.iso by condition.
    assert_eq!(get(Verdict::Review).files, 3);
    assert_eq!(s.review_condition.files, 1);
    assert_eq!(s.review_condition.allocated, 2 * GIB);
    assert_eq!(get(Verdict::OnlineOnlyCandidate).files, 0);
    // Unclassified: readme.txt.
    assert_eq!(get(Verdict::Unclassified).files, 1);
    let total_files: u64 = s.totals.iter().map(|x| x.tally.files).sum();
    assert_eq!(
        u64::from(t.stats(t.root()).unwrap().file_count),
        total_files
    );
    // Keep breakdown.
    assert_eq!(s.keep.denied.files, 3); // k.dll, x, r
    assert_eq!(s.keep.unregistered_sync_folder.files, 3); // a.js, big.iso, l
    assert_eq!(s.keep.sync_folder.files, 0);
    assert_eq!(s.keep.cloud_unknown.files, 1); // b.js
    assert_eq!(s.sync_roots[1].cloud.unknown.files, 1);
    assert!(s.sync_roots[1].online_only_supported);
    assert_eq!(
        s.sync_roots[0].advice,
        crate::cloud::SyncAdvice::DropboxLegacy
    );
    assert_eq!(s.keep.cloud_placeholder.files, 4);
    // Sync roots: found ones carry the folder totals; the unscanned one is zero.
    assert_eq!(s.sync_roots.len(), 4);
    assert!(s.sync_roots[0].found_in_scan);
    assert_eq!(s.sync_roots[0].tally.files, 2);
    assert_eq!(s.sync_roots[0].tally.logical, 2 * GIB + 1);
    assert!(!s.sync_roots[3].found_in_scan);
    assert_eq!(s.sync_roots[3].tally, SizeTally::default());
    assert_eq!(s.disabled_rules, 1);
    let json = serde_json::to_value(&s).unwrap();
    assert_eq!(json["totals"][1]["verdict"], "safeToDelete");
    assert!(json["keep"]["unregisteredSyncFolder"]["files"].is_number());
}

#[test]
fn rule_groups_by_folder_with_hardlinks() {
    let t = scan(dir(
        "",
        [dir(
            "Users",
            [dir(
                "Me",
                [
                    dir(
                        "p1",
                        [dir(
                            "node_modules",
                            [
                                dir("x", [hardlink("i.js", 5, 100), file("j.js", 10)]),
                                file("top.js", 1),
                            ],
                        )],
                    ),
                    dir(
                        "p2",
                        [dir("node_modules", [dir("y", [hardlink("i.js", 5, 100)])])],
                    ),
                    dir("dumps", [file("a.dmp", 7), file("b.dmp", 8)]),
                ],
            )],
        )],
    ));
    let cls = Env::new(vec![]).classify(&t);
    let g = rule_groups(&t, &cls);
    let ids: Vec<_> = g.groups().iter().map(|x| x.rule_id.as_str()).collect();
    assert_eq!(ids, ["t.nm", "t.dump"]);
    let nm = &g.groups()[0];
    // The hardlinked i.js counts once (its owner), with its size once.
    assert_eq!(nm.tally.files, 3);
    assert_eq!(nm.tally.logical, 111);
    assert_eq!(nm.verdict, Verdict::SafeToDelete);
    assert_eq!(nm.folder_count, 1);
    let folders = g.folders("t.nm").unwrap();
    // Grouped at the `node_modules` folder holding the owner (p1, the smaller path).
    assert_eq!(folders[0].folder, find(&t, "Users/Me/p1/node_modules"));
    assert_eq!(folders[0].tally.files, 3);
    let dump = g.folders("t.dump").unwrap();
    assert_eq!(dump.len(), 1);
    assert_eq!(dump[0].folder, find(&t, "Users/Me/dumps"));
    assert_eq!(dump[0].tally.logical, 15);
    assert!(g.folders("nope").is_none());
    // Link-extra rows carry the owner's verdict.
    assert_eq!(
        cls.verdict(find(&t, "Users/Me/p2/node_modules/y/i.js")),
        Verdict::SafeToDelete
    );
}

#[test]
fn cancellation_and_progress() {
    let t = scan(fixture());
    let env = fixture_env();
    let input = ClassifyInput {
        tree: &t,
        root: &env.root,
        denylist: &env.denylist,
        sync_roots: &env.roots,
        sync_warnings: &env.warnings,
        rules: &env.rules,
        review: review(),
        now: NOW,
    };
    let cancel = CancelToken::new();
    cancel.cancel();
    assert_eq!(
        classify(&input, &cancel, &AtomicU64::new(0)).unwrap_err(),
        ClassifyError::Cancelled
    );
    let progress = AtomicU64::new(0);
    classify(&input, &CancelToken::new(), &progress).unwrap();
    assert!(progress.into_inner() as usize <= t.len());
}

#[test]
fn parallel_split_matches_paths() {
    // Enough nodes to split into tasks: every verdict must equal the per-path decision.
    let mut dirs = Vec::new();
    for i in 0..60 {
        let files: Vec<_> = (0..120)
            .map(|j| file(format!("f{j}.dmp").as_str(), 1))
            .collect();
        let name = if i % 3 == 0 {
            "node_modules".to_owned()
        } else {
            format!("d{i}")
        };
        dirs.push(dir(format!("p{i}").as_str(), [dir(name.as_str(), files)]));
    }
    let t = scan(dir(
        "",
        [
            dir("Users", [dir("Me", dirs)]),
            dir("Windows", [file("w", 1)]),
        ],
    ));
    assert!(t.len() > 7000);
    let env = Env::new(vec![]);
    let cls = env.classify(&t);
    for i in 0..t.len() {
        let id = NodeId(i as u32);
        let path = crate::canon::node_path(t.table(), &env.root, id);
        let expected = match env.denylist.decide(&path) {
            crate::denylist::DenyDecision::Denied(r) => Some(Reason::Denied(r)),
            _ => None,
        };
        let got = cls.reason(id);
        match expected {
            Some(r) => assert_eq!(got, r, "{path:?}"),
            None => {
                let rule = env.rules.classify_index(&path);
                assert_eq!(got, rule.map_or(Reason::None, Reason::Rule), "{path:?}");
            }
        }
    }
}

/// Synthetic tree of about `dirs * files` nodes on the `C` volume: a third under
/// `Windows`, the rest in the profile with some `node_modules`.
fn synthetic(top: usize, dirs: usize, files: usize) -> AggregatedTree {
    use crate::model::{NewNode, NodeTable, OptionalColumns};
    use crate::scan::{ScanOutcome, ScanTree};
    let mut table = NodeTable::with_capacity(
        OptionalColumns::default(),
        top * dirs * (files + 1) + 16,
        top * dirs * files * 12,
    );
    let add = |t: &mut NodeTable, parent: NodeId, name: &str, is_dir: bool, size: u64| {
        let name = t.names_mut().push_str(name).unwrap();
        t.push(NewNode {
            parent,
            name,
            logical: size,
            allocated: size,
            flags: if is_dir {
                NodeFlags::IS_DIR
            } else {
                NodeFlags::NONE
            },
            times: old(),
            ..NewNode::default()
        })
        .unwrap()
    };
    let root = add(&mut table, NodeId::NONE, "", true, 0);
    let win = add(&mut table, root, "Windows", true, 0);
    let users = add(&mut table, root, "Users", true, 0);
    let me = add(&mut table, users, "Me", true, 0);
    for ti in 0..top {
        let parent = if ti % 3 == 0 { win } else { me };
        let tdir = add(&mut table, parent, &format!("top{ti:04}"), true, 0);
        for di in 0..dirs {
            let name = if di % 7 == 0 {
                "node_modules".to_owned()
            } else {
                format!("dir{di:04}")
            };
            let d = add(&mut table, tdir, &name, true, 0);
            for fi in 0..files {
                add(&mut table, d, &format!("file{fi:05}.dat"), false, 4096);
            }
        }
    }
    table.shrink_to_fit();
    aggregate(ScanTree {
        volume: mock_volume(false),
        table,
        root,
        outcome: ScanOutcome::default(),
    })
}

#[test]
#[ignore = "perf: cargo test -p ods-core --release perf_classify -- --ignored --nocapture"]
fn perf_classify_2m() {
    let t = synthetic(200, 100, 100);
    let n = t.len();
    let env = Env::new(vec![sync_root("Users/Me/top0001", true)]);
    let start = std::time::Instant::now();
    let cls = env.classify(&t);
    let classify_time = start.elapsed();
    let start = std::time::Instant::now();
    let s = summarize(&t, &cls);
    let g = rule_groups(&t, &cls);
    let agg_time = start.elapsed();
    let extra = cls.heap_bytes() + g.heap_bytes();
    println!(
        "perf_classify: {n} nodes, classify {:?} ({:.0} ns/node), summary+groups {:?}, \
         {:.2} extra B/node ({} threads)",
        classify_time,
        classify_time.as_nanos() as f64 / n as f64,
        agg_time,
        extra as f64 / n as f64,
        rayon::current_num_threads()
    );
    let tally = |v: Verdict| {
        s.totals
            .iter()
            .find(|x| x.verdict == v)
            .unwrap()
            .tally
            .files
    };
    println!(
        "  keep {} safe {} review {} unclassified {}; rule groups {}",
        tally(Verdict::Keep),
        tally(Verdict::SafeToDelete),
        tally(Verdict::Review),
        tally(Verdict::Unclassified),
        g.groups().len()
    );
    assert!(tally(Verdict::Keep) > 0 && tally(Verdict::SafeToDelete) > 0);
}

/// Fully local, in-sync placeholder (`IO_REPARSE_TAG_CLOUD_6`).
fn local(name: &str, size: u64) -> MockNode {
    file(name, size).reparse(ReparseTag::cloud(6))
}

fn used(days_ago: i64) -> Times {
    Times {
        created: NOW - 2000 * DAY,
        modified: NOW - days_ago * DAY,
        accessed: 0,
    }
}

fn provider_root(rel: &str, provider: &str) -> SyncRoot {
    SyncRoot {
        provider: provider.into(),
        display_name: provider.into(),
        ..sync_root(rel, true)
    }
}

#[test]
fn cloud_states_in_registered_roots() {
    let pin = FileAttrs::PINNED;
    let both = FileAttrs::PINNED | FileAttrs::UNPINNED;
    let t = scan(dir(
        "",
        [dir(
            "Users",
            [dir(
                "Me",
                [
                    dir(
                        "OneDrive",
                        [
                            local("old.mp4", 3 * GIB).times(used(400)),
                            local("mid.doc", 100).times(used(100)),
                            local("new.doc", 10).times(used(1)),
                            local("never", 7),
                            local("unpinned", 5).attrs(FileAttrs::UNPINNED),
                            local("pinned", 50).attrs(pin),
                            local("excluded", 9).attrs(both),
                            file("desktop.ini", 1).attrs(both),
                            file("ph", 20).reparse(ReparseTag::cloud(2)),
                            online_only("cloud", 1000),
                            file("plain", 4),
                            file("partial", 8).reparse(ReparseTag::cloud(4)),
                            dir(
                                "node_modules",
                                [local("x.js", 2), dir("$RECYCLE.BIN", [local("r", 1)])],
                            ),
                            dir("sub", [local("y", 3)]).reparse(ReparseTag::cloud(6)),
                            hardlink("hl", 9, 11).reparse(ReparseTag::cloud(6)),
                        ],
                    ),
                    dir(
                        "Other",
                        [hardlink("hl", 9, 11).reparse(ReparseTag::cloud(6))],
                    ),
                    dir("Box", [local("b", 30), local("bp", 3).attrs(pin)]),
                    dir("Dropbox", [local("d", 40)]),
                ],
            )],
        )],
    ));
    let env = Env::new(vec![
        sync_root("Users/Me/OneDrive", true),
        provider_root("Users/Me/Box", "Box"),
        provider_root("Users/Me/Dropbox", "Dropbox"),
    ]);
    let cls = env.classify(&t);
    let v = |p: &str| (cls.verdict(find(&t, p)), cls.reason(find(&t, p)));
    let cf = |root: u16, reason: CloudReason| Reason::CloudFile {
        root: Some(root),
        reason,
    };
    use CloudReason as R;
    use Verdict as V;
    let cand = (V::OnlineOnlyCandidate, cf(0, R::Candidate));
    for p in [
        "old.mp4",
        "mid.doc",
        "new.doc",
        "never",
        "unpinned",
        "node_modules/x.js",
        "sub/y",
    ] {
        assert_eq!(v(&format!("Users/Me/OneDrive/{p}")), cand, "{p}");
    }
    let keep = |p: &str, r: R| {
        assert_eq!(
            v(&format!("Users/Me/OneDrive/{p}")),
            (V::Keep, cf(0, r)),
            "{p}"
        );
    };
    keep("pinned", R::Pinned);
    keep("excluded", R::Excluded);
    keep("desktop.ini", R::Excluded);
    keep("ph", R::NotInSync);
    keep("cloud", R::OnlineOnly);
    keep("plain", R::Unknown);
    keep("partial", R::Unknown);
    // Hardlinked: never a candidate.
    assert_eq!(v("Users/Me/OneDrive/hl").0, V::Keep);
    assert_ne!(v("Users/Me/Other/hl").0, V::OnlineOnlyCandidate);
    // Denylist still wins; directories are plain sync-folder Keep; rules never apply.
    assert_eq!(
        v("Users/Me/OneDrive/node_modules/$RECYCLE.BIN/r"),
        (V::Keep, Reason::Denied(DenyReason::RecycleBin))
    );
    assert_eq!(
        v("Users/Me/OneDrive/sub"),
        (V::Keep, Reason::SyncFolder(Some(0)))
    );
    // Unknown provider: local in-sync files are kept, other states as usual.
    assert_eq!(
        v("Users/Me/Box/b"),
        (V::Keep, cf(1, R::ProviderNotSupported))
    );
    assert_eq!(v("Users/Me/Box/bp"), (V::Keep, cf(1, R::Pinned)));
    // Dropbox registered with Cloud Files is supported.
    assert_eq!(
        v("Users/Me/Dropbox/d"),
        (V::OnlineOnlyCandidate, cf(2, R::Candidate))
    );

    let info = cls.info(find(&t, "Users/Me/OneDrive/pinned")).unwrap();
    let json = serde_json::to_value(&info).unwrap();
    assert_eq!(json["verdict"], "keep");
    assert_eq!(json["reason"]["kind"], "cloudFile");
    assert_eq!(json["reason"]["state"], "pinned");
    assert_eq!(json["reason"]["provider"], "OneDrive");

    let s = summarize(&t, &cls);
    let od = &s.sync_roots[0].cloud;
    assert_eq!(od.candidates.files, 7);
    assert_eq!(od.candidates.allocated, 3 * GIB + 100 + 10 + 7 + 5 + 2 + 3);
    let age = od.candidates_by_age;
    assert_eq!(age.over_one_year.allocated, 3 * GIB);
    assert_eq!(age.over_90_days.allocated, 100);
    assert_eq!(age.recent.files, 1);
    assert_eq!(age.unknown.files, 4);
    assert_eq!(od.pinned.allocated, 50);
    assert_eq!(od.excluded.files, 2);
    assert_eq!(od.not_in_sync.files, 1);
    assert_eq!(od.online_only.files, 1);
    assert_eq!(od.online_only.allocated, 0);
    assert_eq!(od.unknown.files, 3); // plain, partial, hl
    assert!(s.sync_roots[0].online_only_supported);
    assert_eq!(s.sync_roots[1].cloud.provider_not_supported.allocated, 30);
    assert!(!s.sync_roots[1].online_only_supported);
    assert_eq!(
        s.sync_roots[1].advice,
        crate::cloud::SyncAdvice::UseServiceSettings
    );
    let get = |v: Verdict| s.totals.iter().find(|x| x.verdict == v).unwrap().tally;
    assert_eq!(get(Verdict::OnlineOnlyCandidate).files, 8);
    assert_eq!(get(Verdict::SafeToDelete).files, 0);
    assert_eq!(s.keep.cloud_pinned.files, 2);
    assert_eq!(s.keep.cloud_online_only.files, 1);
    assert_eq!(s.keep.cloud_provider_not_supported.files, 1);
    let json = serde_json::to_value(&s).unwrap();
    assert_eq!(json["syncRoots"][0]["service"], "oneDrive");
    assert_eq!(json["syncRoots"][0]["advice"], "onlineOnlyHere");
    assert!(json["syncRoots"][0]["cloud"]["candidatesByAge"]["over90Days"].is_object());
}

#[test]
fn unregistered_and_unexposed_files_are_never_candidates() {
    // An unregistered folder keeps even perfect placeholders; outside any root they are
    // cloud-marker Keep.
    let t = scan(dir(
        "",
        [
            dir("Legacy", [local("a", 5)]),
            dir("Stray", [local("b", 5)]),
        ],
    ));
    let cls = Env::new(vec![sync_root("Legacy", false)]).classify(&t);
    assert_eq!(
        cls.reason(find(&t, "Legacy/a")),
        Reason::UnregisteredSyncFolder(Some(0))
    );
    assert_eq!(cls.reason(find(&t, "Stray/b")), Reason::CloudPlaceholder);
}
