//! Path forms for the Win32 and shell calls of the recycle executor.

use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};

const BS: u16 = b'\\' as u16;

/// NUL-terminated verbatim (`\\?\`) form of an absolute path, for Win32 calls that must work
/// beyond `MAX_PATH` (`MoveFileExW`, …). Drive paths get `\\?\`, UNC paths `\\?\UNC\`; paths
/// already in a `\\?\` / `\\.\` form are kept. `/` becomes `\` (verbatim paths are not
/// normalized by the OS). Relative paths are returned unchanged.
pub(crate) fn verbatim_wide(path: &Path) -> Vec<u16> {
    let w: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .map(|c| if c == u16::from(b'/') { BS } else { c })
        .collect();
    let s = String::from_utf16_lossy(&w);
    let mut out: Vec<u16> = if s.starts_with(r"\\?\") || s.starts_with(r"\\.\") {
        w
    } else if s.starts_with(r"\\") {
        r"\\?\UNC"
            .encode_utf16()
            .chain(w[1..].iter().copied())
            .collect()
    } else if w.len() >= 3 && w[1] == u16::from(b':') && w[2] == BS {
        r"\\?\".encode_utf16().chain(w).collect()
    } else {
        w
    };
    out.push(0);
    out
}

/// The path string handed to `SHCreateItemFromParsingName`: the plain Win32 form.
///
/// Measured on Windows 11 (`long_path` integration test): the shell rejects verbatim
/// `\\?\C:\…` input with `E_INVALIDARG`, but parses plain drive paths longer than `MAX_PATH`
/// (even in a process that is not long-path aware, with `LongPathsEnabled` = 0), and such files
/// are recycled normally. So verbatim drive and UNC prefixes are removed; other forms
/// (`\\?\Volume{…}\…`) are passed unchanged.
pub(crate) fn shell_parsing_name(path: &Path) -> PathBuf {
    let s = path.as_os_str().to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    if let Some(rest) = s.strip_prefix(r"\\?\")
        && rest.as_bytes().get(1) == Some(&b':')
    {
        return PathBuf::from(rest);
    }
    path.to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(w: Vec<u16>) -> String {
        String::from_utf16_lossy(&w[..w.len() - 1])
    }

    #[test]
    fn verbatim_forms() {
        assert_eq!(s(verbatim_wide(Path::new(r"C:\a\b"))), r"\\?\C:\a\b");
        assert_eq!(s(verbatim_wide(Path::new("C:/a/b"))), r"\\?\C:\a\b");
        assert_eq!(
            s(verbatim_wide(Path::new(r"\\srv\sh\x"))),
            r"\\?\UNC\srv\sh\x"
        );
        assert_eq!(s(verbatim_wide(Path::new(r"\\?\C:\a"))), r"\\?\C:\a");
        assert_eq!(
            s(verbatim_wide(Path::new(r"\\?\Volume{x}\a"))),
            r"\\?\Volume{x}\a"
        );
        assert_eq!(s(verbatim_wide(Path::new(r"rel\x"))), r"rel\x");
    }

    #[test]
    fn shell_names() {
        assert_eq!(shell_parsing_name(Path::new(r"C:\a")), Path::new(r"C:\a"));
        let long = format!(r"C:\{}", "x".repeat(300));
        assert_eq!(shell_parsing_name(Path::new(&long)), Path::new(&long));
        assert_eq!(
            shell_parsing_name(Path::new(&format!(r"\\?\{long}"))),
            Path::new(&long)
        );
        assert_eq!(
            shell_parsing_name(Path::new(r"\\?\UNC\srv\sh\x")),
            Path::new(r"\\srv\sh\x")
        );
        assert_eq!(
            shell_parsing_name(Path::new(r"\\?\Volume{x}\a")),
            Path::new(r"\\?\Volume{x}\a")
        );
    }
}
