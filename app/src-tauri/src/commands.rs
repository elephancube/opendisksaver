//! Tauri commands (plan M1-10). Thin adapters over [`ScanService`] and `ods_core::query`;
//! every error is returned as `{code, params}` ([`ErrorPayload`]).
//!
//! Limits (page size, treemap items/depth) are enforced by `ods_core::query`, not here.

use std::path::Path;
use std::sync::Arc;

use ods_core::aggregate::SizeMode;
use ods_core::model::{FsKind, NodeId, VolumeInfo};
use ods_core::query::{self, Crumb, NodeDetails, NodeRow, Page, QueryError, SortKey, TreemapNode};
use ods_core::volume::VolumeEntry;
use serde::Serialize;
use tauri::State;
use tauri::ipc::Channel;
use ts_rs::TS;

use crate::platform;
use crate::scan_service::{
    ErrorPayload, Fallback, ProgressEvent, ScanId, ScanMethod, ScanResult, ScanService,
};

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

/// Finds the entry mounted at `mount_path` (case-insensitive: drive letters).
fn find_volume(volumes: Vec<VolumeEntry>, mount_path: &str) -> Result<VolumeEntry, ErrorPayload> {
    volumes
        .into_iter()
        .find(|v| v.mount_path.eq_ignore_ascii_case(mount_path))
        .ok_or_else(|| ErrorPayload::new("scan.volumeNotFound", serde_json::json!({})))
}

/// Volume to scan: must exist and must not be locked.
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
    service
        .start_with_fallback(scanner, method, fallback, mount, move |ev| {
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
    Ok(query::children(
        &r.tree,
        NodeId(node),
        mode,
        sort,
        offset,
        limit,
    )?)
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
    Ok(query::node_details(&r.tree, NodeId(node))?)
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
        a.push(locked);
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
        let svc = ScanService::new();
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
        let svc = ScanService::new();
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
            if !matches!(e, ProgressEvent::Progress { .. }) {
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
}
