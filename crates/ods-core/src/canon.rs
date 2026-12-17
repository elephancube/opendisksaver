//! Canonical paths (§7.2): the single form used by the denylist, the rule DB and verdicts.
//!
//! A canonical path is `(volume key, path from the volume root)`:
//! - `volume` is the lower-cased volume GUID braces form, e.g. `{0e2c…-…}` (taken from a
//!   `\\?\Volume{GUID}\` path). On platforms or volumes without a GUID the platform layer
//!   chooses another stable key; it must never contain `/`.
//! - `rel` is the path from the volume root with `/` separators, no leading or trailing
//!   separator, long names only (no DOS 8.3 names), no `\\?\` or drive-letter prefix.
//!   The volume root itself has `rel == ""`.
//!
//! Comparison is case-insensitive: `folded()` is the key used for equality and matching. It
//! uses Unicode simple lower-casing per `char`, which approximates the NTFS upcase table; the
//! denylist must therefore only ever be *widened* by folding differences, never narrowed.
//!
//! The OS-specific resolution (drive letter → GUID, 8.3 → long names, Known Folders) lives in
//! the platform crate (`ods-win::canon`); this module is pure and OS-independent.

use serde::{Deserialize, Serialize};

/// Prefix of volume keys for network locations. The platform layer represents a UNC path
/// `\\server\share\rest` (and a mapped network drive) as volume `unc:{server}:{share}`
/// (lower-cased) and `rel = "rest"`. Network locations are never actionable in v1.0 and are
/// denied by the system denylist.
pub const NETWORK_VOLUME_PREFIX: &str = "unc:";

/// A canonical path: volume key plus `/`-separated path from the volume root.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct CanonicalPath {
    volume: String,
    rel: String,
}

impl CanonicalPath {
    /// Builds a canonical path. `rel` may use `\` or `/`; separators are normalized, empty
    /// components and leading/trailing separators are dropped. The volume key is lower-cased.
    /// Callers are responsible for having resolved 8.3 names and prefixes beforehand.
    pub fn new(volume: impl AsRef<str>, rel: impl AsRef<str>) -> Self {
        let volume = volume.as_ref().to_lowercase();
        let rel = rel
            .as_ref()
            .split(['\\', '/'])
            .filter(|c| !c.is_empty())
            .collect::<Vec<_>>()
            .join("/");
        Self { volume, rel }
    }

    /// The volume key.
    pub fn volume(&self) -> &str {
        &self.volume
    }

    /// The `/`-separated path from the volume root (empty for the root).
    pub fn rel(&self) -> &str {
        &self.rel
    }

    /// The journal's text form: `\\?\Volume{…}\rel` (backslashes) for volume GUID keys,
    /// `volume/rel` for other keys.
    pub fn journal_form(&self) -> String {
        if self.volume.starts_with('{') {
            format!(r"\\?\Volume{}\{}", self.volume, self.rel.replace('/', "\\"))
        } else {
            format!("{}/{}", self.volume, self.rel)
        }
    }

    /// Path components from the volume root.
    pub fn components(&self) -> impl Iterator<Item = &str> {
        self.rel.split('/').filter(|c| !c.is_empty())
    }

    /// Appends one component (must not contain separators).
    pub fn join(&self, name: &str) -> Self {
        debug_assert!(!name.contains(['/', '\\']));
        let rel = if self.rel.is_empty() {
            name.to_owned()
        } else {
            format!("{}/{}", self.rel, name)
        };
        Self {
            volume: self.volume.clone(),
            rel,
        }
    }

    /// Case-folded match key: `"{volume}/{rel}"`, lower-cased. Rule globs and denylist
    /// prefixes are matched against this string.
    pub fn folded(&self) -> String {
        let mut s = String::with_capacity(self.volume.len() + 1 + self.rel.len());
        s.push_str(&self.volume);
        s.push('/');
        s.push_str(&fold(&self.rel));
        s
    }

    /// `true` if `self` is `other` or lies below it (case-insensitive, component-wise).
    pub fn starts_with(&self, other: &CanonicalPath) -> bool {
        if self.volume != other.volume {
            return false;
        }
        let mut a = self.components();
        for b in other.components() {
            match a.next() {
                Some(x) if fold(x) == fold(b) => {}
                _ => return false,
            }
        }
        true
    }

    /// `true` for the volume root (`rel` is empty).
    pub fn is_volume_root(&self) -> bool {
        self.rel.is_empty()
    }

    /// Number of components below the volume root (0 for the root).
    pub fn depth(&self) -> usize {
        self.components().count()
    }

    /// Last component, or `None` for the volume root.
    pub fn file_name(&self) -> Option<&str> {
        self.components().last()
    }

    /// Parent path, or `None` for the volume root.
    pub fn parent(&self) -> Option<Self> {
        if self.rel.is_empty() {
            return None;
        }
        let rel = self.rel.rsplit_once('/').map_or("", |(p, _)| p);
        Some(Self {
            volume: self.volume.clone(),
            rel: rel.to_owned(),
        })
    }
}

/// Case folding used for canonical comparisons.
pub fn fold(s: &str) -> String {
    s.to_lowercase()
}

/// `true` if `name` has the shape of a generated DOS 8.3 alias (`PROGRA~1`, `AB12C~12.TXT`):
/// a base of at most 8 characters ending in `~` plus digits, and an optional extension of at
/// most 3 characters. Case-insensitive.
///
/// Canonical paths must not contain 8.3 aliases; the platform layer resolves them. This test is
/// a defence in depth for components that could not be resolved (e.g. a non-existent tail):
/// such a component is treated as possibly aliasing a protected name.
pub fn looks_like_short_name(name: &str) -> bool {
    let (base, ext) = match name.rsplit_once('.') {
        Some((b, e)) => (b, Some(e)),
        None => (name, None),
    };
    if base.chars().count() > 8 || ext.is_some_and(|e| e.chars().count() > 3 || e.is_empty()) {
        return false;
    }
    match base.rsplit_once('~') {
        Some((head, digits)) => {
            !head.is_empty() && !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
        }
        None => false,
    }
}

/// Canonical path of a scan-tree node's primary name, built without OS calls: `root` is the
/// canonical path of the scan root (resolved once by the platform layer, e.g.
/// `ods_win::canon::canonicalize`), and the names below it are joined from the tree.
///
/// Scanners record long names only (Win32 names from `FindFirstFileExW` / the `$MFT` without
/// the DOS namespace) and never descend into reparse points or mount points, so every node is
/// on `root`'s volume and the joined path is canonical. Names that are not valid Unicode are
/// converted lossily (unpaired surrogates become U+FFFD); such a path never equals a protected
/// location, but nothing protected can be named that way either.
///
/// Nodes flagged [`NodeFlags::FOLDED_FILES`](crate::model::NodeFlags::FOLDED_FILES) are
/// synthetic and their path names nothing on disk.
pub fn node_path(
    table: &crate::model::NodeTable,
    root: &CanonicalPath,
    node: crate::model::NodeId,
) -> CanonicalPath {
    let mut names = Vec::new();
    let mut cur = node;
    while table.parent(cur).is_some() {
        names.push(table.display_name(cur));
        cur = table.parent(cur);
    }
    let mut out = root.clone();
    for n in names.iter().rev() {
        append_name(&mut out, n);
    }
    out
}

/// `true` if a file or folder name would not reach the OS unchanged through a plain Win32
/// path or the shell: the name ends with `.` or a space (Win32 path normalization strips
/// them, so `foo.` would open the sibling `foo`), contains a character Win32 paths cannot
/// carry literally (`< > : " / \ | ? *`, control characters; `:` would select an alternate
/// data stream), is `.` / `..`, or is a reserved DOS device name (`CON`, `PRN`, `AUX`, `NUL`,
/// `COM0`–`COM9`, `LPT0`–`LPT9`, the superscript-digit forms, `CONIN$`, `CONOUT$`, `CLOCK$`),
/// with or without an extension and trailing spaces before it.
///
/// Such names exist on NTFS (created through `\\?\` paths, WSL or other operating systems).
/// The action pipeline never acts on them (or on folders containing them): the Recycle Bin
/// executor goes through the shell, which only takes plain paths (§10).
pub fn win32_alters_name(name: &str) -> bool {
    if name.is_empty() || name == "." || name == ".." {
        return true;
    }
    if name.ends_with(['.', ' ']) {
        return true;
    }
    if name.chars().any(|c| {
        (c as u32) < 0x20 || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
    }) {
        return true;
    }
    let base = name.split('.').next().unwrap_or("").trim_end_matches(' ');
    let upper = base.to_ascii_uppercase();
    match upper.as_str() {
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" | "CLOCK$" => true,
        _ => {
            let mut cs = upper.chars();
            let prefix: String = cs.by_ref().take(3).collect();
            let rest: Vec<char> = cs.collect();
            (prefix == "COM" || prefix == "LPT")
                && rest.len() == 1
                && (rest[0].is_ascii_digit() || matches!(rest[0], '\u{B9}' | '\u{B2}' | '\u{B3}'))
        }
    }
}

/// Canonical paths of all names of a node (primary first, then the extra hardlink names
/// recorded by the scanner). See [`node_path`]. Hardlink names outside the scan root are not
/// in the tree; re-validation must ask the OS (`ods_win::canon::hardlink_names`).
pub fn node_paths(
    table: &crate::model::NodeTable,
    root: &CanonicalPath,
    node: crate::model::NodeId,
) -> Vec<CanonicalPath> {
    if table.parent(node) == crate::model::NodeId::NONE {
        return vec![root.clone()];
    }
    table
        .names_of(node)
        .map(|(parent, name)| {
            let mut p = node_path(table, root, parent);
            append_name(&mut p, &table.names().display(name));
            p
        })
        .collect()
}

/// Appends one tree name. Separators inside a name (impossible on NTFS/ReFS) are replaced so
/// that a name can never move the path elsewhere.
fn append_name(p: &mut CanonicalPath, name: &str) {
    if name.is_empty() {
        return;
    }
    let name: std::borrow::Cow<'_, str> = if name.contains(['/', '\\']) {
        name.replace(['/', '\\'], "\u{FFFD}").into()
    } else {
        name.into()
    };
    if !p.rel.is_empty() {
        p.rel.push('/');
    }
    p.rel.push_str(&name);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_win32_would_alter() {
        for n in [
            "foo.",
            "foo ",
            "foo. .",
            "...",
            ".",
            "..",
            "",
            "a:b",
            "a:stream:$DATA",
            "a?b",
            "a*",
            "a<b",
            "a|b",
            "a\"b",
            "a/b",
            "a\\b",
            "a\u{1}b",
            "CON",
            "con",
            "Con.txt",
            "NUL.tar.gz",
            "nul ",
            "AUX .txt",
            "PRN",
            "COM1",
            "com9.log",
            "LPT0",
            "lpt3.x",
            "COM\u{B9}",
            "LPT\u{B3}.txt",
            "CONIN$",
            "conout$.x",
            "CLOCK$",
        ] {
            assert!(win32_alters_name(n), "{n:?}");
        }
        for n in [
            "foo",
            ".gitignore",
            "a.b",
            " lead",
            "foo.txt",
            "COM",
            "COM10",
            "LPT",
            "CONSOLE",
            "nul_",
            "auxiliary.txt",
            "con-1",
            "日本語",
            "file .txt",
            "x..y",
        ] {
            assert!(!win32_alters_name(n), "{n:?}");
        }
    }

    #[test]
    fn normalizes_separators() {
        let p = CanonicalPath::new("{ABC}", r"\Users\\Me/AppData\");
        assert_eq!(p.volume(), "{abc}");
        assert_eq!(p.rel(), "Users/Me/AppData");
        assert_eq!(p.folded(), "{abc}/users/me/appdata");
        assert_eq!(CanonicalPath::new("{a}", "").rel(), "");
    }

    #[test]
    fn prefix_is_component_wise() {
        let win = CanonicalPath::new("{a}", "Windows");
        assert!(CanonicalPath::new("{a}", "WINDOWS/System32").starts_with(&win));
        assert!(CanonicalPath::new("{a}", "windows").starts_with(&win));
        assert!(!CanonicalPath::new("{a}", "WindowsApps").starts_with(&win));
        assert!(!CanonicalPath::new("{b}", "Windows").starts_with(&win));
        assert!(win.starts_with(&CanonicalPath::new("{a}", "")));
    }

    #[test]
    fn parent_and_file_name() {
        let p = CanonicalPath::new("{a}", "Users/Me/x.txt");
        assert_eq!(p.file_name(), Some("x.txt"));
        assert_eq!(p.depth(), 3);
        let up = p.parent().unwrap();
        assert_eq!(up.rel(), "Users/Me");
        assert_eq!(up.parent().unwrap().parent().unwrap().rel(), "");
        assert!(CanonicalPath::new("{a}", "").parent().is_none());
        assert!(CanonicalPath::new("{a}", "").is_volume_root());
        assert_eq!(CanonicalPath::new("{a}", "").file_name(), None);
    }

    #[test]
    fn short_name_shapes() {
        for n in [
            "PROGRA~1",
            "progra~2",
            "AB12C~12.TXT",
            "DOCUME~1.LOG",
            "a~1",
        ] {
            assert!(looks_like_short_name(n), "{n}");
        }
        for n in [
            "Program Files",
            "~1",
            "PROGRAM~",
            "PROGRA~1X",
            "LONGBASEN~1",
            "PROGRA~1.TEXT",
            "PROGRA~1.",
            "Windows",
            "x~y",
        ] {
            assert!(!looks_like_short_name(n), "{n}");
        }
    }

    #[test]
    fn node_paths_from_tree() {
        use crate::model::{NewNode, NodeId, NodeTable, OptionalColumns};
        let mut t = NodeTable::new(OptionalColumns::default());
        let add = |t: &mut NodeTable, parent: NodeId, name: &str| {
            let name = t.names_mut().push_str(name).unwrap();
            t.push(NewNode {
                parent,
                name,
                ..NewNode::default()
            })
            .unwrap()
        };
        let root = add(&mut t, NodeId::NONE, "");
        let win = add(&mut t, root, "Windows");
        let sxs = add(&mut t, win, "WinSxS");
        let f = add(&mut t, sxs, "a.dll");
        let sys = add(&mut t, win, "System32");
        let link = t.names_mut().push_str("a.dll").unwrap();
        t.push_extra_name(f, sys, link);

        let r = CanonicalPath::new("{v}", "");
        assert_eq!(node_path(&t, &r, f).rel(), "Windows/WinSxS/a.dll");
        assert_eq!(node_path(&t, &r, root).rel(), "");
        let all: Vec<_> = node_paths(&t, &r, f)
            .iter()
            .map(|p| p.rel().to_owned())
            .collect();
        assert_eq!(all, ["Windows/WinSxS/a.dll", "Windows/System32/a.dll"]);
        // A folder scan root: names are joined below the root's canonical path.
        let r = CanonicalPath::new("{v}", "Data");
        assert_eq!(node_path(&t, &r, sys).rel(), "Data/Windows/System32");
        assert_eq!(node_paths(&t, &r, root), vec![r.clone()]);
    }
}
