//! "Open in Explorer": builds the Explorer command line for a scan node. The WebView only
//! sends a scan id and node id; the path comes from the stored scan result.

use ods_core::canon::win32_alters_name;
use ods_core::query::NodeKind;

/// What Explorer is asked to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RevealTarget {
    /// Open this folder.
    Folder(String),
    /// Open the parent folder with this item selected.
    Select(String),
}

/// Why a node cannot be shown in Explorer (error code suffix after `reveal.`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RevealError {
    /// The name would reach Explorer altered (trailing dot, reserved device name, ...).
    UnsupportedName,
    /// No path to show (no parent for a synthetic row, or not an absolute path).
    NoPath,
    /// The item and all its ancestors are gone.
    NotFound,
}

/// Decides what to show for a node of `kind` at `path`. `parent_path` is the parent folder's
/// path (used for the synthetic folder-files row); `is_root` is true for the scan root, whose
/// name is the mount path or chosen folder rather than a single file name.
pub fn plan(
    kind: NodeKind,
    name: &str,
    path: &str,
    parent_path: Option<&str>,
    is_root: bool,
) -> Result<RevealTarget, RevealError> {
    // A quote anywhere in the path would break the raw Explorer argument.
    let quoted = |p: &str| p.contains('"');
    if kind == NodeKind::FolderFiles {
        let p = parent_path.ok_or(RevealError::NoPath)?;
        if quoted(p) {
            return Err(RevealError::UnsupportedName);
        }
        return Ok(RevealTarget::Folder(p.to_owned()));
    }
    if quoted(path) {
        return Err(RevealError::UnsupportedName);
    }
    if !is_root && win32_alters_name(name) {
        return Err(RevealError::UnsupportedName);
    }
    Ok(match kind {
        NodeKind::Dir | NodeKind::Unexpanded => RevealTarget::Folder(path.to_owned()),
        _ if is_root => RevealTarget::Folder(path.to_owned()),
        _ => RevealTarget::Select(path.to_owned()),
    })
}

/// One ancestor folder of an item, nearest first when iterated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ancestor {
    /// Last path component (for the Win32 name check).
    pub name: String,
    /// Full path.
    pub path: String,
    /// True for the scan root or a drive root, whose name is not a single component.
    pub is_root: bool,
}

/// Picks what to show: `target` itself if `exists` says so, otherwise the nearest existing
/// ancestor folder (nothing is selected then). `exists` must read attributes only. Ancestors
/// that Explorer would receive altered or that contain a quote are skipped.
pub fn resolve_existing(
    target: RevealTarget,
    ancestors: impl IntoIterator<Item = Ancestor>,
    exists: impl Fn(&RevealTarget) -> bool,
) -> Result<RevealTarget, RevealError> {
    if exists(&target) {
        return Ok(target);
    }
    for a in ancestors {
        if a.path.contains('"') || (!a.is_root && win32_alters_name(&a.name)) {
            continue;
        }
        let folder = RevealTarget::Folder(a.path);
        if exists(&folder) {
            return Ok(folder);
        }
    }
    Err(RevealError::NotFound)
}

/// Attribute-only existence check (never opens file contents): a folder target must be a
/// directory, a selected item may be anything.
pub fn exists_on_disk(target: &RevealTarget) -> bool {
    let (path, want_dir) = match target {
        RevealTarget::Folder(p) => (p, true),
        RevealTarget::Select(p) => (p, false),
    };
    std::fs::symlink_metadata(path).is_ok_and(|m| !want_dir || m.is_dir())
}

/// For a bare path from the journal (kind unknown): the item to select plus its ancestor
/// folders, nearest first. The path must be absolute and free of quotes.
pub fn plan_path(path: &str) -> Result<(RevealTarget, Vec<Ancestor>), RevealError> {
    let p = std::path::Path::new(path);
    if !p.is_absolute() {
        return Err(RevealError::NoPath);
    }
    if path.contains('"') {
        return Err(RevealError::UnsupportedName);
    }
    let name = p.file_name().map(|n| n.to_string_lossy().into_owned());
    // A drive root has no file name and is shown as a folder.
    let target = match &name {
        Some(n) if win32_alters_name(n) => return Err(RevealError::UnsupportedName),
        Some(_) => RevealTarget::Select(path.to_owned()),
        None => RevealTarget::Folder(path.to_owned()),
    };
    let ancestors = p
        .ancestors()
        .skip(1)
        .map(|a| Ancestor {
            name: a
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            path: a.to_string_lossy().into_owned(),
            is_root: a.parent().is_none(),
        })
        .collect();
    Ok((target, ancestors))
}

/// The single raw argument passed to `explorer.exe`. Explorer parses its command line itself
/// (`/select,` must be glued to the quoted path), so this is appended verbatim instead of
/// going through the usual argument quoting. Paths cannot contain `"` (refused by `plan`).
pub fn explorer_arg(target: &RevealTarget) -> String {
    match target {
        RevealTarget::Folder(p) => format!("\"{p}\""),
        RevealTarget::Select(p) => format!("/select,\"{p}\""),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_and_file_targets() {
        let d = plan(NodeKind::Dir, "My Dir", "C:\\a\\My Dir", None, false).unwrap();
        assert_eq!(d, RevealTarget::Folder("C:\\a\\My Dir".into()));
        assert_eq!(explorer_arg(&d), "\"C:\\a\\My Dir\"");
        let f = plan(NodeKind::File, "x, y.txt", "C:\\a\\x, y.txt", None, false).unwrap();
        assert_eq!(explorer_arg(&f), "/select,\"C:\\a\\x, y.txt\"");
    }

    #[test]
    fn root_is_a_folder() {
        let r = plan(NodeKind::Dir, "C:\\", "C:\\", None, true).unwrap();
        assert_eq!(explorer_arg(&r), "\"C:\\\"");
    }

    #[test]
    fn folder_files_row_opens_parent() {
        let r = plan(
            NodeKind::FolderFiles,
            "[files]",
            "C:\\a\\[files]",
            Some("C:\\a"),
            false,
        );
        assert_eq!(r, Ok(RevealTarget::Folder("C:\\a".into())));
        assert_eq!(
            plan(NodeKind::FolderFiles, "f", "C:\\f", None, false),
            Err(RevealError::NoPath)
        );
    }

    #[test]
    fn quote_anywhere_in_path_is_refused() {
        assert_eq!(
            plan(NodeKind::File, "x.txt", "C:\\a\"b\\x.txt", None, false),
            Err(RevealError::UnsupportedName)
        );
    }

    #[test]
    fn altered_names_are_refused() {
        assert_eq!(
            plan(NodeKind::File, "foo.", "C:\\foo.", None, false),
            Err(RevealError::UnsupportedName)
        );
        assert_eq!(
            plan(NodeKind::File, "NUL", "C:\\NUL", None, false),
            Err(RevealError::UnsupportedName)
        );
    }

    fn anc(name: &str, path: &str, is_root: bool) -> Ancestor {
        Ancestor {
            name: name.into(),
            path: path.into(),
            is_root,
        }
    }

    #[test]
    fn existing_target_is_kept() {
        let t = RevealTarget::Select("C:\\a\\x.txt".into());
        let r = resolve_existing(t.clone(), [anc("a", "C:\\a", false)], |_| true);
        assert_eq!(r, Ok(t));
    }

    #[test]
    fn missing_item_falls_back_to_nearest_existing_parent() {
        let gone = RevealTarget::Select("C:\\a\\b\\x.txt".into());
        let ancestors = vec![
            anc("b", "C:\\a\\b", false),
            anc("a", "C:\\a", false),
            anc("", "C:\\", true),
        ];
        let r = resolve_existing(
            gone,
            ancestors,
            |t| matches!(t, RevealTarget::Folder(p) if p == "C:\\a" || p == "C:\\"),
        );
        assert_eq!(r, Ok(RevealTarget::Folder("C:\\a".into())));
    }

    #[test]
    fn nothing_left_is_not_found() {
        let gone = RevealTarget::Folder("C:\\a".into());
        let r = resolve_existing(gone, [anc("", "C:\\", true)], |_| false);
        assert_eq!(r, Err(RevealError::NotFound));
    }

    #[test]
    fn unsafe_ancestors_are_skipped() {
        let gone = RevealTarget::Select("C:\\q\\x".into());
        let ancestors = vec![
            anc("foo.", "C:\\foo.", false),
            anc("a\"b", "C:\\a\"b", false),
            anc("", "C:\\", true),
        ];
        let r = resolve_existing(gone, ancestors, |t| matches!(t, RevealTarget::Folder(_)));
        assert_eq!(r, Ok(RevealTarget::Folder("C:\\".into())));
    }

    #[cfg(windows)]
    #[test]
    fn journal_path_plan() {
        let (t, anc) = plan_path("C:\\a\\b\\x.txt").unwrap();
        assert_eq!(t, RevealTarget::Select("C:\\a\\b\\x.txt".into()));
        let paths: Vec<&str> = anc.iter().map(|a| a.path.as_str()).collect();
        assert_eq!(paths, ["C:\\a\\b", "C:\\a", "C:\\"]);
        assert!(anc[2].is_root && !anc[0].is_root);
        assert_eq!(plan_path("relative\\x"), Err(RevealError::NoPath));
        assert_eq!(plan_path("C:\\a\\\"x"), Err(RevealError::UnsupportedName));
        assert_eq!(plan_path("C:\\a\\foo."), Err(RevealError::UnsupportedName));
        assert_eq!(
            plan_path("C:\\").unwrap().0,
            RevealTarget::Folder("C:\\".into())
        );
    }
}
