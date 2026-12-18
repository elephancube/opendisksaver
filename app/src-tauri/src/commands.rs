//! Tauri commands (plan M1-10). Thin adapters over [`ScanService`] and `ods_core::query`;
//! every error is returned as `{code, params}` ([`ErrorPayload`]).
//!
//! Limits (page size, treemap items/depth) are enforced by `ods_core::query`, not here.

use std::path::Path;
use std::sync::Arc;

use ods_core::aggregate::SizeMode;
use ods_core::cloud::CloudCaches;
use ods_core::model::{FsKind, NodeId, VolumeInfo};
use ods_core::query::{
    self, Crumb, MAX_PAGE, NodeDetails, NodeRow, Page, QueryError, SortKey, TreemapNode,
};
use ods_core::verdict::{RuleFolder, RuleGroup, VerdictSummary};
use ods_core::volume::VolumeEntry;
use serde::Serialize;
use tauri::State;
use tauri::ipc::Channel;
use ts_rs::TS;

use crate::platform;
use crate::scan_service::{
    ErrorPayload, Fallback, ProgressEvent, ScanId, ScanMethod, ScanResult, ScanService,
};
use crate::settings::SettingsStore;
use crate::verdicts::VerdictData;

/// Static information about the running app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct AppInfo {
    /// Application version.
    pub version: String,
    /// Whether the process is elevated (administrator).
    pub elevated: bool,
    /// OS family (`windows`, `macos`, ...).
    pub os: String,
}

impl From<QueryError> for ErrorPayload {
    fn from(e: QueryError) -> Self {
        match e {
            QueryError::InvalidNode { node } => {
                Self::new("invalidNode", serde_json::json!({ "node": node }))
            }
        }
    }
}

/// The stored result of `id`, or `scan.stale` if it is unknown or superseded.
fn result_for(service: &ScanService, id: u64) -> Result<Arc<ScanResult>, ErrorPayload> {
    service
        .result(ScanId(id))
        .ok_or_else(|| ErrorPayload::new("scan.stale", serde_json::json!({})))
}

/// The verdicts of a stored result, or `verdicts.unavailable` if classification failed.
fn verdicts_of(r: &ScanResult) -> Result<&VerdictData, ErrorPayload> {
    r.verdicts
        .as_ref()
        .ok_or_else(|| ErrorPayload::new("verdicts.unavailable", serde_json::json!({})))
}

/// Finds the entry mounted at `mount_path` (case-insensitive: drive letters).
fn find_volume(volumes: Vec<VolumeEntry>, mount_path: &str) -> Result<VolumeEntry, ErrorPayload> {
    volumes
        .into_iter()
        .find(|v| v.mount_path.eq_ignore_ascii_case(mount_path))
        .ok_or_else(|| ErrorPayload::new("scan.volumeNotFound", serde_json::json!({})))
}

/// Volume to scan: must exist, must not be locked and must not be a cloud virtual drive.
fn pick_scannable(
    volumes: Vec<VolumeEntry>,
    mount_path: &str,
) -> Result<VolumeEntry, ErrorPayload> {
    let v = find_volume(volumes, mount_path)?;
    if v.locked {
        return Err(ErrorPayload::new(
            "scan.volumeLocked",
            serde_json::json!({}),
        ));
    }
    // A cloud virtual drive lists cloud content on demand: scanning it would cause cloud
    // traffic (§9.4).
    if v.cloud_drive.is_some() {
        return Err(ErrorPayload::new("scan.cloudDrive", serde_json::json!({})));
    }
    Ok(v)
}

#[tauri::command]
pub fn app_info() -> AppInfo {
    AppInfo {
        version: env!("CARGO_PKG_VERSION").to_owned(),
        elevated: platform::is_elevated(),
        os: platform::os_name().to_owned(),
    }
}

/// The only URL `open_project_page` opens; the WebView cannot choose another.
const PROJECT_PAGE_URL: &str = "https://github.com/elephancube/opendisksaver";

/// Opens the project page in the default browser (help dialog link).
#[tauri::command]
pub fn open_project_page(app: tauri::AppHandle) -> Result<(), ErrorPayload> {
    use tauri_plugin_opener::OpenerExt;
    app.opener()
        .open_url(PROJECT_PAGE_URL, None::<&str>)
        .map_err(|e| {
            ErrorPayload::new(
                "open.failed",
                serde_json::json!({ "detail": e.to_string() }),
            )
        })
}

#[tauri::command]
pub async fn list_volumes() -> Result<Vec<VolumeEntry>, ErrorPayload> {
    // Drive queries can block (sleeping network drives): keep them off the async workers.
    tauri::async_runtime::spawn_blocking(platform::list_volumes)
        .await
        .map_err(|_| ErrorPayload::new("scan.failed", serde_json::json!({})))?
        .map_err(|e| {
            tracing::warn!("volume enumeration failed: {e}");
            ErrorPayload::new(
                "scan.failed",
                serde_json::json!({ "message": e.to_string() }),
            )
        })
}

/// The fast scan reads the NTFS master file table, so it only applies to NTFS volume roots.
fn check_fast_scan(volume: &VolumeInfo) -> Result<(), ErrorPayload> {
    if volume.fs_kind == FsKind::Ntfs {
        Ok(())
    } else {
        Err(ErrorPayload::new(
            "scan.fastUnsupported",
            serde_json::json!({}),
        ))
    }
}

/// `fast` requests the administrator MFT scan; if it cannot run (permission prompt declined,
/// helper missing or failing) the walk scan runs instead and the UI is told why.
#[tauri::command]
pub async fn scan_start(
    window: tauri::WebviewWindow,
    service: State<'_, ScanService>,
    settings: State<'_, SettingsStore>,
    volume_mount_path: String,
    fast: bool,
    on_progress: Channel<ProgressEvent>,
) -> Result<ScanId, ErrorPayload> {
    let volumes = tauri::async_runtime::spawn_blocking(platform::list_volumes)
        .await
        .map_err(|_| ErrorPayload::new("scan.failed", serde_json::json!({})))?
        .map_err(|e| {
            ErrorPayload::new(
                "scan.failed",
                serde_json::json!({ "message": e.to_string() }),
            )
        })?;
    let volume = pick_scannable(volumes, &volume_mount_path)?;
    let mount = volume.mount_path.clone();
    let walk = platform::walk_scanner(volume.info.clone(), Path::new(&mount));
    let (scanner, method, fallback) = if fast {
        check_fast_scan(&volume.info)?;
        // The prompt belongs to the main window; the handle is only an integer to Windows.
        let hwnd = window.hwnd().ok().map(|h| h.0 as isize);
        match platform::mft_scanner(volume.info, hwnd) {
            Some(mft) => (
                mft,
                ScanMethod::Mft,
                Some(Fallback {
                    scanner: walk,
                    reason_of: platform::fallback_reason,
                }),
            ),
            None => {
                return Err(ErrorPayload::new(
                    "scan.fastUnsupported",
                    serde_json::json!({}),
                ));
            }
        }
    } else {
        (walk, ScanMethod::Walk, None)
    };
    let review = settings.get().review;
    service
        .start_with_fallback(scanner, method, fallback, mount, review, move |ev| {
            // The window may be gone; nothing to do then.
            let _ = on_progress.send(ev);
        })
        .map_err(|e| e.payload())
}

#[tauri::command]
pub fn scan_cancel(service: State<'_, ScanService>) {
    service.cancel();
}

#[tauri::command]
pub async fn get_children(
    service: State<'_, ScanService>,
    scan_id: u64,
    node: u32,
    mode: SizeMode,
    sort: SortKey,
    offset: u32,
    limit: u32,
) -> Result<Page<NodeRow>, ErrorPayload> {
    let r = result_for(&service, scan_id)?;
    let mut page = query::children(&r.tree, NodeId(node), mode, sort, offset, limit)?;
    if let Some(v) = &r.verdicts {
        for row in &mut page.items {
            row.verdict = v.classification.get(NodeId(row.id));
        }
    }
    for row in &mut page.items {
        row.removed = r.removed.is_removed(r.tree.table(), NodeId(row.id));
    }
    Ok(page)
}

#[tauri::command]
pub async fn get_treemap(
    service: State<'_, ScanService>,
    scan_id: u64,
    node: u32,
    mode: SizeMode,
    max_depth: u32,
    max_items: u32,
) -> Result<TreemapNode, ErrorPayload> {
    let r = result_for(&service, scan_id)?;
    Ok(query::treemap(
        &r.tree,
        NodeId(node),
        mode,
        max_depth,
        max_items,
    )?)
}

#[tauri::command]
pub async fn get_node(
    service: State<'_, ScanService>,
    scan_id: u64,
    node: u32,
) -> Result<NodeDetails, ErrorPayload> {
    let r = result_for(&service, scan_id)?;
    let mut details = query::node_details(&r.tree, NodeId(node))?;
    details.row.removed = r.removed.is_removed(r.tree.table(), NodeId(node));
    details.row.verdict = r
        .verdicts
        .as_ref()
        .and_then(|v| v.classification.get(NodeId(node)));
    details.verdict = r
        .verdicts
        .as_ref()
        .and_then(|v| v.classification.info(NodeId(node)));
    Ok(details)
}

/// Verdict totals, sync folders and discovery warnings of a scan.
#[tauri::command]
pub async fn get_verdict_summary(
    service: State<'_, ScanService>,
    scan_id: u64,
) -> Result<VerdictSummary, ErrorPayload> {
    let r = result_for(&service, scan_id)?;
    Ok(verdicts_of(&r)?.summary.clone())
}

/// Cloud caches outside sync folders with their sizes (Google Drive streaming cache and
/// virtual drives, §9.4), information only.
#[tauri::command]
pub async fn get_cloud_caches() -> Result<CloudCaches, ErrorPayload> {
    tauri::async_runtime::spawn_blocking(platform::cloud_caches)
        .await
        .map_err(|_| ErrorPayload::new("verdicts.unavailable", serde_json::json!({})))
}

/// Rules that decided files in this scan, largest first.
#[tauri::command]
pub async fn get_rule_groups(
    service: State<'_, ScanService>,
    scan_id: u64,
) -> Result<Vec<RuleGroup>, ErrorPayload> {
    let r = result_for(&service, scan_id)?;
    Ok(verdicts_of(&r)?.groups.groups().to_vec())
}

/// A page of the folders in which `rule_id` decided files, largest first.
#[tauri::command]
pub async fn get_rule_folders(
    service: State<'_, ScanService>,
    scan_id: u64,
    rule_id: String,
    offset: u32,
    limit: u32,
) -> Result<Page<RuleFolder>, ErrorPayload> {
    let r = result_for(&service, scan_id)?;
    rule_folders_page(&r, &rule_id, offset, limit)
}

fn rule_folders_page(
    r: &ScanResult,
    rule_id: &str,
    offset: u32,
    limit: u32,
) -> Result<Page<RuleFolder>, ErrorPayload> {
    let folders = verdicts_of(r)?.groups.folders(rule_id).ok_or_else(|| {
        ErrorPayload::new(
            "verdicts.unknownRule",
            serde_json::json!({ "rule": rule_id }),
        )
    })?;
    let start = (offset as usize).min(folders.len());
    let end = start
        .saturating_add(limit.min(MAX_PAGE) as usize)
        .min(folders.len());
    let items = folders[start..end]
        .iter()
        .map(|h| {
            Ok(RuleFolder {
                node: h.folder.0,
                path: query::path_of(&r.tree, h.folder)?,
                tally: h.tally,
            })
        })
        .collect::<Result<Vec<_>, QueryError>>()?;
    Ok(Page {
        items,
        total: folders.len() as u32,
        offset,
    })
}

#[tauri::command]
pub async fn get_breadcrumbs(
    service: State<'_, ScanService>,
    scan_id: u64,
    node: u32,
) -> Result<Vec<Crumb>, ErrorPayload> {
    let r = result_for(&service, scan_id)?;
    Ok(query::breadcrumbs(&r.tree, NodeId(node))?)
}

/// Shows a node in Explorer: a folder is opened, a file is selected in its parent folder.
/// The path is resolved from the stored scan; only attributes are read (no file contents, no
/// cloud hydration), and Explorer runs as this (non-elevated) process's child.
#[tauri::command]
pub async fn reveal_in_explorer(
    service: State<'_, ScanService>,
    scan_id: u64,
    node: u32,
) -> Result<(), ErrorPayload> {
    use crate::reveal;
    let r = result_for(&service, scan_id)?;
    let id = NodeId(node);
    let details = query::node_details(&r.tree, id)?;
    let parent = r.tree.table().parent(id);
    let parent_path = if parent.is_some() {
        Some(query::path_of(&r.tree, parent)?)
    } else {
        None
    };
    let target = reveal::plan(
        details.row.kind,
        &details.row.name,
        &details.path,
        parent_path.as_deref(),
        !parent.is_some(),
    )
    .map_err(reveal_error)?;
    // Attributes only. If the item is gone, show its nearest existing parent folder instead.
    let tree = &r.tree;
    let next = |c: NodeId| Some(tree.table().parent(c)).filter(|p| p.is_some());
    let ancestors = std::iter::successors(next(id), |&c| next(c)).filter_map(|c| {
        let d = query::node_details(tree, c).ok()?;
        Some(reveal::Ancestor {
            name: d.row.name,
            path: d.path,
            is_root: !tree.table().parent(c).is_some(),
        })
    });
    let target = reveal::resolve_existing(target, ancestors, reveal::exists_on_disk)
        .map_err(reveal_error)?;
    launch_explorer(&reveal::explorer_arg(&target))
}

/// Maps a planning failure to the error code shown in the UI.
pub(crate) fn reveal_error(e: crate::reveal::RevealError) -> ErrorPayload {
    use crate::reveal::RevealError;
    match e {
        RevealError::UnsupportedName => {
            ErrorPayload::new("reveal.unsupportedName", serde_json::json!({}))
        }
        RevealError::NoPath | RevealError::NotFound => {
            ErrorPayload::new("reveal.notFound", serde_json::json!({}))
        }
    }
}

#[cfg(windows)]
pub(crate) fn launch_explorer(arg: &str) -> Result<(), ErrorPayload> {
    use std::os::windows::process::CommandExt;
    // Full path: a bare name would also be looked up next to this executable.
    let exe = ods_win::canon::windows_folder()
        .map(|w| w.join("explorer.exe"))
        .ok_or_else(|| ErrorPayload::new("reveal.failed", serde_json::json!({})))?;
    std::process::Command::new(exe)
        .raw_arg(arg)
        .spawn()
        .map(|_| ())
        .map_err(|e| {
            ErrorPayload::new(
                "reveal.failed",
                serde_json::json!({ "detail": e.to_string() }),
            )
        })
}

#[cfg(not(windows))]
pub(crate) fn launch_explorer(_arg: &str) -> Result<(), ErrorPayload> {
    Err(ErrorPayload::new(
        "reveal.unsupported",
        serde_json::json!({}),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ods_core::volume::{StdVolumeProvider, VolumeProvider};

    fn volumes() -> Vec<VolumeEntry> {
        let mut a = StdVolumeProvider.list().unwrap();
        let mut locked = a[0].clone();
        a[0].mount_path = "C:\\".into();
        locked.mount_path = "D:\\".into();
        locked.locked = true;
        let mut cloud = a[0].clone();
        cloud.mount_path = "G:\\".into();
        cloud.cloud_drive = Some(ods_core::cloud::CloudService::GoogleDrive);
        a.push(locked);
        a.push(cloud);
        a
    }

    #[test]
    fn pick_scannable_rules() {
        assert_eq!(
            pick_scannable(volumes(), "c:\\").unwrap().mount_path,
            "C:\\"
        );
        assert_eq!(
            pick_scannable(volumes(), "D:\\").unwrap_err().code,
            "scan.volumeLocked"
        );
        assert_eq!(
            pick_scannable(volumes(), "Z:\\").unwrap_err().code,
            "scan.volumeNotFound"
        );
        assert_eq!(
            pick_scannable(volumes(), "g:\\").unwrap_err().code,
            "scan.cloudDrive"
        );
    }

    #[test]
    fn fast_scan_requires_ntfs() {
        let mut v = volumes().remove(0).info;
        v.fs_kind = FsKind::Ntfs;
        assert!(check_fast_scan(&v).is_ok());
        v.fs_kind = FsKind::ExFat;
        assert_eq!(
            check_fast_scan(&v).unwrap_err().code,
            "scan.fastUnsupported"
        );
    }

    #[test]
    fn unknown_scan_id_is_stale() {
        let svc = ScanService::new(Arc::new(crate::verdicts::test_env::MockEnv));
        let e = result_for(&svc, 1).unwrap_err();
        assert_eq!(e.code, "scan.stale");
        assert_eq!(
            serde_json::to_value(&e).unwrap()["params"],
            serde_json::json!({})
        );
    }

    #[test]
    fn query_error_becomes_payload() {
        let p = ErrorPayload::from(QueryError::InvalidNode { node: 7 });
        assert_eq!(p.code, "invalidNode");
        assert_eq!(p.params["node"], 7);
    }

    #[test]
    fn app_info_shape() {
        let json = serde_json::to_value(app_info()).unwrap();
        assert_eq!(json["version"], env!("CARGO_PKG_VERSION"));
        assert!(json["elevated"].is_boolean());
        assert!(json["os"].is_string());
    }

    #[test]
    fn queries_work_on_a_stored_result() {
        use ods_core::scan::mock::{MockScanner, dir, file, mock_volume};
        use std::sync::mpsc::channel;
        use std::time::Duration;
        let svc = ScanService::new(Arc::new(crate::verdicts::test_env::MockEnv));
        let tree = dir("root", [dir("a", [file("x", 10)]), file("y", 5)]);
        let (tx, rx) = channel();
        let id = svc
            .start(
                Arc::new(MockScanner::new(mock_volume(true), tree)),
                ScanMethod::Walk,
                "C:\\",
                move |e| drop(tx.send(e)),
            )
            .unwrap();
        while let Ok(e) = rx.recv_timeout(Duration::from_secs(20)) {
            if !matches!(
                e,
                ProgressEvent::Progress { .. } | ProgressEvent::Classifying { .. }
            ) {
                break;
            }
        }
        let r = result_for(&svc, id.0).unwrap();
        let root = r.tree.root();
        // The root is named after the mount path.
        assert_eq!(query::path_of(&r.tree, root).unwrap(), "C:\\");
        let page = query::children(
            &r.tree,
            root,
            SizeMode::Logical,
            SortKey::SizeDesc,
            0,
            u32::MAX,
        )
        .unwrap();
        assert_eq!(page.total, 2);
        let child = NodeId(page.items[0].id);
        assert!(query::path_of(&r.tree, child).unwrap().starts_with("C:\\"));
        assert_eq!(result_for(&svc, id.0 + 1).unwrap_err().code, "scan.stale");
    }

    #[test]
    fn rule_folders_are_paged_with_paths() {
        use ods_core::scan::mock::{MockScanner, dir, file, mock_volume};
        use std::sync::mpsc::channel;
        use std::time::Duration;
        let svc = ScanService::new(Arc::new(crate::verdicts::test_env::MockEnv));
        let tree = dir(
            "root",
            [
                dir("a", [dir("node_modules", [file("x", 10)])]),
                dir("b", [dir("node_modules", [file("y", 20)])]),
            ],
        );
        let (tx, rx) = channel();
        let id = svc
            .start(
                Arc::new(MockScanner::new(mock_volume(true), tree)),
                ScanMethod::Walk,
                "C:\\",
                move |e| drop(tx.send(e)),
            )
            .unwrap();
        while let Ok(e) = rx.recv_timeout(Duration::from_secs(20)) {
            if matches!(e, ProgressEvent::Completed { .. }) {
                break;
            }
        }
        let r = result_for(&svc, id.0).unwrap();
        let page = rule_folders_page(&r, "t.nm", 0, 1).unwrap();
        assert_eq!(page.total, 2);
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].path, "C:\\b\\node_modules");
        assert_eq!(page.items[0].tally.logical, 20);
        let page = rule_folders_page(&r, "t.nm", 5, 10).unwrap();
        assert!(page.items.is_empty());
        assert_eq!(
            rule_folders_page(&r, "nope", 0, 10).unwrap_err().code,
            "verdicts.unknownRule"
        );
        let v = verdicts_of(&r).unwrap();
        let x = query::children(
            &r.tree,
            r.tree.root(),
            SizeMode::Logical,
            SortKey::SizeDesc,
            0,
            10,
        )
        .unwrap();
        assert_eq!(x.total, 2);
        assert_eq!(v.summary.totals.len(), 5);
    }
}
