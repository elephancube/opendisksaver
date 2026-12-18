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
    /// No path to show (no parent for a synthetic row).
    NoPath,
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
}
