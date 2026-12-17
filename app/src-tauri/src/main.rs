// Prevents an extra console window on Windows in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod commands;
mod logging;
mod platform;
mod scan_service;
mod settings;
mod verdicts;

fn main() {
    // Held for the lifetime of `main` so the single-instance mutex stays owned.
    #[cfg(windows)]
    let _instance_guard = match ods_win::single_instance::acquire() {
        Ok(guard) => Some(guard),
        Err(ods_win::single_instance::AcquireError::AlreadyRunning) => {
            ods_win::single_instance::focus_existing_window();
            std::process::exit(0);
        }
        Err(e) => {
            // Do not block startup if the check itself fails.
            eprintln!("OpenDiskSaver: {e}");
            None
        }
    };

    // Keep the guard alive so buffered log lines are flushed on exit.
    let _log_guard = match logging::init(&logging::default_log_dir()) {
        Ok(guard) => Some(guard),
        Err(e) => {
            eprintln!("OpenDiskSaver: logging disabled: {e}");
            None
        }
    };
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        "OpenDiskSaver starting"
    );

    tauri::Builder::default()
        .manage(scan_service::ScanService::new(std::sync::Arc::new(
            verdicts::PlatformEnv,
        )))
        .manage(settings::SettingsStore::load(
            &settings::default_settings_dir(),
        ))
        .invoke_handler(tauri::generate_handler![
            commands::app_info,
            commands::list_volumes,
            commands::scan_start,
            commands::scan_cancel,
            commands::get_children,
            commands::get_treemap,
            commands::get_node,
            commands::get_breadcrumbs,
            commands::get_verdict_summary,
            commands::get_rule_groups,
            commands::get_rule_folders,
            settings::get_settings,
            settings::get_default_settings,
            settings::update_settings,
        ])
        .run(tauri::generate_context!())
        .expect("error while running OpenDiskSaver");
}
