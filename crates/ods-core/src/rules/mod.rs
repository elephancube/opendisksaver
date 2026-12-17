//! Rule DB (§7.3): TOML rule files, pattern expansion, glob matching and precedence.
//!
//! Rules classify a file's [`CanonicalPath`] as `SafeToDelete` or `Review`. They know nothing
//! about the system denylist or cloud state: those are applied *before* rules (§7.1).
//!
//! # File format
//!
//! ```toml
//! schema_version = 1
//!
//! [[rule]]
//! id = "win.browser.chrome.cache"
//! pattern = "%LOCALAPPDATA%/Google/Chrome/User Data/*/Cache/**"
//! category = "SafeToDelete"            # or "Review"
//! risk = "low"                         # low | medium | high
//! regenerable = true
//! description = { en = "...", ja = "..." }
//! tests = [
//!   { path = "%LOCALAPPDATA%/Google/Chrome/User Data/Default/Cache/f_1", expect = "match" },
//!   { path = "%LOCALAPPDATA%/Google/Chrome/User Data/Default/Cookies", expect = "no-match" },
//! ]
//! ```
//!
//! Test paths are literal (no globs) and must start with `%VAR%/` or a drive letter. A test
//! checks whether *this rule's own glob* matches, independent of other rules.
//!
//! # Patterns
//!
//! Absolute (`%VAR%/...`, `X:/...`) or starting with `**/`. `\` and `/` are equivalent and
//! matching is case-insensitive. Variables are expanded through [`PathVars`] to a canonical
//! path (volume GUID + path), so the glob matches `folded()` paths. A rule whose variable
//! can't be resolved is disabled and reported by [`RuleSet::disabled`]; it is never widened.
//!
//! # Precedence
//!
//! If several rules match, `Review` beats `SafeToDelete`; within a category the higher `risk`
//! wins; remaining ties are broken by rule id (ascending) so results are deterministic.

mod pattern;

use std::sync::Arc;

use globset::{GlobBuilder, GlobMatcher, GlobSet, GlobSetBuilder};
use serde::{Deserialize, Serialize};

use crate::canon::CanonicalPath;

/// The only supported `schema_version`.
pub const SCHEMA_VERSION: u32 = 1;

/// Rule category. `Review` takes precedence over `SafeToDelete`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RuleCategory {
    /// Regenerable data that is safe to delete.
    SafeToDelete,
    /// Probably deletable, but the user should look first.
    Review,
}

/// How bad a wrong deletion would be. Ordered `Low < Medium < High`.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Risk {
    /// Harmless.
    Low,
    /// Some inconvenience.
    Medium,
    /// Possible data loss.
    High,
}

/// Localized rule description. `en` is required, `ja` is optional for the loader.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Description {
    /// English text.
    pub en: String,
    /// Japanese text.
    #[serde(default)]
    pub ja: Option<String>,
}

/// Expected outcome of a rule test path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Expect {
    /// The rule's glob must match the path.
    #[serde(rename = "match")]
    Match,
    /// The rule's glob must not match the path.
    #[serde(rename = "no-match")]
    NoMatch,
}

/// A test path attached to a rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuleTest {
    /// Literal path starting with `%VAR%/` or a drive letter.
    pub path: String,
    /// Expected result.
    pub expect: Expect,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFile {
    schema_version: u32,
    #[serde(default, rename = "rule")]
    rules: Vec<RawRule>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRule {
    id: String,
    pattern: String,
    category: RuleCategory,
    risk: Risk,
    regenerable: bool,
    description: RawDescription,
    #[serde(default)]
    tests: Vec<RuleTest>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawDescription {
    en: Option<String>,
    ja: Option<String>,
}

/// Resolves environment variables to canonical paths. Implemented by the platform layer.
pub trait PathVars {
    /// Canonical path of the variable's target (`LOCALAPPDATA`, `TEMP`, ...). The name is given
    /// in lower case; implementations must compare case-insensitively. `None` disables the rule.
    fn resolve(&self, name: &str) -> Option<CanonicalPath>;

    /// Canonical path of a drive root (`c` for `C:`). `None` disables the rule.
    fn resolve_drive(&self, _letter: char) -> Option<CanonicalPath> {
        None
    }
}

/// A rule file's name (for error messages) and text.
#[derive(Debug, Clone, Copy)]
pub struct RuleSource<'a> {
    /// File name, e.g. `windows/browsers.toml`.
    pub name: &'a str,
    /// TOML text.
    pub text: &'a str,
}

/// Rule loading failure; always names the file and, where known, the rule id.
#[derive(Debug, thiserror::Error)]
pub enum RuleError {
    /// TOML syntax or structure error.
    #[error("{file}: {message}")]
    Parse {
        /// File name.
        file: String,
        /// Details.
        message: String,
    },
    /// `schema_version` is not supported.
    #[error("{file}: unsupported schema_version {found} (expected {SCHEMA_VERSION})")]
    SchemaVersion {
        /// File name.
        file: String,
        /// Version found.
        found: u32,
    },
    /// A rule is invalid.
    #[error("{file}: rule `{id}`: {message}")]
    Invalid {
        /// File name.
        file: String,
        /// Rule id.
        id: String,
        /// Details.
        message: String,
    },
    /// Two rules share an id.
    #[error("{file}: rule `{id}`: duplicate id (first defined in {first_file})")]
    DuplicateId {
        /// File with the second definition.
        file: String,
        /// Rule id.
        id: String,
        /// File with the first definition.
        first_file: String,
    },
}

/// A compiled rule.
#[derive(Debug, Clone)]
pub struct Rule {
    /// Unique id.
    pub id: Arc<str>,
    /// Source file name.
    pub file: String,
    /// Pattern as written.
    pub pattern: String,
    /// Expanded glob over `folded()` paths.
    pub glob: String,
    /// Category.
    pub category: RuleCategory,
    /// Risk.
    pub risk: Risk,
    /// Whether deleted data is regenerated.
    pub regenerable: bool,
    /// Localized description.
    pub description: Description,
    /// Test paths.
    pub tests: Vec<RuleTest>,
    matcher: GlobMatcher,
}

impl Rule {
    /// `true` if this rule's own glob matches the canonical path.
    pub fn matches(&self, path: &CanonicalPath) -> bool {
        self.matcher.is_match(path.folded())
    }
}

/// A rule that was not activated because its variable could not be resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisabledRule {
    /// Rule id.
    pub id: String,
    /// Source file name.
    pub file: String,
    /// Why it is disabled.
    pub reason: String,
}

/// The winning rule for a path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleMatch {
    /// Rule id.
    pub id: Arc<str>,
    /// Category.
    pub category: RuleCategory,
    /// Risk.
    pub risk: Risk,
    /// Whether deleted data is regenerated.
    pub regenerable: bool,
}

/// All active rules, sorted by precedence (highest first).
#[derive(Debug)]
pub struct RuleSet {
    rules: Vec<Rule>,
    set: GlobSet,
    disabled: Vec<DisabledRule>,
}

fn invalid(file: &str, id: &str, message: impl Into<String>) -> RuleError {
    RuleError::Invalid {
        file: file.to_owned(),
        id: id.to_owned(),
        message: message.into(),
    }
}

fn priority_key(r: &Rule) -> (u8, std::cmp::Reverse<Risk>, Arc<str>) {
    let cat = match r.category {
        RuleCategory::Review => 0,
        RuleCategory::SafeToDelete => 1,
    };
    (cat, std::cmp::Reverse(r.risk), r.id.clone())
}

impl RuleSet {
    /// Loads and compiles rule files. Fails on any malformed file or rule.
    pub fn from_sources(
        sources: &[RuleSource<'_>],
        vars: &dyn PathVars,
    ) -> Result<RuleSet, RuleError> {
        let mut rules: Vec<Rule> = Vec::new();
        let mut disabled = Vec::new();
        let mut seen: std::collections::HashMap<String, String> = Default::default();

        for src in sources {
            let raw: RawFile = toml::from_str(src.text).map_err(|e| RuleError::Parse {
                file: src.name.to_owned(),
                message: e.to_string(),
            })?;
            if raw.schema_version != SCHEMA_VERSION {
                return Err(RuleError::SchemaVersion {
                    file: src.name.to_owned(),
                    found: raw.schema_version,
                });
            }
            for r in raw.rules {
                let file = src.name;
                if r.id.is_empty()
                    || !r
                        .id
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
                {
                    return Err(invalid(
                        file,
                        &r.id,
                        "id must be non-empty `[A-Za-z0-9._-]`",
                    ));
                }
                if let Some(first) = seen.insert(r.id.clone(), file.to_owned()) {
                    return Err(RuleError::DuplicateId {
                        file: file.to_owned(),
                        id: r.id,
                        first_file: first,
                    });
                }
                let en = match r.description.en {
                    Some(en) if !en.trim().is_empty() => en,
                    _ => return Err(invalid(file, &r.id, "description.en is required")),
                };
                let parsed = pattern::parse(&r.pattern)
                    .map_err(|m| invalid(file, &r.id, format!("pattern `{}`: {m}", r.pattern)))?;
                let glob_str = match pattern::to_glob(&parsed, vars) {
                    Ok(g) => g,
                    Err(pattern::ExpandError::Unresolved(reason)) => {
                        disabled.push(DisabledRule {
                            id: r.id,
                            file: file.to_owned(),
                            reason,
                        });
                        continue;
                    }
                };
                let glob = GlobBuilder::new(&glob_str)
                    .literal_separator(true)
                    .backslash_escape(false)
                    .build()
                    .map_err(|e| invalid(file, &r.id, format!("pattern `{}`: {e}", r.pattern)))?;
                rules.push(Rule {
                    id: Arc::from(r.id.as_str()),
                    file: file.to_owned(),
                    pattern: r.pattern,
                    glob: glob_str,
                    category: r.category,
                    risk: r.risk,
                    regenerable: r.regenerable,
                    description: Description {
                        en,
                        ja: r.description.ja,
                    },
                    tests: r.tests,
                    matcher: glob.compile_matcher(),
                });
            }
        }

        rules.sort_by_key(priority_key);
        let mut builder = GlobSetBuilder::new();
        for r in &rules {
            let g = GlobBuilder::new(&r.glob)
                .literal_separator(true)
                .backslash_escape(false)
                .build()
                .map_err(|e| invalid(&r.file, &r.id, e.to_string()))?;
            builder.add(g);
        }
        let set = builder
            .build()
            .map_err(|e| invalid("<set>", "<all>", e.to_string()))?;
        Ok(RuleSet {
            rules,
            set,
            disabled,
        })
    }

    /// The bundled Windows rules (`rules/windows/*.toml`).
    pub fn builtin_windows(vars: &dyn PathVars) -> Result<RuleSet, RuleError> {
        Self::from_sources(&builtin::WINDOWS, vars)
    }

    /// Active rules, highest precedence first.
    pub fn rules(&self) -> &[Rule] {
        &self.rules
    }

    /// Rules disabled because a variable could not be resolved.
    pub fn disabled(&self) -> &[DisabledRule] {
        &self.disabled
    }

    /// Index (into [`rules`](Self::rules)) of the winning rule for a path.
    pub fn classify_index(&self, path: &CanonicalPath) -> Option<usize> {
        self.classify_index_folded(&path.folded())
    }

    /// Like [`classify_index`](Self::classify_index) for an already folded path
    /// (`CanonicalPath::folded()`); use this in bulk classification to avoid re-folding.
    pub fn classify_index_folded(&self, folded: &str) -> Option<usize> {
        // Rules are sorted by precedence and `matches` returns ascending indices.
        self.set.matches(folded).first().copied()
    }

    /// Classifies one path.
    pub fn classify(&self, path: &CanonicalPath) -> Option<RuleMatch> {
        self.classify_index(path).map(|i| self.rule_match(i))
    }

    /// Classifies many paths at once (same order as the input).
    pub fn classify_many<'a>(
        &self,
        paths: impl IntoIterator<Item = &'a CanonicalPath>,
    ) -> Vec<Option<RuleMatch>> {
        paths.into_iter().map(|p| self.classify(p)).collect()
    }

    /// The match record for a rule index.
    pub fn rule_match(&self, index: usize) -> RuleMatch {
        let r = &self.rules[index];
        RuleMatch {
            id: r.id.clone(),
            category: r.category,
            risk: r.risk,
            regenerable: r.regenerable,
        }
    }

    /// Runs every active rule's `tests`; returns one message per failure (empty = all pass).
    pub fn check_tests(&self, vars: &dyn PathVars) -> Vec<String> {
        let mut failures = Vec::new();
        for r in &self.rules {
            for t in &r.tests {
                match pattern::resolve_literal(&t.path, vars) {
                    Err(e) => failures.push(format!(
                        "{}: rule `{}`: test `{}`: {e}",
                        r.file, r.id, t.path
                    )),
                    Ok(p) => {
                        let got = r.matches(&p);
                        if got != (t.expect == Expect::Match) {
                            failures.push(format!(
                                "{}: rule `{}`: test `{}`: expected {:?}, glob `{}` {} it",
                                r.file,
                                r.id,
                                t.path,
                                t.expect,
                                r.glob,
                                if got { "matches" } else { "does not match" }
                            ));
                        }
                    }
                }
            }
        }
        failures
    }
}

mod builtin {
    use super::RuleSource;

    macro_rules! win {
        ($f:literal) => {
            RuleSource {
                name: concat!("windows/", $f),
                text: include_str!(concat!("../../../../rules/windows/", $f)),
            }
        };
    }

    pub(super) static WINDOWS: [RuleSource<'static>; 4] = [
        win!("browsers.toml"),
        win!("system-temp.toml"),
        win!("dev-tools.toml"),
        win!("apps.toml"),
    ];
}

#[cfg(test)]
mod tests;
