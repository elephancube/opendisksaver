use std::collections::{BTreeMap, BTreeSet};

use proptest::prelude::*;
use proptest::sample::Index;

use super::*;
use crate::attrs::ReparseTag;
use crate::model::{FsId, NewNode, OptionalColumns};
use crate::scan::mock::*;
use crate::scan::{CancelToken, ScanProgress, ScanRoot, run_scan};

fn scan(scanner: &MockScanner) -> AggregatedTree {
    let t = run_scan(
        scanner,
        &ScanRoot::new("/"),
        &ScanProgress::new(),
        &CancelToken::new(),
    )
    .unwrap();
    aggregate(t)
}

fn agg(stable: bool, tree: MockNode) -> AggregatedTree {
    scan(&MockScanner::new(mock_volume(stable), tree))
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

fn names(t: &AggregatedTree, ids: &[NodeId]) -> Vec<String> {
    ids.iter()
        .map(|&i| t.table().display_name(i).into_owned())
        .collect()
}

fn root_stats(t: &AggregatedTree) -> DirStats {
    *t.stats(t.root()).unwrap()
}

fn is_link_extra(t: &AggregatedTree, id: NodeId) -> bool {
    t.table().flags(id).contains(NodeFlags::LINK_EXTRA)
}

#[test]
fn hardlink_owner_smallest_parent() {
    // Ids: root 0, b 1, a 2, b/x 3, a/z 4, a/y 5. Owner = smallest parent id = b.
    let t = agg(
        true,
        dir(
            "",
            [
                dir("b", [hardlink("x", 7, 100)]),
                dir("a", [hardlink("z", 7, 100), hardlink("y", 7, 100)]),
            ],
        ),
    );
    assert!(t.hardlinks_merged());
    let (x, y, z) = (find(&t, "b/x"), find(&t, "a/y"), find(&t, "a/z"));
    assert!(find(&t, "b") < find(&t, "a"));
    assert!(!is_link_extra(&t, x));
    assert!(is_link_extra(&t, y) && is_link_extra(&t, z));
    assert!(t.table().flags(x).contains(NodeFlags::HAS_EXTRA_NAMES));
    assert_eq!(t.link_owner(y), Some(x));
    assert_eq!(t.link_owner(z), Some(x));
    assert_eq!(t.link_owner(x), None);
    assert_eq!(t.table().names_of(x).count(), 3);

    let s = root_stats(&t);
    assert_eq!(
        (s.logical, s.allocated, s.file_count, s.dir_count),
        (100, 100, 1, 2)
    );
    assert_eq!(t.size(find(&t, "b"), SizeMode::Allocated), 100);
    assert_eq!(t.size(find(&t, "a"), SizeMode::Allocated), 0);
    assert_eq!(t.stats(find(&t, "a")).unwrap().file_count, 0);
    for mode in [SizeMode::Logical, SizeMode::Allocated] {
        assert_eq!(t.size(y, mode), 0);
        assert_eq!(t.size(z, mode), 0);
        assert_eq!(t.size(x, mode), 100);
    }
    // Link-extra rows stay visible.
    assert_eq!(
        names(&t, t.children(find(&t, "a"), SizeMode::Logical)),
        ["y", "z"]
    );
}

#[test]
fn hardlink_owner_same_parent_uses_name_bytes() {
    let t = agg(
        true,
        dir(
            "",
            [hardlink("b", 1, 10), hardlink("a", 1, 10), file("c", 1)],
        ),
    );
    let (a, b) = (find(&t, "a"), find(&t, "b"));
    assert!(b < a, "scan order puts b first");
    assert!(!is_link_extra(&t, a));
    assert!(is_link_extra(&t, b));
    assert_eq!(t.link_owner(b), Some(a));
    let s = root_stats(&t);
    assert_eq!((s.allocated, s.file_count), (11, 2));
    assert_eq!(
        names(&t, t.children(t.root(), SizeMode::Allocated)),
        ["a", "c", "b"]
    );
}

#[test]
fn unstable_volume_does_not_merge() {
    let tree = dir(
        "",
        [
            dir("a", [hardlink("x", 7, 100)]),
            dir("b", [hardlink("y", 7, 100)]),
        ],
    );
    // Unstable volume: no fs_id column at all.
    let t = agg(false, tree.clone());
    assert!(!t.hardlinks_merged());
    assert_eq!(
        (root_stats(&t).allocated, root_stats(&t).file_count),
        (200, 2)
    );
    assert!((0..t.len()).all(|i| !is_link_extra(&t, NodeId(i as u32))));

    // Unstable volume even with a forced fs_id column.
    let forced = OptionalColumns {
        fs_id: true,
        ..OptionalColumns::default()
    };
    let t = scan(&MockScanner::new(mock_volume(false), tree.clone()).columns(forced));
    assert!(!t.hardlinks_merged());
    assert_eq!(root_stats(&t).allocated, 200);

    // Stable volume but scanner without the fs_id column.
    let t = scan(&MockScanner::new(mock_volume(true), tree).columns(OptionalColumns::default()));
    assert!(!t.hardlinks_merged());
    assert_eq!(root_stats(&t).allocated, 200);
}

#[test]
fn unexpanded_and_not_followed_are_counted_with_zero_bytes() {
    let t = agg(
        true,
        dir(
            "",
            [
                unexpanded("u").allocated(4096),
                junction("j").allocated(4096),
                symlink_dir("s"),
                dir("d", [file("f", 5)]),
            ],
        ),
    );
    let s = root_stats(&t);
    assert_eq!(
        (s.allocated, s.logical, s.file_count, s.dir_count),
        (5, 5, 1, 4)
    );
    for p in ["u", "j", "s"] {
        let id = find(&t, p);
        assert_eq!(t.size(id, SizeMode::Allocated), 0, "{p}");
        assert_eq!(t.stats(id), Some(&DirStats::default()), "{p}");
        assert!(t.children(id, SizeMode::Logical).is_empty());
    }
    assert_eq!(t.child_count(t.root()), 4);
}

#[test]
fn cloud_and_online_only_bytes() {
    let t = agg(
        true,
        dir(
            "",
            [
                dir(
                    "cloud",
                    [
                        online_only("o", 1000),
                        file("h", 50).reparse(ReparseTag::cloud(3)),
                    ],
                ),
                file("p", 7),
            ],
        ),
    );
    let s = root_stats(&t);
    assert_eq!(s.logical, 1057);
    assert_eq!(s.allocated, 57);
    assert_eq!(s.cloud_bytes, 1050);
    assert_eq!(s.online_only_bytes, 1000);
    assert_eq!(s.file_count, 3);
    let c = t.stats(find(&t, "cloud")).unwrap();
    assert_eq!((c.cloud_bytes, c.online_only_bytes), (1050, 1000));
}

#[test]
fn children_sorted_per_size_mode() {
    let t = agg(
        true,
        dir(
            "",
            [
                file("c", 10).allocated(5),
                file("a", 10).allocated(100),
                file("b", 20).allocated(5),
                dir("e", []),
            ],
        ),
    );
    let r = t.root();
    assert_eq!(
        names(&t, t.children(r, SizeMode::Logical)),
        ["b", "a", "c", "e"]
    );
    assert_eq!(
        names(&t, t.children(r, SizeMode::Allocated)),
        ["a", "b", "c", "e"]
    );
    // Paging is slicing.
    assert_eq!(
        names(&t, &t.children(r, SizeMode::Logical)[1..3]),
        ["a", "c"]
    );
    assert!(t.children(find(&t, "a"), SizeMode::Logical).is_empty());
    assert_eq!(t.stats(find(&t, "a")), None);
}

#[test]
fn directory_own_size_is_included() {
    let t = agg(true, dir("", [dir("d", [file("f", 3)]).allocated(4096)]));
    assert_eq!(t.size(find(&t, "d"), SizeMode::Allocated), 4099);
    assert_eq!(root_stats(&t).allocated, 4099);
}

#[test]
fn size_mode_serde_is_camel_case() {
    assert_eq!(
        serde_json::to_string(&SizeMode::Logical).unwrap(),
        "\"logical\""
    );
    assert_eq!(
        serde_json::to_string(&SizeMode::Allocated).unwrap(),
        "\"allocated\""
    );
    let s = serde_json::to_value(DirStats::default()).unwrap();
    assert!(s.get("onlineOnlyBytes").is_some() && s.get("fileCount").is_some());
}

#[test]
fn aggregation_memory_per_node() {
    // 10 % directories, each holding 9 files.
    let n_dirs = 10_000u32;
    let mut table = NodeTable::new(OptionalColumns::default());
    let name = table.names_mut().push_str("x").unwrap();
    let root = table
        .push(NewNode {
            parent: NodeId::NONE,
            name,
            flags: NodeFlags::IS_DIR,
            ..NewNode::default()
        })
        .unwrap();
    for _ in 0..n_dirs {
        let d = table
            .push(NewNode {
                parent: root,
                name,
                flags: NodeFlags::IS_DIR,
                ..NewNode::default()
            })
            .unwrap();
        for s in 0..9 {
            table
                .push(NewNode {
                    parent: d,
                    name,
                    logical: s,
                    allocated: s,
                    ..NewNode::default()
                })
                .unwrap();
        }
    }
    let n = table.len();
    let t = aggregate(ScanTree {
        volume: mock_volume(true),
        table,
        root,
        outcome: ScanOutcome::default(),
    });
    let per_node = t.heap_bytes() as f64 / n as f64;
    assert!(per_node <= 24.0, "{per_node} B/node");
    assert_eq!(root_stats(&t).file_count, n_dirs * 9);
}

// ---------------------------------------------------------------------------------------------
// Property tests
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum Kind {
    Plain(u64, u64),
    Link(u8),
    Online(u64),
    Unexpanded,
    Junction,
}

fn link_sizes(id: u8) -> (u64, u64) {
    (u64::from(id) * 1000 + 3, u64::from(id) * 4096)
}

#[derive(Debug, Clone)]
struct Spec {
    /// `dir_parents[i]` is the parent (an index into dirs, root = 0) of dir `i + 1`.
    dir_parents: Vec<usize>,
    /// `(dir, name prefix, kind)`.
    items: Vec<(usize, u8, Kind)>,
}

fn kind() -> impl Strategy<Value = Kind> {
    prop_oneof![
        4 => (0..5000u64, 0..5000u64).prop_map(|(l, a)| Kind::Plain(l, a)),
        4 => (0..6u8).prop_map(Kind::Link),
        1 => (0..5000u64).prop_map(Kind::Online),
        1 => Just(Kind::Unexpanded),
        1 => Just(Kind::Junction),
    ]
}

fn spec() -> impl Strategy<Value = Spec> {
    (
        prop::collection::vec(any::<Index>(), 0..8),
        prop::collection::vec((any::<Index>(), 0..3u8, kind()), 0..40),
    )
        .prop_map(|(dps, items)| {
            let dir_parents: Vec<usize> = dps
                .iter()
                .enumerate()
                .map(|(i, x)| x.index(i + 1))
                .collect();
            let n_dirs = dir_parents.len() + 1;
            let items = items
                .into_iter()
                .map(|(d, p, k)| (d.index(n_dirs), p, k))
                .collect();
            Spec { dir_parents, items }
        })
}

impl Spec {
    fn build(&self, d: usize) -> MockNode {
        let mut children = Vec::new();
        for (i, &p) in self.dir_parents.iter().enumerate() {
            if p == d {
                children.push(self.build(i + 1));
            }
        }
        for (i, (dd, prefix, k)) in self.items.iter().enumerate() {
            if *dd != d {
                continue;
            }
            let name = format!("{}{i}", ['a', 'm', 'z'][*prefix as usize]);
            children.push(match *k {
                Kind::Plain(l, a) => file(name, l).allocated(a),
                Kind::Link(id) => {
                    let (l, a) = link_sizes(id);
                    hardlink(name, u128::from(id), l).allocated(a)
                }
                Kind::Online(l) => online_only(name, l),
                Kind::Unexpanded => unexpanded(name),
                Kind::Junction => junction(name),
            });
        }
        dir(
            if d == 0 {
                String::new()
            } else {
                format!("d{d}")
            },
            children,
        )
    }

    /// Expected root `(logical, allocated, files, dirs)`.
    fn expected(&self, merge: bool) -> (u64, u64, u32, u32) {
        let (mut l, mut a, mut files) = (0u64, 0u64, 0u32);
        let mut dirs = self.dir_parents.len() as u32;
        let mut seen = BTreeSet::new();
        for (_, _, k) in &self.items {
            match *k {
                Kind::Plain(x, y) => (l, a, files) = (l + x, a + y, files + 1),
                Kind::Online(x) => (l, files) = (l + x, files + 1),
                Kind::Link(id) => {
                    if !merge || seen.insert(id) {
                        let (x, y) = link_sizes(id);
                        (l, a, files) = (l + x, a + y, files + 1);
                    }
                }
                Kind::Unexpanded | Kind::Junction => dirs += 1,
            }
        }
        (l, a, files, dirs)
    }
}

fn check_invariants(t: &AggregatedTree) {
    let tab = t.table();
    let n = t.len();
    // Children: every non-root node appears exactly once under its parent, sorted.
    let mut total_children = 0;
    for i in 0..n {
        let id = NodeId(i as u32);
        for mode in [SizeMode::Logical, SizeMode::Allocated] {
            let ch = t.children(id, mode);
            assert!(ch.iter().all(|&c| tab.parent(c) == id));
            for w in ch.windows(2) {
                let (x, y) = (w[0], w[1]);
                let key = |c: NodeId| (std::cmp::Reverse(t.size(c, mode)), tab.name_bytes(c), c);
                assert!(key(x) < key(y), "unsorted children of {id:?}");
            }
            // Directory totals equal the sum of what the children contribute (mock dirs are 0 B).
            if let Some(s) = t.stats(id) {
                let sum: u64 = ch.iter().map(|&c| t.size(c, mode)).sum();
                assert_eq!(s.size(mode), sum);
            }
        }
        total_children += t.child_count(id);
        if is_link_extra(t, id) {
            assert_eq!(t.size(id, SizeMode::Logical), 0);
            assert_eq!(t.size(id, SizeMode::Allocated), 0);
            assert!(t.link_owner(id).is_some());
        }
    }
    assert_eq!(total_children, n - 1);

    // Ownership: exactly one owner per fs_id group, the smallest (parent, name).
    let mut groups: BTreeMap<FsId, Vec<NodeId>> = BTreeMap::new();
    for i in 0..n {
        let id = NodeId(i as u32);
        if let Some(f) = tab.fs_id(id) {
            groups.entry(f).or_default().push(id);
        }
    }
    for g in groups.values() {
        if !t.hardlinks_merged() {
            assert!(g.iter().all(|&id| !is_link_extra(t, id)));
            continue;
        }
        let owners: Vec<_> = g
            .iter()
            .copied()
            .filter(|&id| !is_link_extra(t, id))
            .collect();
        assert_eq!(owners.len(), 1);
        let expect = *g
            .iter()
            .min_by_key(|&&id| (tab.parent(id), tab.name_bytes(id)))
            .unwrap();
        assert_eq!(owners[0], expect);
        assert_eq!(tab.names_of(expect).count(), g.len());
        for &id in g.iter().filter(|&&id| id != expect) {
            assert_eq!(t.link_owner(id), Some(expect));
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    #[test]
    fn aggregate_random_trees(
        spec in spec(),
        stable in any::<bool>(),
        reverse in any::<bool>(),
        threads in 1..4usize,
    ) {
        let order = if reverse { EmitOrder::Reverse } else { EmitOrder::DepthFirst };
        let scanner = MockScanner::new(mock_volume(stable), spec.build(0))
            .order(order)
            .threads(threads);
        let t = scan(&scanner);
        prop_assert_eq!(t.hardlinks_merged(), stable);
        let s = root_stats(&t);
        let (l, a, files, dirs) = spec.expected(stable);
        prop_assert_eq!((s.logical, s.allocated, s.file_count, s.dir_count), (l, a, files, dirs));
        check_invariants(&t);
    }
}
