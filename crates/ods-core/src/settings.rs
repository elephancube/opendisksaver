//! Persisted user settings (spec 13): the model, defaults, schema migration and validation.
//!
//! This module is pure (no file I/O); the app crate reads and writes `settings.json`.
//! Loading is forgiving: every field has a default, unknown fields are ignored, and
//! out-of-range values are clamped by [`Settings::sanitize`]. Only text that is not a JSON
//! object, or a field of the wrong type, is an error (the caller treats it as a corrupt file).
//!
//! Sizes are 1024-based (the spec's "10 GB" is 10 GiB).

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use ts_rs::TS;

/// Schema version written to new files. Older versions are migrated by [`migrate`].
pub const CURRENT_SCHEMA_VERSION: u32 = 1;

const KIB: u64 = 1024;
const MIB: u64 = KIB * 1024;
const GIB: u64 = MIB * 1024;
const TIB: u64 = GIB * 1024;

/// Placeholder in AI URL templates that is replaced by the percent-encoded question (spec 11).
pub const AI_QUERY_PLACEHOLDER: &str = "{query}";

const MAX_AI_TEMPLATES: usize = 20;
const MAX_AI_NAME_CHARS: usize = 64;
const MAX_AI_URL_CHARS: usize = 2048;

/// UI language choice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
#[ts(export)]
pub enum LanguageSetting {
    /// Follow the OS language.
    #[default]
    System,
    /// English.
    En,
    /// Japanese.
    Ja,
}

/// Condition for the `Review` verdict (spec 7.1 item 5): both must hold.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(default)]
#[ts(export)]
pub struct ReviewCondition {
    /// Minimum days since the last modification.
    pub min_age_days: u32,
    /// Minimum size in bytes.
    pub min_size_bytes: u64,
}

impl Default for ReviewCondition {
    fn default() -> Self {
        Self {
            min_age_days: 365,
            min_size_bytes: GIB,
        }
    }
}

/// Operations above either threshold need a typed confirmation (spec 10.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(default)]
#[ts(export)]
pub struct BulkThresholds {
    /// More than this many items needs confirmation.
    pub count: u64,
    /// More than this many bytes needs confirmation.
    pub bytes: u64,
}

impl Default for BulkThresholds {
    fn default() -> Self {
        Self {
            count: 1000,
            bytes: 10 * GIB,
        }
    }
}

/// A named "Ask AI" URL template; `{query}` is replaced by the encoded question (spec 11).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct AiTemplate {
    /// Display name.
    pub name: String,
    /// URL containing [`AI_QUERY_PLACEHOLDER`].
    pub url: String,
}

fn default_ai_templates() -> Vec<AiTemplate> {
    [
        ("ChatGPT", "https://chatgpt.com/?q={query}"),
        ("Claude", "https://claude.ai/new?q={query}"),
        (
            "Google AI Mode",
            "https://www.google.com/search?udm=50&q={query}",
        ),
    ]
    .into_iter()
    .map(|(name, url)| AiTemplate {
        name: name.into(),
        url: url.into(),
    })
    .collect()
}

/// All persisted settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(default)]
#[ts(export)]
pub struct Settings {
    /// File format version.
    pub schema_version: u32,
    /// UI language.
    pub language: LanguageSetting,
    /// `Review` verdict condition.
    pub review: ReviewCondition,
    /// Typed-confirmation thresholds for bulk operations.
    pub bulk: BulkThresholds,
    /// Duplicate detection ignores files smaller than this (bytes). Default 1 MiB: smaller
    /// duplicates free little space but dominate hashing time.
    pub duplicate_min_size_bytes: u64,
    /// Record what would happen without changing any file (spec 10.3). Release builds are
    /// forced into dry-run until the cloud features are done; see the app's `dry_run_forced`.
    pub dry_run: bool,
    /// "Ask AI" templates. A missing field gets the spec defaults; an explicit list is kept.
    pub ai_templates: Vec<AiTemplate>,
    /// The user has accepted the first-use notice that "Ask AI" sends file information to
    /// the chosen AI service (spec 11).
    pub ai_consent: bool,
    /// "Ask AI" sends only the file name instead of the full path (spec 11).
    pub ai_file_name_only: bool,
    /// Journal entries older than this many days may be deleted (spec 10.4).
    pub journal_retention_days: u32,
    /// After "make online-only", how long (minutes) the app follows whether the cloud
    /// service has freed the files (spec 9.3, default 5).
    pub online_only_follow_up_minutes: u32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            schema_version: CURRENT_SCHEMA_VERSION,
            language: LanguageSetting::System,
            review: ReviewCondition::default(),
            bulk: BulkThresholds::default(),
            duplicate_min_size_bytes: MIB,
            dry_run: false,
            ai_templates: default_ai_templates(),
            ai_consent: false,
            ai_file_name_only: false,
            journal_retention_days: 90,
            online_only_follow_up_minutes: 5,
        }
    }
}

/// Settings could not be read.
#[derive(Debug, thiserror::Error)]
pub enum SettingsError {
    /// Not valid JSON, not an object, or a field has the wrong type.
    #[error("settings file is not valid: {0}")]
    Invalid(String),
}

impl Settings {
    /// Timing of the "make online-only" follow-up (spec 9.3): the configured total, with the
    /// default first delay and interval.
    pub fn follow_up_config(&self) -> crate::online_only::PollConfig {
        crate::online_only::PollConfig {
            total: std::time::Duration::from_secs(
                u64::from(self.online_only_follow_up_minutes.clamp(1, 120)) * 60,
            ),
            ..Default::default()
        }
    }

    /// Parses, migrates and sanitizes settings text.
    pub fn from_json_str(text: &str) -> Result<Self, SettingsError> {
        let value: Value =
            serde_json::from_str(text).map_err(|e| SettingsError::Invalid(e.to_string()))?;
        Self::from_json_value(value)
    }

    /// Migrates and sanitizes an already parsed value.
    pub fn from_json_value(value: Value) -> Result<Self, SettingsError> {
        let Value::Object(map) = value else {
            return Err(SettingsError::Invalid("not a JSON object".into()));
        };
        let migrated = migrate(map);
        let mut settings: Self = serde_json::from_value(Value::Object(migrated))
            .map_err(|e| SettingsError::Invalid(e.to_string()))?;
        settings.sanitize();
        Ok(settings)
    }

    /// Pretty JSON for the settings file.
    pub fn to_json_string(&self) -> String {
        serde_json::to_string_pretty(self).expect("settings serialize")
    }

    /// Clamps every value into its valid range and drops invalid AI templates.
    pub fn sanitize(&mut self) {
        self.schema_version = CURRENT_SCHEMA_VERSION;
        self.review.min_age_days = self.review.min_age_days.min(36_500);
        self.review.min_size_bytes = self.review.min_size_bytes.min(TIB);
        self.bulk.count = self.bulk.count.clamp(1, 10_000_000);
        self.bulk.bytes = self.bulk.bytes.clamp(MIB, 100 * TIB);
        self.duplicate_min_size_bytes = self.duplicate_min_size_bytes.clamp(1, TIB);
        self.journal_retention_days = self.journal_retention_days.clamp(1, 3650);
        self.online_only_follow_up_minutes = self.online_only_follow_up_minutes.clamp(1, 120);

        let mut kept = Vec::new();
        for mut tpl in std::mem::take(&mut self.ai_templates) {
            tpl.name = tpl.name.trim().to_owned();
            tpl.url = tpl.url.trim().to_owned();
            let ok = !tpl.name.is_empty()
                && tpl.name.chars().count() <= MAX_AI_NAME_CHARS
                && tpl.url.chars().count() <= MAX_AI_URL_CHARS
                && tpl.url.contains(AI_QUERY_PLACEHOLDER)
                && tpl.url.starts_with("https://");
            if ok && kept.len() < MAX_AI_TEMPLATES {
                kept.push(tpl);
            }
        }
        self.ai_templates = kept;
    }
}

/// Upgrades a settings object to [`CURRENT_SCHEMA_VERSION`], one version at a time.
///
/// A missing `schema_version` counts as 0. A newer version than this build knows is left
/// as is (unknown fields are ignored on load).
pub fn migrate(mut map: Map<String, Value>) -> Map<String, Value> {
    let mut version = map
        .get("schema_version")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    while version < u64::from(CURRENT_SCHEMA_VERSION) {
        map = match version {
            0 => migrate_v0_to_v1(map),
            _ => unreachable!("every older version has a migration"),
        };
        version += 1;
    }
    map
}

/// v0 (pre-release) kept the thresholds as flat keys; v1 nests them.
fn migrate_v0_to_v1(mut old: Map<String, Value>) -> Map<String, Value> {
    let mut take = |key: &str| old.remove(key);
    let mut out = Map::new();
    if let Some(v) = take("language") {
        out.insert("language".into(), v);
    }
    if let Some(v) = take("dry_run") {
        out.insert("dry_run".into(), v);
    }
    let mut review = Map::new();
    if let Some(v) = take("review_age_days") {
        review.insert("min_age_days".into(), v);
    }
    if let Some(v) = take("review_size_bytes") {
        review.insert("min_size_bytes".into(), v);
    }
    let mut bulk = Map::new();
    if let Some(v) = take("bulk_count") {
        bulk.insert("count".into(), v);
    }
    if let Some(v) = take("bulk_bytes") {
        bulk.insert("bytes".into(), v);
    }
    if !review.is_empty() {
        out.insert("review".into(), Value::Object(review));
    }
    if !bulk.is_empty() {
        out.insert("bulk".into(), Value::Object(bulk));
    }
    // Everything else (templates, retention, ...) keeps its name.
    for (k, v) in old {
        out.entry(k).or_insert(v);
    }
    out.insert("schema_version".into(), json!(1));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_the_spec() {
        let s = Settings::default();
        assert_eq!(s.schema_version, 1);
        assert_eq!(s.language, LanguageSetting::System);
        assert_eq!(s.review.min_age_days, 365);
        assert_eq!(s.review.min_size_bytes, 1 << 30);
        assert_eq!(s.bulk.count, 1000);
        assert_eq!(s.bulk.bytes, 10 << 30);
        assert_eq!(s.duplicate_min_size_bytes, 1 << 20);
        assert!(!s.dry_run);
        assert_eq!(s.journal_retention_days, 90);
        assert_eq!(s.online_only_follow_up_minutes, 5);
        assert_eq!(
            s.follow_up_config().total,
            std::time::Duration::from_secs(300)
        );
        assert_eq!(s.ai_templates.len(), 3);
        assert!(
            s.ai_templates
                .iter()
                .all(|t| t.url.contains(AI_QUERY_PLACEHOLDER))
        );
    }

    #[test]
    fn defaults_survive_a_roundtrip_and_are_already_valid() {
        let s = Settings::default();
        let mut sanitized = s.clone();
        sanitized.sanitize();
        assert_eq!(s, sanitized);
        assert_eq!(Settings::from_json_str(&s.to_json_string()).unwrap(), s);
    }

    #[test]
    fn empty_object_gives_defaults() {
        assert_eq!(Settings::from_json_str("{}").unwrap(), Settings::default());
    }

    #[test]
    fn partial_json_keeps_other_defaults() {
        let s = Settings::from_json_str(
            r#"{"schema_version":1,"language":"ja","review":{"min_age_days":30},"dry_run":true}"#,
        )
        .unwrap();
        assert_eq!(s.language, LanguageSetting::Ja);
        assert_eq!(s.review.min_age_days, 30);
        assert_eq!(s.review.min_size_bytes, 1 << 30);
        assert!(s.dry_run);
        assert_eq!(s.bulk, BulkThresholds::default());
    }

    #[test]
    fn unknown_fields_are_ignored() {
        let s = Settings::from_json_str(
            r#"{"schema_version":1,"future":{"x":1},"review":{"min_age_days":10,"other":true}}"#,
        )
        .unwrap();
        assert_eq!(s.review.min_age_days, 10);
    }

    #[test]
    fn explicit_empty_template_list_is_kept() {
        let s = Settings::from_json_str(r#"{"ai_templates":[]}"#).unwrap();
        assert!(s.ai_templates.is_empty());
    }

    #[test]
    fn invalid_templates_are_dropped() {
        let s = Settings::from_json_str(
            r#"{"ai_templates":[
                {"name":"ok","url":"https://x.test/?q={query}"},
                {"name":"","url":"https://x.test/?q={query}"},
                {"name":"no placeholder","url":"https://x.test/"},
                {"name":"js","url":"javascript:{query}"},
                {"name":"plain http","url":"http://x.test/?q={query}"}
            ]}"#,
        )
        .unwrap();
        assert_eq!(s.ai_templates.len(), 1);
        assert_eq!(s.ai_templates[0].name, "ok");
    }

    #[test]
    fn ask_ai_consent_is_off_by_default_and_persists() {
        assert!(!Settings::default().ai_consent);
        assert!(!Settings::default().ai_file_name_only);
        let s = Settings::from_json_str(r#"{"ai_consent":true,"ai_file_name_only":true}"#).unwrap();
        assert!(s.ai_consent && s.ai_file_name_only);
        assert_eq!(Settings::from_json_str(&s.to_json_string()).unwrap(), s);
    }

    #[test]
    fn out_of_range_values_are_clamped() {
        let s = Settings::from_json_str(
            r#"{"review":{"min_age_days":4000000000,"min_size_bytes":18446744073709551615},
                "bulk":{"count":0,"bytes":0},"duplicate_min_size_bytes":0,
                "journal_retention_days":0,"online_only_follow_up_minutes":0}"#,
        )
        .unwrap();
        assert_eq!(s.online_only_follow_up_minutes, 1);
        assert_eq!(s.review.min_age_days, 36_500);
        assert_eq!(s.review.min_size_bytes, 1 << 40);
        assert_eq!(s.bulk.count, 1);
        assert_eq!(s.bulk.bytes, 1 << 20);
        assert_eq!(s.duplicate_min_size_bytes, 1);
        assert_eq!(s.journal_retention_days, 1);
        let mut big = Settings {
            journal_retention_days: u32::MAX,
            online_only_follow_up_minutes: u32::MAX,
            ..Settings::default()
        };
        big.sanitize();
        assert_eq!(big.journal_retention_days, 3650);
        assert_eq!(big.online_only_follow_up_minutes, 120);
    }

    #[test]
    fn migrates_a_synthetic_v0_file() {
        let s = Settings::from_json_str(
            r#"{"language":"en","review_age_days":200,"review_size_bytes":5000000,
                "bulk_count":50,"bulk_bytes":123456789,"dry_run":true,
                "journal_retention_days":30}"#,
        )
        .unwrap();
        assert_eq!(s.schema_version, 1);
        assert_eq!(s.language, LanguageSetting::En);
        assert_eq!(s.review.min_age_days, 200);
        assert_eq!(s.review.min_size_bytes, 5_000_000);
        assert_eq!(s.bulk.count, 50);
        assert_eq!(s.bulk.bytes, 123_456_789);
        assert!(s.dry_run);
        assert_eq!(s.journal_retention_days, 30);
        assert_eq!(s.duplicate_min_size_bytes, 1 << 20);
    }

    #[test]
    fn newer_schema_versions_load_with_known_fields() {
        let s = Settings::from_json_str(r#"{"schema_version":99,"language":"ja"}"#).unwrap();
        assert_eq!(s.language, LanguageSetting::Ja);
        assert_eq!(s.schema_version, 1);
    }

    #[test]
    fn garbage_is_an_error() {
        assert!(Settings::from_json_str("not json").is_err());
        assert!(Settings::from_json_str("[1,2]").is_err());
        assert!(Settings::from_json_str("").is_err());
        assert!(Settings::from_json_str(r#"{"language":"fr"}"#).is_err());
        assert!(Settings::from_json_str(r#"{"dry_run":"yes"}"#).is_err());
    }
}
