//! UTF-16 path helpers. The walk builds every path as UTF-16 from a `\\?\` (verbatim) root so
//! that paths longer than `MAX_PATH` and names that are not valid Unicode work.

use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

const BS: u16 = b'\\' as u16;

fn starts_with(s: &[u16], prefix: &str) -> bool {
    let p: Vec<u16> = prefix.encode_utf16().collect();
    s.starts_with(&p)
}

/// Converts `p` to an absolute verbatim path (`\\?\C:\…` or `\\?\UNC\server\share\…`) without
/// a terminating NUL. Paths already in `\\?\` or `\\.\` form are kept as they are.
pub(super) fn verbatim(p: &Path) -> io::Result<Vec<u16>> {
    let raw: Vec<u16> = p.as_os_str().encode_wide().collect();
    if starts_with(&raw, r"\\?\") || starts_with(&raw, r"\\.\") {
        return Ok(raw);
    }
    // GetFullPathNameW: makes the path absolute, normalizes `/`, `.` and `..`.
    let abs: Vec<u16> = std::path::absolute(p)?.as_os_str().encode_wide().collect();
    if starts_with(&abs, r"\\?\") || starts_with(&abs, r"\\.\") {
        return Ok(abs);
    }
    let mut out = Vec::with_capacity(abs.len() + 8);
    if starts_with(&abs, r"\\") {
        out.extend(r"\\?\UNC\".encode_utf16());
        out.extend_from_slice(&abs[2..]);
    } else {
        out.extend(r"\\?\".encode_utf16());
        out.extend_from_slice(&abs);
    }
    Ok(out)
}

/// `parent\name` (no doubled separator when `parent` already ends with `\`).
pub(super) fn join(parent: &[u16], name: &[u16]) -> Vec<u16> {
    let mut out = Vec::with_capacity(parent.len() + name.len() + 2);
    out.extend_from_slice(parent);
    if parent.last() != Some(&BS) {
        out.push(BS);
    }
    out.extend_from_slice(name);
    out
}

/// `p` followed by a NUL terminator.
pub(super) fn with_nul(p: &[u16]) -> Vec<u16> {
    let mut out = Vec::with_capacity(p.len() + 1);
    out.extend_from_slice(p);
    out.push(0);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[u16]) -> String {
        String::from_utf16_lossy(v)
    }

    #[test]
    fn walk_path_verbatim_forms() {
        assert_eq!(s(&verbatim(Path::new(r"C:\")).unwrap()), r"\\?\C:\");
        assert_eq!(
            s(&verbatim(Path::new(r"C:\a/b\..\c")).unwrap()),
            r"\\?\C:\a\c"
        );
        assert_eq!(
            s(&verbatim(Path::new(r"\\srv\share\x")).unwrap()),
            r"\\?\UNC\srv\share\x"
        );
        assert_eq!(s(&verbatim(Path::new(r"\\?\C:\x")).unwrap()), r"\\?\C:\x");
        let rel = s(&verbatim(Path::new("rel")).unwrap());
        assert!(rel.starts_with(r"\\?\") && rel.ends_with(r"\rel"), "{rel}");
    }

    #[test]
    fn walk_path_join() {
        let w = |x: &str| x.encode_utf16().collect::<Vec<_>>();
        assert_eq!(s(&join(&w(r"\\?\C:\"), &w("a"))), r"\\?\C:\a");
        assert_eq!(s(&join(&w(r"\\?\C:\a"), &w("b"))), r"\\?\C:\a\b");
        assert_eq!(with_nul(&w("a")), vec![u16::from(b'a'), 0]);
    }
}
