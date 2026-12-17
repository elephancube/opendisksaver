//! Packed per-node verdict: 2 bytes per node.
//!
//! Layout of the `u16`: bits 0–2 verdict, bits 3–5 reason kind, bits 6–15 payload (deny
//! reason, sync root or rule index). The all-zero code is `Unclassified` without a reason.

use crate::cloud::SyncRootIndex;
use crate::denylist::DenyReason;

use super::Verdict;

/// Largest number of rules a classification can reference (10-bit payload).
pub const MAX_RULES: usize = PAYLOAD_MAX as usize;

const PAYLOAD_MAX: u16 = (1 << 10) - 1;
/// Payload for a sync root whose index does not fit (more than 1022 roots): reason kept,
/// root unknown.
const ROOT_OVERFLOW: u16 = PAYLOAD_MAX;

/// Why a node got its verdict (decoded [`VerdictCode`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Reason {
    /// No rule or condition applies (`Unclassified`).
    None,
    /// On the system denylist (§7.2).
    Denied(DenyReason),
    /// Inside an unregistered sync folder (§9.5); the root if known.
    UnregisteredSyncFolder(Option<SyncRootIndex>),
    /// Inside a registered sync root (§7.1 step 3); the root if known.
    SyncFolder(Option<SyncRootIndex>),
    /// Cloud placeholder markers on the node or a folder above it.
    CloudPlaceholder,
    /// A rule matched: index into [`Classification::rules`](super::Classification::rules).
    Rule(usize),
    /// The review condition (old and large) matched.
    ReviewCondition,
    /// Synthetic row of a folder-only scan.
    NotIndividuallyScanned,
}

/// Packed verdict and reason of one node.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct VerdictCode(pub(super) u16);

/// Kind 0 is "no reason" (`Unclassified`).
const KIND_DENIED: u16 = 1;
const KIND_UNREGISTERED: u16 = 2;
const KIND_SYNC: u16 = 3;
const KIND_CLOUD: u16 = 4;
const KIND_RULE: u16 = 5;
const KIND_REVIEW: u16 = 6;
const KIND_SYNTHETIC: u16 = 7;

/// Deny reasons in payload order. Append only (codes are not persisted, but keep it stable).
const DENY_REASONS: [DenyReason; 19] = [
    DenyReason::VolumeRoot,
    DenyReason::NetworkLocation,
    DenyReason::UnknownVolume,
    DenyReason::SystemLocationsUnknown,
    DenyReason::RecycleBin,
    DenyReason::SystemVolumeInformation,
    DenyReason::PagingFile,
    DenyReason::NtfsMetafile,
    DenyReason::SystemFolder,
    DenyReason::BootVolumeRootEntry,
    DenyReason::BootFolder,
    DenyReason::UnresolvedShortName,
    DenyReason::OtherUserProfile,
    DenyReason::ProfileFolder,
    DenyReason::SystemRoot,
    DenyReason::ProgramFiles,
    DenyReason::ProgramData,
    DenyReason::ContainsProtected,
    DenyReason::NoKnownName,
];

const fn deny_index(r: DenyReason) -> u16 {
    // Exhaustive: a new reason fails to compile here until it is added to `DENY_REASONS`.
    match r {
        DenyReason::VolumeRoot => 0,
        DenyReason::NetworkLocation => 1,
        DenyReason::UnknownVolume => 2,
        DenyReason::SystemLocationsUnknown => 3,
        DenyReason::RecycleBin => 4,
        DenyReason::SystemVolumeInformation => 5,
        DenyReason::PagingFile => 6,
        DenyReason::NtfsMetafile => 7,
        DenyReason::SystemFolder => 8,
        DenyReason::BootVolumeRootEntry => 9,
        DenyReason::BootFolder => 10,
        DenyReason::UnresolvedShortName => 11,
        DenyReason::OtherUserProfile => 12,
        DenyReason::ProfileFolder => 13,
        DenyReason::SystemRoot => 14,
        DenyReason::ProgramFiles => 15,
        DenyReason::ProgramData => 16,
        DenyReason::ContainsProtected => 17,
        DenyReason::NoKnownName => 18,
    }
}

const fn verdict_bits(v: Verdict) -> u16 {
    match v {
        Verdict::Unclassified => 0,
        Verdict::OnlineOnlyCandidate => 1,
        Verdict::SafeToDelete => 2,
        Verdict::Review => 3,
        Verdict::Keep => 4,
    }
}

const fn root_payload(i: SyncRootIndex) -> u16 {
    if i < ROOT_OVERFLOW { i } else { ROOT_OVERFLOW }
}

impl VerdictCode {
    /// `Unclassified`, no reason.
    pub const UNCLASSIFIED: Self = Self(0);

    const fn pack(v: Verdict, kind: u16, payload: u16) -> Self {
        Self(verdict_bits(v) | (kind << 3) | (payload << 6))
    }

    /// `Keep` because of the denylist.
    pub const fn denied(r: DenyReason) -> Self {
        Self::pack(Verdict::Keep, KIND_DENIED, deny_index(r))
    }

    /// `Keep` inside an unregistered sync folder.
    pub const fn unregistered_sync(root: SyncRootIndex) -> Self {
        Self::pack(Verdict::Keep, KIND_UNREGISTERED, root_payload(root))
    }

    /// `Keep` inside a registered sync root (M3: before the cloud state is known).
    pub const fn sync_folder(root: SyncRootIndex) -> Self {
        Self::pack(Verdict::Keep, KIND_SYNC, root_payload(root))
    }

    /// `Keep` because of cloud placeholder markers.
    pub const CLOUD_PLACEHOLDER: Self = Self::pack(Verdict::Keep, KIND_CLOUD, 0);

    /// `Review` by the review condition.
    pub const REVIEW_CONDITION: Self = Self::pack(Verdict::Review, KIND_REVIEW, 0);

    /// `Keep`: synthetic row of a folder-only scan.
    pub const NOT_INDIVIDUALLY_SCANNED: Self = Self::pack(Verdict::Keep, KIND_SYNTHETIC, 0);

    /// The verdict of rule `index` (`< MAX_RULES`) whose category gives `verdict`.
    pub const fn rule(verdict: Verdict, index: usize) -> Self {
        assert!(index < MAX_RULES, "rule index out of range");
        Self::pack(verdict, KIND_RULE, index as u16)
    }

    /// The verdict.
    pub const fn verdict(self) -> Verdict {
        match self.0 & 0b111 {
            1 => Verdict::OnlineOnlyCandidate,
            2 => Verdict::SafeToDelete,
            3 => Verdict::Review,
            4 => Verdict::Keep,
            _ => Verdict::Unclassified,
        }
    }

    const fn kind(self) -> u16 {
        (self.0 >> 3) & 0b111
    }

    const fn payload(self) -> u16 {
        self.0 >> 6
    }

    /// The reason.
    pub fn reason(self) -> Reason {
        let p = self.payload();
        let root = || (p != ROOT_OVERFLOW).then_some(p);
        match self.kind() {
            KIND_DENIED => Reason::Denied(
                DENY_REASONS
                    .get(usize::from(p))
                    .copied()
                    .unwrap_or(DenyReason::NoKnownName),
            ),
            KIND_UNREGISTERED => Reason::UnregisteredSyncFolder(root()),
            KIND_SYNC => Reason::SyncFolder(root()),
            KIND_CLOUD => Reason::CloudPlaceholder,
            KIND_RULE => Reason::Rule(usize::from(p)),
            KIND_REVIEW => Reason::ReviewCondition,
            KIND_SYNTHETIC => Reason::NotIndividuallyScanned,
            _ => Reason::None,
        }
    }

    /// The rule index if the verdict came from a rule.
    pub const fn rule_index(self) -> Option<usize> {
        if self.kind() == KIND_RULE {
            Some(self.payload() as usize)
        } else {
            None
        }
    }

    /// `true` for `Keep`.
    pub const fn is_keep(self) -> bool {
        matches!(self.verdict(), Verdict::Keep)
    }

    /// Precedence rank of a `Keep` reason (smaller wins, §7.1); `None` for other verdicts.
    pub(super) const fn keep_rank(self) -> Option<u8> {
        if !self.is_keep() {
            return None;
        }
        Some(match self.kind() {
            KIND_DENIED => 0,
            KIND_UNREGISTERED => 1,
            KIND_SYNC => 2,
            KIND_CLOUD => 3,
            _ => 4,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        for (i, r) in DENY_REASONS.iter().enumerate() {
            assert_eq!(deny_index(*r) as usize, i);
            let c = VerdictCode::denied(*r);
            assert_eq!(c.verdict(), Verdict::Keep);
            assert_eq!(c.reason(), Reason::Denied(*r));
        }
        assert_eq!(VerdictCode::UNCLASSIFIED.verdict(), Verdict::Unclassified);
        assert_eq!(VerdictCode::UNCLASSIFIED.reason(), Reason::None);
        assert_eq!(
            VerdictCode::sync_folder(3).reason(),
            Reason::SyncFolder(Some(3))
        );
        assert_eq!(
            VerdictCode::unregistered_sync(5000).reason(),
            Reason::UnregisteredSyncFolder(None)
        );
        let r = VerdictCode::rule(Verdict::Review, MAX_RULES - 1);
        assert_eq!(r.verdict(), Verdict::Review);
        assert_eq!(r.reason(), Reason::Rule(MAX_RULES - 1));
        assert_eq!(r.rule_index(), Some(MAX_RULES - 1));
        assert_eq!(
            VerdictCode::rule(Verdict::SafeToDelete, 0).verdict(),
            Verdict::SafeToDelete
        );
        assert_eq!(
            VerdictCode::CLOUD_PLACEHOLDER.reason(),
            Reason::CloudPlaceholder
        );
        assert_eq!(VerdictCode::REVIEW_CONDITION.verdict(), Verdict::Review);
        assert_eq!(
            VerdictCode::NOT_INDIVIDUALLY_SCANNED.reason(),
            Reason::NotIndividuallyScanned
        );
        assert_eq!(std::mem::size_of::<VerdictCode>(), 2);
    }

    #[test]
    fn keep_ranks_follow_precedence() {
        let d = VerdictCode::denied(DenyReason::SystemRoot).keep_rank();
        let u = VerdictCode::unregistered_sync(0).keep_rank();
        let s = VerdictCode::sync_folder(0).keep_rank();
        let c = VerdictCode::CLOUD_PLACEHOLDER.keep_rank();
        assert!(d < u && u < s && s < c);
        assert_eq!(VerdictCode::REVIEW_CONDITION.keep_rank(), None);
    }
}
