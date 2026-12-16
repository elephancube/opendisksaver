use super::*;
use crate::aggregate::aggregate;
use crate::scan::mock::*;
use crate::scan::{CancelToken, ScanProgress, ScanRoot, run_scan};

fn agg(stable: bool, tree: MockNode) -> AggregatedTree {
    let s = MockScanner::new(mock_volume(stable), tree);
    aggregate(
        run_scan(
            &s,
            &ScanRoot::new("/"),
            &ScanProgress::new(),
            &CancelToken::new(),
        )
        .unwrap(),
    )
}

fn flat(n: u64) -> AggregatedTree {
    agg(
        false,
        dir("C:\\", (0..n).map(|i| file(format!("f{i:04}"), i + 1))),
    )
}

fn names(p: &Page<NodeRow>) -> Vec<&str> {
    p.items.iter().map(|r| r.name.as_str()).collect()
}

const R: NodeId = NodeId(0);
const L: SizeMode = SizeMode::Logical;

#[test]
fn page_boundaries() {
    let t = flat(10);
    let p = children(&t, R, L, SortKey::SizeDesc, 0, 3).unwrap();
    assert_eq!(names(&p), ["f0009", "f0008", "f0007"]);
    assert_eq!((p.total, p.offset), (10, 0));
    let p = children(&t, R, L, SortKey::SizeDesc, 8, 5).unwrap();
    assert_eq!(names(&p), ["f0001", "f0000"]);
    let p = children(&t, R, L, SortKey::SizeDesc, 10, 5).unwrap();
    assert!(p.items.is_empty() && p.total == 10);
    let p = children(&t, R, L, SortKey::SizeDesc, u32::MAX, u32::MAX).unwrap();
    assert!(p.items.is_empty());
    let p = children(&t, R, L, SortKey::SizeDesc, 0, 0).unwrap();
    assert!(p.items.is_empty() && p.total == 10);
}

#[test]
fn limit_is_clamped() {
    let t = flat(1200);
    let p = children(&t, R, L, SortKey::SizeDesc, 0, 100_000).unwrap();
    assert_eq!(p.items.len(), MAX_PAGE as usize);
    assert_eq!(p.total, 1200);
    let p = children(&t, R, L, SortKey::NameAsc, 1000, 100_000).unwrap();
    assert_eq!(p.items.len(), 200);
}

#[test]
fn size_asc_is_reverse_and_paged() {
    let t = flat(10);
    let p = children(&t, R, L, SortKey::SizeAsc, 1, 3).unwrap();
    assert_eq!(names(&p), ["f0001", "f0002", "f0003"]);
}

#[test]
fn sort_ties_are_stable() {
    let t = agg(false, dir("", ["b", "a", "d", "c"].map(|n| file(n, 5))));
    for _ in 0..3 {
        let p = children(&t, R, L, SortKey::SizeDesc, 0, 10).unwrap();
        assert_eq!(names(&p), ["a", "b", "c", "d"]);
        let p = children(&t, R, L, SortKey::SizeAsc, 0, 10).unwrap();
        assert_eq!(names(&p), ["d", "c", "b", "a"]);
    }
}

#[test]
fn name_sort_non_ascii() {
    let t = agg(
        false,
        dir("", ["b", "Z", "あ", "Äb", "a", "ア"].map(|n| file(n, 1))),
    );
    let p = children(&t, R, L, SortKey::NameAsc, 0, 10).unwrap();
    assert_eq!(
        names(&p),
        ["a", "b", "Z", "ア", "あ", "Äb"][..0]
            .iter()
            .copied()
            .chain(expected_asc())
            .collect::<Vec<_>>()
    );
    let d = children(&t, R, L, SortKey::NameDesc, 0, 10).unwrap();
    let mut rev: Vec<&str> = names(&p);
    rev.reverse();
    assert_eq!(names(&d), rev);
}

fn expected_asc() -> [&'static str; 6] {
    // Lowercased code point order: a, b, z, ä, あ (U+3042), ア (U+30A2).
    ["a", "b", "Z", "Äb", "あ", "ア"]
}

#[test]
fn modified_sort() {
    let ts = |s| Times {
        modified: filetime_from_unix(s, 0),
        ..Times::default()
    };
    let t = agg(
        false,
        dir(
            "",
            [
                file("old", 1).times(ts(100)),
                file("none", 1),
                file("new", 1).times(ts(200)),
            ],
        ),
    );
    let p = children(&t, R, L, SortKey::ModifiedDesc, 0, 10).unwrap();
    assert_eq!(names(&p), ["new", "old", "none"]);
    assert_eq!(p.items[0].modified, Some(200_000));
    assert_eq!(p.items[2].modified, None);
}

use crate::model::{Times, filetime_from_unix};

fn kinds_tree() -> AggregatedTree {
    agg(
        true,
        dir(
            "C:\\",
            [
                hardlink("h1", 7, 100),
                dir("sub", [hardlink("h2", 7, 100), file("x", 3)]),
                unexpanded("cloud"),
                junction("jct"),
                online_only("oo", 50),
            ],
        ),
    )
}

#[test]
fn row_kinds_and_flags() {
    let t = kinds_tree();
    let p = children(&t, R, SizeMode::Allocated, SortKey::NameAsc, 0, 10).unwrap();
    let get = |n: &str| p.items.iter().find(|r| r.name == n).unwrap();
    assert_eq!(get("cloud").kind, NodeKind::Unexpanded);
    assert!(get("cloud").cloud);
    assert_eq!(get("jct").kind, NodeKind::NotFollowed);
    assert_eq!(get("h1").kind, NodeKind::File);
    assert_eq!(get("h1").allocated, 100);
    let oo = get("oo");
    assert!(oo.online_only && oo.cloud);
    assert_eq!((oo.logical, oo.allocated), (50, 0));
    let sub = get("sub");
    assert_eq!(sub.kind, NodeKind::Dir);
    assert!(sub.has_children);
    assert_eq!((sub.file_count, sub.dir_count), (Some(1), Some(0)));
    assert_eq!(get("h1").file_count, None);
    let inner = children(&t, NodeId(sub.id), L, SortKey::SizeDesc, 0, 10).unwrap();
    let extra = inner.items.iter().find(|r| r.name == "h2").unwrap();
    assert_eq!(extra.kind, NodeKind::LinkExtra);
    assert_eq!(extra.logical, 0);
}

#[test]
fn json_shape() {
    let t = kinds_tree();
    let p = children(&t, R, L, SortKey::SizeDesc, 0, 1).unwrap();
    let v = serde_json::to_value(&p).unwrap();
    let r = &v["items"][0];
    for k in [
        "id",
        "name",
        "kind",
        "logical",
        "allocated",
        "fileCount",
        "dirCount",
        "modified",
        "cloud",
        "onlineOnly",
        "hasChildren",
    ] {
        assert!(r.get(k).is_some(), "{k}");
    }
    assert_eq!(
        serde_json::to_string(&NodeKind::LinkExtra).unwrap(),
        "\"linkExtra\""
    );
}

#[test]
fn invalid_node() {
    let t = flat(2);
    let e = children(&t, NodeId(99), L, SortKey::SizeDesc, 0, 1).unwrap_err();
    assert_eq!(e, QueryError::InvalidNode { node: 99 });
    assert!(treemap(&t, NodeId(99), L, 2, 10).is_err());
    assert!(node_details(&t, NodeId::NONE).is_err());
    assert!(path_of(&t, NodeId(3)).is_err());
    assert!(breadcrumbs(&t, NodeId(3)).is_err());
    let j = serde_json::to_value(e).unwrap();
    assert_eq!(j["code"], "invalidNode");
    assert_eq!(j["params"]["node"], 99);
}

#[test]
fn file_has_no_children() {
    let t = flat(2);
    let p = children(&t, NodeId(1), L, SortKey::SizeDesc, 0, 10).unwrap();
    assert_eq!(p.total, 0);
}

fn find(t: &AggregatedTree, name: &str) -> NodeId {
    (0..t.len() as u32)
        .map(NodeId)
        .find(|&i| t.table().display_name(i) == name)
        .unwrap()
}

#[test]
fn paths_breadcrumbs_details() {
    let t = kinds_tree();
    let h2 = find(&t, "h2");
    let x = find(&t, "x");
    assert_eq!(path_of(&t, R).unwrap(), "C:\\");
    assert_eq!(path_of(&t, x).unwrap(), "C:\\sub\\x");
    let b = breadcrumbs(&t, x).unwrap();
    let bn: Vec<_> = b.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(bn, ["C:\\", "sub", "x"]);
    assert_eq!(b[0].id, 0);
    // Owner is h1 (smaller parent id); details of the extra row list both names.
    let d = node_details(&t, h2).unwrap();
    assert_eq!(d.row.kind, NodeKind::LinkExtra);
    assert_eq!(d.link_owner, Some(find(&t, "h1").0));
    assert_eq!(d.path, "C:\\sub\\h2");
    assert_eq!(d.names, ["C:\\h1", "C:\\sub\\h2"]);
    let d = node_details(&t, find(&t, "h1")).unwrap();
    assert_eq!(d.names.len(), 2);
    assert_eq!(serde_json::to_value(&d).unwrap()["row"]["name"], "h1");
}

#[test]
fn empty_root_name_has_no_leading_separator() {
    let t = agg(false, dir("", [dir("a", [file("b", 1)])]));
    assert_eq!(path_of(&t, find(&t, "b")).unwrap(), "a\\b");
}

fn count(n: &TreemapNode) -> usize {
    1 + n.children.iter().map(count).sum::<usize>()
}

fn depth(n: &TreemapNode) -> usize {
    n.children.iter().map(|c| 1 + depth(c)).max().unwrap_or(0)
}

#[test]
fn treemap_other_sum_equals_remainder() {
    let t = flat(20); // sizes 1..=20, total 210
    let m = treemap(&t, R, L, 1, 6).unwrap();
    assert_eq!(m.size, 210);
    assert_eq!(m.children.len(), 5);
    let other = m.children.last().unwrap();
    assert_eq!(other.kind, TreemapKind::Other);
    assert_eq!(other.id, None);
    assert_eq!(other.other_count, Some(16));
    let kept: u64 = m.children[..4].iter().map(|c| c.size).sum();
    assert_eq!(kept, 20 + 19 + 18 + 17);
    assert_eq!(kept + other.size, m.size);
    assert!(count(&m) <= 6);
    let v = serde_json::to_value(&m).unwrap();
    assert_eq!(v["children"][4]["otherCount"], 16);
    assert_eq!(v["children"][4]["kind"], "other");
}

#[test]
fn treemap_no_other_when_everything_fits() {
    let t = flat(5);
    let m = treemap(&t, R, L, 1, 100).unwrap();
    assert_eq!(m.children.len(), 5);
    assert!(m.children.iter().all(|c| c.kind == TreemapKind::File));
    assert_eq!(m.children.iter().map(|c| c.size).sum::<u64>(), m.size);
}

#[test]
fn treemap_omits_zero_size() {
    let t = agg(
        true,
        dir(
            "",
            [
                file("a", 5),
                file("z", 0),
                hardlink("h1", 1, 10),
                hardlink("h2", 1, 10),
                unexpanded("u"),
            ],
        ),
    );
    let m = treemap(&t, R, L, 1, 100).unwrap();
    let ns: Vec<_> = m.children.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(ns, ["h1", "a"]);
}

#[test]
fn treemap_respects_depth_and_budget() {
    fn nest(level: u32, name: String) -> MockNode {
        if level == 0 {
            return dir(name, (0..5).map(|i| file(format!("f{i}"), 10)));
        }
        dir(
            name,
            (0..4)
                .map(|i| nest(level - 1, format!("d{level}_{i}")))
                .chain([file("own", 7)]),
        )
    }
    let t = agg(false, nest(5, String::new()));
    for depth_req in 0..=8u32 {
        let m = treemap(&t, R, L, depth_req, 5000).unwrap();
        assert!(depth(&m) <= depth_req.min(MAX_TREEMAP_DEPTH) as usize);
    }
    assert_eq!(depth(&treemap(&t, R, L, 99, 5000).unwrap()), 4);
    for items in [0u32, 1, 2, 3, 5, 10, 37, 100, 10_000] {
        let m = treemap(&t, R, L, 4, items).unwrap();
        assert!(
            count(&m) <= items.clamp(1, MAX_TREEMAP_ITEMS) as usize,
            "{items}"
        );
        assert_eq!(m.size, t.size(R, L));
    }
    // Each directory's kept children + other never exceed the parent.
    fn check_sums(n: &TreemapNode) {
        if !n.children.is_empty() {
            assert!(n.children.iter().map(|c| c.size).sum::<u64>() <= n.size);
        }
        n.children.iter().for_each(check_sums);
    }
    check_sums(&treemap(&t, R, L, 4, 40).unwrap());
}

#[test]
fn treemap_children_plus_other_equal_parent_without_own_bytes() {
    let t = agg(
        false,
        dir(
            "",
            [
                dir("a", (1..=8).map(|i| file(format!("a{i}"), i))),
                dir("b", (1..=8).map(|i| file(format!("b{i}"), i * 2))),
            ],
        ),
    );
    let m = treemap(&t, R, L, 2, 8).unwrap();
    assert!(count(&m) <= 8);
    fn eq(n: &TreemapNode) {
        if !n.children.is_empty() {
            assert_eq!(
                n.children.iter().map(|c| c.size).sum::<u64>(),
                n.size,
                "{}",
                n.name
            );
        }
        n.children.iter().for_each(eq);
    }
    eq(&m);
}

#[test]
fn treemap_of_file_is_a_leaf() {
    let t = flat(3);
    let m = treemap(&t, NodeId(1), L, 3, 10).unwrap();
    assert!(m.children.is_empty());
    assert_eq!(m.kind, TreemapKind::File);
}
