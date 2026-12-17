//! Read-only sync-folder discovery on the real machine: reads WinRT sync roots, the registry,
//! the environment, Dropbox's `info.json` and Google Drive's settings; writes nothing. Asserts
//! only machine-independent properties.

#![cfg(windows)]

use ods_core::cloud::{CloudState, SyncRoots};
use ods_win::cloud::WinCloudState;

#[test]
fn discovery_does_not_fail() {
    let d = WinCloudState.discover_sync_roots();
    for r in &d.roots {
        assert!(!r.provider.is_empty(), "{r:?}");
        assert!(!r.display_name.is_empty(), "{r:?}");
        assert!(!r.path.volume().is_empty(), "{r:?}");
    }
    let merged = SyncRoots::new(d.roots.clone());
    assert!(merged.roots().len() <= d.roots.len());
    println!(
        "sync roots: {} found ({} after merging, {} registered), {} warnings",
        d.roots.len(),
        merged.roots().len(),
        merged.roots().iter().filter(|r| r.registered).count(),
        d.warnings.len()
    );
    // Services and capabilities only (no paths or account names).
    let services: Vec<_> = merged
        .roots()
        .iter()
        .map(|r| (r.service(), r.registered, r.supports_online_only()))
        .collect();
    println!("services (service, registered, online-only offered): {services:?}");
    let caches = WinCloudState.local_caches();
    println!(
        "cloud caches: {}, warnings: {}",
        caches.caches.len(),
        caches.warnings.len()
    );
}
