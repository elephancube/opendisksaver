//! Cloud services and what this app supports for each (spec §9.4). The capability flags live
//! in code, not in the rule DB.
//!
//! # Unknown providers
//!
//! A sync root registered with the Cloud Files API by a provider not listed here gets the
//! per-file state like any other root, but its files are **never** `OnlineOnlyCandidate`:
//! a file that would be one is `Keep` with
//! [`CloudReason::ProviderNotSupported`](crate::verdict::CloudReason::ProviderNotSupported)
//! (shown as information). Reasons:
//!
//! - The `IN_SYNC` bit and the pin attributes are set by the provider. The safety of the
//!   action rests on the provider marking a file in sync only once the cloud copy is
//!   complete, and on it dehydrating (never deleting) an unpinned file. M2-07 verified this
//!   only for OneDrive and Cloud-Files Dropbox; an unverified provider that marks files in
//!   sync early would lose data on dehydration.
//! - Pin semantics differ between providers (Dropbox marks everything `UNPINNED` by default,
//!   `PINNED | UNPINNED` means excluded); an unknown provider may give them other meanings.
//!
//! A provider is added here once it has been checked on a real machine.
//!
//! # Estimate vs. action
//!
//! [`CloudService::supports_online_only`] decides the classification (the file *could* be
//! made online-only, and its size counts as space that can be freed).
//! [`CloudService::app_can_unpin`] decides whether **this app** may act on it. They differ
//! for Dropbox: on a real machine (2026-12) Dropbox reset a pin state set by another app
//! (`CfSetPinState(UNPINNED)`, also `attrib -P +U`) to unspecified within ~2 s and never
//! dehydrated the file. So in v1.0 Dropbox is advice-only: its sizes are shown, and the user
//! is pointed to Dropbox's own "Make online-only" command ([`SyncAdvice::DropboxMenu`]).

use serde::{Deserialize, Serialize};

use super::SyncRoot;

/// A cloud service, recognized from the sync root id prefix (`OneDrive!…`, `Dropbox!…`;
/// spec §9.1: the `ProviderId` is all zeros for non-packaged callers) or the provider name.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CloudService {
    /// Microsoft OneDrive (personal or business).
    OneDrive,
    /// Dropbox.
    Dropbox,
    /// Google Drive for desktop (DriveFS).
    GoogleDrive,
    /// Anything else.
    Other,
}

/// Provider string used for Google Drive mirroring folders.
pub const GOOGLE_DRIVE: &str = "GoogleDrive";

impl CloudService {
    /// Recognizes a service from a sync root id prefix or a provider (display) name, e.g.
    /// `OneDrive`, `OneDrive - Personal`, `Dropbox`, `GoogleDrive`.
    pub fn from_provider(provider: &str) -> Self {
        let p = provider.trim().to_ascii_lowercase();
        let p = p.split('!').next().unwrap_or_default();
        if p.starts_with("onedrive") {
            Self::OneDrive
        } else if p.starts_with("dropbox") {
            Self::Dropbox
        } else if p.starts_with("googledrive")
            || p.starts_with("google drive")
            || p.starts_with("drivefs")
        {
            Self::GoogleDrive
        } else {
            Self::Other
        }
    }

    /// Whether files of a sync folder of this service may be proposed for "make online-only"
    /// (§9.4): only for sync roots registered with the Cloud Files API, and only for services
    /// verified on a real machine (see the [module docs](self)). Unregistered folders
    /// (legacy Dropbox, Google Drive mirroring, §9.5) are never touched.
    pub const fn supports_online_only(self, registered: bool) -> bool {
        registered && matches!(self, Self::OneDrive | Self::Dropbox)
    }

    /// Whether this app itself may unpin files of this service (see the
    /// [module docs](self#estimate-vs-action)): only OneDrive honours another app's unpin.
    /// Implies nothing about registration; see [`SyncRoot::app_can_unpin`].
    pub const fn app_can_unpin(self) -> bool {
        matches!(self, Self::OneDrive)
    }
}

impl SyncRoot {
    /// The service of this sync folder, from [`SyncRoot::provider`] only (the sync root id
    /// prefix, or the provider name reported by the Cloud Files API). Never from the display
    /// name: any provider can choose a display name such as "OneDrive - Contoso", and the
    /// service decides whether files may be made online-only.
    pub fn service(&self) -> CloudService {
        CloudService::from_provider(&self.provider)
    }

    /// `true` if this folder's files may be proposed for "make online-only".
    pub fn supports_online_only(&self) -> bool {
        self.service().supports_online_only(self.registered)
    }

    /// `true` if this app may make this folder's files online-only itself (a supported folder
    /// whose service honours another app's unpin). Gates every online-only action.
    pub fn app_can_unpin(&self) -> bool {
        self.supports_online_only() && self.service().app_can_unpin()
    }
}

/// Advice shown for a sync folder this app does not touch (§9.4, §9.5).
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SyncAdvice {
    /// Registered sync root of a supported service: this app proposes online-only.
    OnlineOnlyHere,
    /// Registered Dropbox folder: the space that could be freed is shown, but Dropbox undoes
    /// another app's unpin, so the user should use Dropbox's own "Make online-only" command in
    /// Explorer.
    DropboxMenu,
    /// Registered sync root of a service not verified yet: use the service's own
    /// "free up space" / "online-only" setting.
    UseServiceSettings,
    /// Dropbox not using the Cloud Files API (legacy sync): use selective sync or update
    /// the Dropbox app to get online-only files.
    DropboxLegacy,
    /// Google Drive mirroring: switch to streaming (after the uploads have finished) to free
    /// about the folder's size.
    GoogleDriveMirror,
    /// Another unregistered sync folder: free space from the service's settings.
    Unregistered,
}

impl SyncAdvice {
    /// The advice for a sync folder.
    pub fn for_root(root: &SyncRoot) -> Self {
        let service = root.service();
        if root.registered {
            return if root.app_can_unpin() {
                Self::OnlineOnlyHere
            } else if service == CloudService::Dropbox && root.supports_online_only() {
                Self::DropboxMenu
            } else {
                Self::UseServiceSettings
            };
        }
        match service {
            CloudService::Dropbox => Self::DropboxLegacy,
            CloudService::GoogleDrive => Self::GoogleDriveMirror,
            _ => Self::Unregistered,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canon::CanonicalPath;
    use crate::cloud::SyncRootSource;

    fn root(provider: &str, name: &str, registered: bool) -> SyncRoot {
        SyncRoot {
            path: CanonicalPath::new("{v}", "x"),
            display_path: "C:\\x".into(),
            provider: provider.into(),
            display_name: name.into(),
            registered,
            source: SyncRootSource::CloudFiles,
        }
    }

    #[test]
    fn services() {
        use CloudService as S;
        assert_eq!(S::from_provider("OneDrive"), S::OneDrive);
        assert_eq!(S::from_provider("OneDrive!S-1-5!Personal|x"), S::OneDrive);
        assert_eq!(S::from_provider("OneDrive - Personal"), S::OneDrive);
        assert_eq!(S::from_provider("dropbox"), S::Dropbox);
        assert_eq!(S::from_provider("Dropbox!S-1!dbid:x"), S::Dropbox);
        assert_eq!(S::from_provider(GOOGLE_DRIVE), S::GoogleDrive);
        assert_eq!(S::from_provider("Box"), S::Other);
        assert_eq!(S::from_provider(""), S::Other);
        assert!(S::OneDrive.supports_online_only(true));
        assert!(S::Dropbox.supports_online_only(true));
        assert!(!S::Dropbox.supports_online_only(false));
        assert!(!S::GoogleDrive.supports_online_only(true));
        assert!(!S::Other.supports_online_only(true));
        // The display name is never used: a provider may call its folder anything.
        assert_eq!(root("x", "OneDrive - Contoso", true).service(), S::Other);
        assert!(!root("Box", "OneDrive", true).supports_online_only());
        assert!(root("OneDrive", "Anything", true).supports_online_only());
    }

    #[test]
    fn only_onedrive_is_actionable_by_this_app() {
        use CloudService as S;
        assert!(S::OneDrive.app_can_unpin());
        assert!(!S::Dropbox.app_can_unpin());
        assert!(!S::GoogleDrive.app_can_unpin());
        assert!(!S::Other.app_can_unpin());
        assert!(root("OneDrive", "o", true).app_can_unpin());
        assert!(!root("OneDrive", "o", false).app_can_unpin());
        // Dropbox: still a candidate (sizes shown), but never acted on.
        assert!(root("Dropbox", "d", true).supports_online_only());
        assert!(!root("Dropbox", "d", true).app_can_unpin());
        assert!(!root("Box", "b", true).app_can_unpin());
    }

    #[test]
    fn advice() {
        use SyncAdvice as A;
        assert_eq!(A::for_root(&root("OneDrive", "o", true)), A::OnlineOnlyHere);
        assert_eq!(A::for_root(&root("Dropbox", "d", true)), A::DropboxMenu);
        assert_eq!(A::for_root(&root("Box", "b", true)), A::UseServiceSettings);
        assert_eq!(A::for_root(&root("Dropbox", "d", false)), A::DropboxLegacy);
        assert_eq!(
            A::for_root(&root(GOOGLE_DRIVE, "g", false)),
            A::GoogleDriveMirror
        );
        assert_eq!(A::for_root(&root("OneDrive", "o", false)), A::Unregistered);
    }
}
