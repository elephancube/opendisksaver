//! Journal record types: the public vocabulary (actions, outcomes, intents) and the on-disk
//! line format.
//!
//! Every line is one JSON object with `schemaVersion` and a `type` tag. Readers ignore unknown
//! fields and unknown record types, so later versions can add both without breaking older
//! readers (an older reader only loses the information it does not know about).

use serde::{Deserialize, Serialize};

use crate::model::FsId;

/// Version written into every journal line.
pub const SCHEMA_VERSION: u32 = 1;

/// Identifier of one operation (unique across launches: launch stamp + pid + sequence).
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct OperationId(pub String);

impl std::fmt::Display for OperationId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Kind of an operation, and of each item's action.
///
/// An operation's items normally share its kind; a `recycle` operation may carry
/// `permanentDelete` items when the user explicitly allowed it for non-recyclable files
/// (§10.2).
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ActionKind {
    /// Move to the Recycle Bin.
    Recycle,
    /// Delete without the Recycle Bin (only with explicit per-operation consent).
    PermanentDelete,
    /// Make online-only (unpin, `CfSetPinState`).
    Unpin,
    /// Replace a duplicate with a hardlink (§8.3).
    HardlinkReplace,
    /// Undo: restore an item from the Recycle Bin.
    Restore,
}

/// How an operation ended.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EndStatus {
    /// All batches ran.
    Completed,
    /// The user cancelled; remaining batches did not run.
    Cancelled,
    /// Stopped by an error or safety stop (e.g. volume removed, `PreDeleteItem` refusal).
    Aborted,
}

/// Why an item did not run.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum NotRunReason {
    /// The user cancelled the operation.
    Cancelled,
    /// The batch was aborted (safety stop, volume removed, earlier failure).
    Aborted,
}

/// Result of one item.
///
/// A newer app version may add variants; an older reader then treats such an item as having
/// no result (pending), which errs on the side of reporting it.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum Outcome {
    /// Done.
    #[serde(rename_all = "camelCase")]
    Succeeded {
        /// Opaque identity of the item created in the Recycle Bin (`PostDeleteItem`'s
        /// `psiNewlyCreated` parsing name, e.g. the `$R…` path), used to undo. `None` when
        /// nothing went to the Recycle Bin.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        recycle_id: Option<String>,
    },
    /// Dry run: re-validation passed and the item would have been processed.
    Simulated,
    /// Not processed by decision (e.g. changed since the scan, denylisted, in use).
    #[serde(rename_all = "camelCase")]
    Skipped {
        /// Stable machine-readable reason code (camelCase, mapped to UI text by the caller).
        reason: String,
    },
    /// Attempted and failed.
    #[serde(rename_all = "camelCase")]
    Failed {
        /// OS error code (`HRESULT` or Win32 error; `errno` on other platforms).
        code: u32,
        /// Optional short message. Must not contain paths (privacy, §13).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    /// Not attempted because the batch stopped first.
    #[serde(rename_all = "camelCase")]
    NotRun {
        /// Why.
        reason: NotRunReason,
    },
}

/// One item as written in a batch's intent, before anything is executed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntentItem {
    /// What will be done to the item.
    pub action: ActionKind,
    /// Display path (what the user saw).
    pub path: String,
    /// Canonical form (volume GUID + path, §7.2) when available.
    pub canonical: Option<String>,
    /// Logical size in bytes at scan time.
    pub size: u64,
    /// File ID (`None` or [`FsId::UNKNOWN`] when unknown / not trusted).
    pub fs_id: Option<FsId>,
    /// Volume serial number.
    pub volume_serial: Option<u64>,
    /// Related path or identity: for `hardlinkReplace` the file the item is linked to; for
    /// `restore` the Recycle Bin identity being restored.
    pub related: Option<String>,
}

// ---------------------------------------------------------------------------------------------
// On-disk lines
// ---------------------------------------------------------------------------------------------

/// One JSON line: the schema version plus a tagged record.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Line {
    pub schema_version: u32,
    #[serde(flatten)]
    pub record: Record,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub(crate) enum Record {
    OpStart(OpStartLine),
    Intent(IntentLine),
    Result(ResultLine),
    OpEnd(OpEndLine),
    Ack(AckLine),
    /// A record type written by a newer version; ignored.
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct OpStartLine {
    pub op: OperationId,
    pub ts: i64,
    pub kind: ActionKind,
    pub dry_run: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct IntentLine {
    pub op: OperationId,
    pub batch: u32,
    pub item: u32,
    pub ts: i64,
    pub action: ActionKind,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canonical: Option<String>,
    pub size: u64,
    /// 32 lowercase hex digits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fs_id: Option<String>,
    /// 16 lowercase hex digits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume_serial: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub related: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ResultLine {
    pub op: OperationId,
    pub batch: u32,
    pub item: u32,
    pub ts: i64,
    pub outcome: Outcome,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct OpEndLine {
    pub op: OperationId,
    pub ts: i64,
    pub status: EndStatus,
}

/// "The user has been told that this incomplete operation exists" (see `Journal::acknowledge`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AckLine {
    pub op: OperationId,
    pub ts: i64,
}

impl IntentLine {
    pub(crate) fn new(op: &OperationId, batch: u32, item: u32, ts: i64, it: &IntentItem) -> Self {
        Self {
            op: op.clone(),
            batch,
            item,
            ts,
            action: it.action,
            path: it.path.clone(),
            canonical: it.canonical.clone(),
            size: it.size,
            fs_id: it
                .fs_id
                .filter(|id| *id != FsId::UNKNOWN)
                .map(|id| format!("{:032x}", id.0)),
            volume_serial: it.volume_serial.map(|s| format!("{s:016x}")),
            related: it.related.clone(),
        }
    }

    /// Back to the public form. Malformed hex ids become `None` (they are informational in
    /// history; dropping the whole item would hide it from the user).
    pub(crate) fn to_item(&self) -> IntentItem {
        IntentItem {
            action: self.action,
            path: self.path.clone(),
            canonical: self.canonical.clone(),
            size: self.size,
            fs_id: self
                .fs_id
                .as_deref()
                .and_then(|h| u128::from_str_radix(h, 16).ok())
                .map(FsId),
            volume_serial: self
                .volume_serial
                .as_deref()
                .and_then(|h| u64::from_str_radix(h, 16).ok()),
            related: self.related.clone(),
        }
    }
}

impl Line {
    pub(crate) fn new(record: Record) -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            record,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip(rec: Record) -> Record {
        let s = serde_json::to_string(&Line::new(rec)).unwrap();
        serde_json::from_str::<Line>(&s).unwrap().record
    }

    #[test]
    fn intent_line_shape() {
        let item = IntentItem {
            action: ActionKind::Recycle,
            path: r"C:\Users\a\x.tmp".into(),
            canonical: Some(r"\\?\Volume{1}\users\a\x.tmp".into()),
            size: 42,
            fs_id: Some(FsId(0x0001_0000_0000_1234)),
            volume_serial: Some(0xABCD_1234),
            related: None,
        };
        let op = OperationId("op".into());
        let line = Line::new(Record::Intent(IntentLine::new(&op, 0, 7, 5, &item)));
        let s = serde_json::to_string(&line).unwrap();
        assert!(s.starts_with(r#"{"schemaVersion":1,"type":"intent","op":"op","batch":0"#));
        assert!(s.contains(r#""fsId":"00000000000000000001000000001234""#));
        assert!(s.contains(r#""volumeSerial":"00000000abcd1234""#));
        assert!(!s.contains("related"));
        let Record::Intent(back) = roundtrip(line.record) else {
            panic!("not intent")
        };
        assert_eq!(back.to_item(), item);
    }

    #[test]
    fn outcome_shapes() {
        let s = serde_json::to_string(&Outcome::Succeeded {
            recycle_id: Some("$R1".into()),
        })
        .unwrap();
        assert_eq!(s, r#"{"status":"succeeded","recycleId":"$R1"}"#);
        let s = serde_json::to_string(&Outcome::NotRun {
            reason: NotRunReason::Cancelled,
        })
        .unwrap();
        assert_eq!(s, r#"{"status":"notRun","reason":"cancelled"}"#);
        let s = serde_json::to_string(&Outcome::Simulated).unwrap();
        assert_eq!(s, r#"{"status":"simulated"}"#);
    }

    #[test]
    fn unknown_type_and_fields_are_tolerated() {
        let l: Line =
            serde_json::from_str(r#"{"schemaVersion":9,"type":"fancyNewThing","x":1}"#).unwrap();
        assert!(matches!(l.record, Record::Unknown));
        let l: Line = serde_json::from_str(
            r#"{"schemaVersion":2,"type":"ack","op":"a","ts":1,"future":{"k":[1,2]}}"#,
        )
        .unwrap();
        assert!(matches!(l.record, Record::Ack(_)));
    }

    #[test]
    fn unknown_fs_id_is_not_written() {
        let item = IntentItem {
            action: ActionKind::Unpin,
            path: "p".into(),
            canonical: None,
            size: 0,
            fs_id: Some(FsId::UNKNOWN),
            volume_serial: None,
            related: None,
        };
        let l = IntentLine::new(&OperationId("o".into()), 0, 0, 0, &item);
        assert!(l.fs_id.is_none());
    }
}
