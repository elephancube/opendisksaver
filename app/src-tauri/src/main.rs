// Prevents an extra console window on Windows in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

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

    tauri::Builder::default()
        .run(tauri::generate_context!())
        .expect("error while running OpenDiskSaver");
}
