// Prevents an extra console window on Windows in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod actions;
mod commands;
mod duplicates;
mod execution;
mod hardlink_actions;
mod history;
mod journal_service;
mod logging;
mod online_actions;
mod platform;
mod recycle_service;
mod reveal;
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
        // Opens "Ask AI" URLs in the default browser; the capability allows https:// only.
        .plugin(tauri_plugin_opener::init())
        .manage(scan_service::ScanService::new(std::sync::Arc::new(
            verdicts::PlatformEnv,
        )))
        .manage(journal_service::JournalService::open(
            &journal_service::default_journal_dir(),
        ))
        .manage(settings::SettingsStore::load(
            &settings::default_settings_dir(),
        ))
        .manage(recycle_service::RecycleService::new())
        .manage(history::HistoryService::default())
        .manage(actions::ActionService::default())
        .manage(online_actions::OnlineActionService::default())
        .manage(hardlink_actions::HardlinkActionService::default())
        .manage(duplicates::DuplicateService::default())
        .manage(execution::ExecutionGate::default())
        .setup(|app| {
            history::spawn_startup(app.handle());
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::app_info,
            commands::open_project_page,
            commands::list_volumes,
            commands::scan_start,
            commands::scan_cancel,
            commands::get_children,
            commands::get_treemap,
            commands::get_node,
            commands::get_breadcrumbs,
            commands::reveal_in_explorer,
            commands::get_verdict_summary,
            commands::get_cloud_caches,
            commands::get_rule_groups,
            commands::get_rule_folders,
            settings::get_settings,
            settings::get_default_settings,
            settings::update_settings,
            history::history_startup_report,
            history::history_acknowledge,
            history::history_list,
            history::history_items,
            history::history_reveal,
            history::history_export_csv,
            history::history_restore,
            history::history_repin,
            actions::action_preview,
            actions::action_preview_items,
            actions::action_preview_excluded,
            actions::action_execute,
            actions::action_cancel,
            actions::action_result_items,
            online_actions::unpin_preview,
            online_actions::unpin_preview_items,
            online_actions::unpin_preview_excluded,
            online_actions::unpin_execute,
            online_actions::unpin_cancel,
            online_actions::unpin_result_items,
            online_actions::unpin_follow_up_items,
            online_actions::unpin_follow_up_cancel,
            hardlink_actions::hardlink_preview,
            hardlink_actions::hardlink_preview_items,
            hardlink_actions::hardlink_preview_excluded,
            hardlink_actions::hardlink_execute,
            hardlink_actions::hardlink_cancel,
            hardlink_actions::hardlink_result_items,
            hardlink_actions::hardlink_recover,
            hardlink_actions::history_hardlink_undo,
            duplicates::duplicates_start,
            duplicates::duplicates_cancel,
            duplicates::duplicates_summary,
            duplicates::duplicates_groups,
            duplicates::duplicates_group_files,
            duplicates::duplicates_plan,
            duplicates::duplicates_recycle_preview,
            duplicates::duplicates_hardlink_preview,
        ])
        .build(tauri::generate_context!())
        .expect("error while building OpenDiskSaver")
        .run(|app, event| {
            if let tauri::RunEvent::Exit = event {
                // Stop follow-ups and record their states before the process ends.
                use tauri::Manager;
                app.state::<online_actions::OnlineActionService>()
                    .shutdown();
            }
        });
}
