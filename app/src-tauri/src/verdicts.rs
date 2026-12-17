//! Verdicts for a completed scan (plan M3-04): gathers the platform inputs (system locations,
//! sync folders, rules), classifies the aggregated tree and precomputes the summary and the
//! rule groups. Runs on the scan worker thread right after aggregation.

use std::path::Path;
use std::sync::atomic::AtomicU64;

use ods_core::aggregate::AggregatedTree;
use ods_core::canon::CanonicalPath;
use ods_core::cloud::{DiscoveryWarning, SyncRoots};
use ods_core::denylist::Denylist;
use ods_core::model::{FileTime, UNIX_EPOCH_FILETIME};
use ods_core::rules::{PathVars, RuleSet};
use ods_core::scan::CancelToken;
use ods_core::settings::ReviewCondition;
use ods_core::verdict::{
    Classification, ClassifyError, ClassifyInput, RuleGroups, VerdictSummary, classify,
    rule_groups, summarize,
};

/// Volume key used when the scan root cannot be canonicalized: not a `{GUID}`, so the
/// denylist denies (`Keep`s) the whole tree.
const UNKNOWN_VOLUME: &str = "unknown";

/// Platform inputs of one classification.
pub struct Prepared {
    /// Canonical path of the scan root.
    pub root: CanonicalPath,
    pub denylist: Denylist,
    pub sync_roots: SyncRoots,
    pub sync_warnings: Vec<DiscoveryWarning>,
    pub rules: RuleSet,
}

/// Source of the platform inputs; mockable for tests.
pub trait ClassifyEnv: Send + Sync {
    /// Gathers the inputs for a scan of `mount` (a volume root like `C:\`).
    fn prepare(&self, mount: &Path) -> Prepared;
}

/// No variables resolve (rules anchored at variables are disabled).
struct NoVars;

impl PathVars for NoVars {
    fn resolve(&self, _name: &str) -> Option<CanonicalPath> {
        None
    }
}

fn empty_rules() -> RuleSet {
    RuleSet::from_sources(&[], &NoVars).expect("an empty rule set always loads")
}

/// The real platform: Known Folders and `ProfileList` for the denylist, sync folders from the
/// registry / environment / Dropbox settings, the bundled Windows rules. Off Windows nothing
/// is known yet, so everything is `Keep` (denylist fail-safe).
pub struct PlatformEnv;

impl ClassifyEnv for PlatformEnv {
    #[cfg(windows)]
    fn prepare(&self, mount: &Path) -> Prepared {
        use ods_core::cloud::CloudState;
        let loc = ods_win::canon::system_locations();
        let root = ods_win::canon::canonicalize(mount).unwrap_or_else(|e| {
            tracing::warn!("cannot canonicalize the scan root: {e}; denying the whole scan");
            CanonicalPath::new(UNKNOWN_VOLUME, "")
        });
        let discovery = ods_win::cloud::WinCloudState.discover_sync_roots();
        let vars = ods_win::path_vars::WinPathVars::new(&loc);
        let rules = RuleSet::builtin_windows(&vars).unwrap_or_else(|e| {
            tracing::error!("bundled rules failed to load: {e}");
            empty_rules()
        });
        for d in rules.disabled() {
            tracing::info!("rule {} disabled: {}", d.id, d.reason);
        }
        Prepared {
            root,
            denylist: Denylist::new(&loc),
            sync_roots: SyncRoots::new(discovery.roots),
            sync_warnings: discovery.warnings,
            rules,
        }
    }

    #[cfg(not(windows))]
    fn prepare(&self, _mount: &Path) -> Prepared {
        // TODO(macOS): system locations, File Provider sync roots and macOS rules.
        Prepared {
            root: CanonicalPath::new(UNKNOWN_VOLUME, ""),
            denylist: Denylist::new(&ods_core::denylist::SystemLocations::default()),
            sync_roots: SyncRoots::default(),
            sync_warnings: Vec::new(),
            rules: empty_rules(),
        }
    }
}

/// Verdicts of one scan with the precomputed aggregates.
#[derive(Debug)]
pub struct VerdictData {
    pub classification: Classification,
    pub summary: VerdictSummary,
    pub groups: RuleGroups,
    /// Inputs of the classification, kept for the action pipeline (selection gates and
    /// re-validation use the same root, denylist and sync folders).
    pub root: CanonicalPath,
    pub denylist: Denylist,
    pub sync_roots: SyncRoots,
}

/// Current time as FILETIME.
pub fn now_filetime() -> FileTime {
    let d = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    ods_core::model::filetime_from_unix(
        i64::try_from(d.as_secs()).unwrap_or(i64::MAX),
        d.subsec_nanos(),
    )
    .max(UNIX_EPOCH_FILETIME)
}

/// Classifies `tree` scanned at `mount`.
pub fn run(
    env: &dyn ClassifyEnv,
    tree: &AggregatedTree,
    mount: &Path,
    review: ReviewCondition,
    cancel: &CancelToken,
) -> Result<VerdictData, ClassifyError> {
    let started = std::time::Instant::now();
    let p = env.prepare(mount);
    let prepared_ms = started.elapsed().as_millis();
    let classification = classify(
        &ClassifyInput {
            tree,
            root: &p.root,
            denylist: &p.denylist,
            sync_roots: &p.sync_roots,
            sync_warnings: &p.sync_warnings,
            rules: &p.rules,
            review,
            now: now_filetime(),
        },
        cancel,
        &AtomicU64::new(0),
    )?;
    let summary = summarize(tree, &classification);
    let groups = rule_groups(tree, &classification);
    tracing::info!(
        nodes = tree.len(),
        prepare_ms = prepared_ms,
        total_ms = started.elapsed().as_millis(),
        sync_roots = p.sync_roots.roots().len(),
        rules = p.rules.rules().len(),
        "classified scan"
    );
    Ok(VerdictData {
        classification,
        summary,
        groups,
        root: p.root,
        denylist: p.denylist,
        sync_roots: p.sync_roots,
    })
}

#[cfg(test)]
pub mod test_env {
    use super::*;
    use ods_core::denylist::SystemLocations;

    /// Volume `{t}`: nothing denied but the root and `{t}/Windows`; no sync folders; no rules
    /// except `**/node_modules/**` (SafeToDelete).
    pub struct MockEnv;

    pub const VOLUME: &str = "{00000000-0000-0000-0000-00000000000f}";

    const RULES: &str = r#"
schema_version = 1
[[rule]]
id = "t.nm"
pattern = "**/node_modules/**"
category = "SafeToDelete"
risk = "low"
regenerable = true
description = { en = "npm packages", ja = "npm パッケージ" }
"#;

    impl ClassifyEnv for MockEnv {
        fn prepare(&self, _mount: &Path) -> Prepared {
            let c = |rel: &str| CanonicalPath::new(VOLUME, rel);
            let loc = SystemLocations {
                windows: Some(c("Windows")),
                program_files: Some(c("Program Files")),
                program_files_x86: Some(c("Program Files (x86)")),
                program_data: Some(c("ProgramData")),
                other_profiles: Some(vec![]),
                ..SystemLocations::default()
            };
            Prepared {
                root: c(""),
                denylist: Denylist::new(&loc),
                sync_roots: SyncRoots::default(),
                sync_warnings: vec![],
                rules: RuleSet::from_sources(
                    &[ods_core::rules::RuleSource {
                        name: "t.toml",
                        text: RULES,
                    }],
                    &NoVars,
                )
                .unwrap(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn platform_env_prepares_without_failing() {
        // Read-only: Known Folders, registry, environment, Dropbox settings.
        let p = PlatformEnv.prepare(Path::new(if cfg!(windows) { "C:\\" } else { "/" }));
        assert!(!p.root.volume().is_empty());
        if cfg!(windows) {
            assert!(!p.rules.rules().is_empty());
        }
    }

    #[test]
    fn now_is_after_2020() {
        assert!(now_filetime() > ods_core::model::filetime_from_unix(1_577_836_800, 0));
    }
}
