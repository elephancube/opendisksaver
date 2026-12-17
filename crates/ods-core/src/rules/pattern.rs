//! Rule pattern parsing and expansion (§7.3).
//!
//! A pattern is one of:
//! - `%VAR%/rest`: anchored at the canonical path of an environment variable,
//! - `X:/rest`: anchored at a drive letter,
//! - `**/rest`: anywhere on any volume.
//!
//! `\` and `/` are equivalent; everything is lower-cased. The expanded glob is matched against
//! [`CanonicalPath::folded`](crate::canon::CanonicalPath::folded).

use super::PathVars;
use crate::canon::CanonicalPath;

/// Where a pattern is anchored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Anchor {
    /// `%NAME%` (name as written).
    Var(String),
    /// A drive letter, lower-case.
    Drive(char),
    /// `**/` prefix: any volume, any depth.
    Any,
}

/// A syntactically valid pattern: anchor plus the rest (`/`-separated, no leading `/`).
#[derive(Debug, Clone)]
pub(super) struct Parsed {
    pub anchor: Anchor,
    pub rest: String,
}

const GLOB_META: &[char] = &['*', '?', '[', ']', '{', '}', ',', '!'];

fn has_literal(component: &str) -> bool {
    component.chars().any(|c| !GLOB_META.contains(&c))
}

/// Splits an anchored path (`%VAR%/x`, `C:/x`) into anchor and the rest.
fn split_anchor(norm: &str) -> Result<Option<(Anchor, &str)>, String> {
    if let Some(after) = norm.strip_prefix('%') {
        let end = after
            .find('%')
            .ok_or_else(|| "unterminated `%VAR%` at the start of the pattern".to_owned())?;
        let name = &after[..end];
        if name.is_empty() || name.contains(['/', '*', '?']) {
            return Err(format!("invalid environment variable name `%{name}%`"));
        }
        let rest = &after[end + 1..];
        if !rest.is_empty() && !rest.starts_with('/') {
            return Err("`%VAR%` must be followed by `/`".to_owned());
        }
        return Ok(Some((
            Anchor::Var(name.to_owned()),
            rest.trim_start_matches('/'),
        )));
    }
    let b = norm.as_bytes();
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        let rest = &norm[2..];
        if !rest.is_empty() && !rest.starts_with('/') {
            return Err("a drive-relative path is not allowed; use `X:/...`".to_owned());
        }
        return Ok(Some((
            Anchor::Drive(char::from(b[0]).to_ascii_lowercase()),
            rest.trim_start_matches('/'),
        )));
    }
    Ok(None)
}

fn check_rest(rest: &str) -> Result<(), String> {
    if rest.contains('%') {
        return Err("`%` is only allowed in the leading `%VAR%`".to_owned());
    }
    if rest.split('/').any(|c| c == "..") {
        return Err("`..` components are not allowed".to_owned());
    }
    Ok(())
}

/// Parses and validates a rule pattern.
pub(super) fn parse(pattern: &str) -> Result<Parsed, String> {
    let norm = pattern.trim().replace('\\', "/").to_lowercase();
    if norm.is_empty() {
        return Err("empty pattern".to_owned());
    }
    if let Some((anchor, rest)) = split_anchor(&norm)? {
        check_rest(rest)?;
        if rest.is_empty() {
            return Err("pattern must name something below the anchor".to_owned());
        }
        return Ok(Parsed {
            anchor,
            rest: rest.to_owned(),
        });
    }
    if let Some(rest) = norm.strip_prefix("**/") {
        check_rest(rest)?;
        if !rest.split('/').any(has_literal) {
            return Err("a `**/` pattern needs at least one literal path component".to_owned());
        }
        return Ok(Parsed {
            anchor: Anchor::Any,
            rest: rest.to_owned(),
        });
    }
    Err("pattern must be absolute (`%VAR%/...` or `X:/...`) or start with `**/`".to_owned())
}

fn resolve_anchor(anchor: &Anchor, vars: &dyn PathVars) -> Result<Option<CanonicalPath>, String> {
    match anchor {
        Anchor::Any => Ok(None),
        Anchor::Var(name) => vars
            .resolve(name)
            .map(Some)
            .ok_or_else(|| format!("environment variable `%{name}%` could not be resolved")),
        Anchor::Drive(letter) => vars
            .resolve_drive(*letter)
            .map(Some)
            .ok_or_else(|| format!("drive `{letter}:` could not be resolved")),
    }
}

/// Escapes glob metacharacters so that `s` matches literally.
fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '*' | '?' | '[' | ']' | '{' | '}') {
            out.push('[');
            out.push(c);
            out.push(']');
        } else {
            out.push(c);
        }
    }
    out
}

/// Why a pattern could not be expanded.
pub(super) enum ExpandError {
    /// The variable/drive is unknown on this machine: the rule is disabled.
    Unresolved(String),
}

/// Builds the glob string over `folded()` paths. `Err(Unresolved)` when the anchor can't be
/// resolved (the caller disables the rule; the pattern is never widened).
pub(super) fn to_glob(parsed: &Parsed, vars: &dyn PathVars) -> Result<String, ExpandError> {
    match resolve_anchor(&parsed.anchor, vars).map_err(ExpandError::Unresolved)? {
        None => Ok(format!("*/**/{}", parsed.rest)),
        Some(base) => {
            let folded = base.folded();
            Ok(format!(
                "{}/{}",
                escape(folded.trim_end_matches('/')),
                parsed.rest
            ))
        }
    }
}

/// Resolves a literal test path (`%VAR%/...` or `X:/...`) to a canonical path.
pub(super) fn resolve_literal(path: &str, vars: &dyn PathVars) -> Result<CanonicalPath, String> {
    let norm = path.trim().replace('\\', "/");
    let (anchor, rest) = split_anchor(&norm)?
        .ok_or_else(|| "test path must start with `%VAR%/` or a drive letter".to_owned())?;
    let base = resolve_anchor(&anchor, vars)?.ok_or_else(|| "unanchored test path".to_owned())?;
    let joined = if base.rel().is_empty() {
        rest.to_owned()
    } else {
        format!("{}/{rest}", base.rel())
    };
    Ok(CanonicalPath::new(base.volume(), joined))
}
