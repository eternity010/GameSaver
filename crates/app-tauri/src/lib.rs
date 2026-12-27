pub mod commands;
pub mod daemon_bridge;
pub mod error;
pub mod events;
pub mod session_diagnostics;
pub mod state;
pub mod window_state;

use state::DesktopAppState;
use std::path::PathBuf;
use std::sync::mpsc;
use tauri::Manager;

fn default_data_root(app: &tauri::App) -> PathBuf {
    app.path()
        .app_local_data_dir()
        .unwrap_or_else(|_| PathBuf::from(".gamesaver-v2"))
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .setup(|app| {
            let root = default_data_root(app);
            let app_state = DesktopAppState::initialize(root.clone())
                .map_err(|e| std::io::Error::other(e.message))?;
            let (tx, rx) = mpsc::channel();
            app_state.set_daemon_sender(tx);
            app.manage(app_state);
            daemon_bridge::spawn_daemon_bridge(app.handle().clone(), rx);
            commands::spawn_remote_connection_warmup(app.handle().clone());
            let _ = commands::start_global_cover_hotkey_listener(app.handle().clone());
            window_state::show_main_window(app.handle(), &root);
            Ok(())
        })
        .on_window_event(|window, event| {
            if matches!(event, tauri::WindowEvent::CloseRequested { .. }) {
                let data_root = window.state::<DesktopAppState>().data_root.clone();
                window_state::save_main_window(window.app_handle(), &data_root);
            }
        })
        .invoke_handler(tauri::generate_handler![
            commands::library_list_games,
            commands::library_scan_directory,
            commands::library_probe_single,
            commands::library_probe_paths,
            commands::library_register_games,
            commands::library_rename_game,
            commands::library_update_install_root,
            commands::library_migrate_to_managed,
            commands::library_uninstall_managed_body,
            commands::library_open_install_dir,
            commands::library_preview_body_update,
            commands::library_apply_body_update,
            commands::library_get_cover,
            commands::library_set_cover_file,
            commands::library_set_cover_url,
            commands::library_set_cover_clipboard,
            commands::library_set_cover_data_url,
            commands::library_capture_screen_frame,
            commands::library_arm_cover_capture,
            commands::library_discard_cover_capture,
            commands::library_clear_cover,
            commands::vault_get_workbench,
            commands::vault_commit_snapshot,
            commands::vault_list_snapshots,
            commands::vault_get_snapshot_detail,
            commands::vault_diff_snapshots,
            commands::vault_create_branch,
            commands::vault_switch_branch,
            commands::vault_restore_snapshot,
            commands::vault_apply_rule,
            commands::vault_save_manual_rule,
            commands::vault_dismiss_suggestion,
            commands::vault_export_ludusavi_yaml,
            commands::vault_set_steam_id_override,
            commands::vault_verify_and_gc,
            commands::session_launch_game,
            commands::session_list_active,
            commands::session_force_stop,
            commands::sync_list_remotes,
            commands::sync_save_remote,
            commands::sync_delete_remote,
            commands::sync_test_remote,
            commands::sync_reset_remote_repo,
            commands::sync_baidu_oauth_authorize,
            commands::sync_baidu_oauth_exchange_code,
            commands::sync_unlock_e2e,
            commands::sync_inspect_game,
            commands::sync_run_game,
            commands::sync_publish_catalog,
            commands::sync_list_remote_catalog,
            commands::sync_bind_remote_game,
            commands::sync_hydrate_cloud_library,
            commands::sync_get_conflict_comparison,
            commands::sync_resolve_conflict,
            commands::daemon_get_status,
            commands::daemon_reconnect,
            commands::settings_get,
            commands::settings_update,
            commands::body_ext_package_game,
            commands::body_ext_list_remote,
            commands::body_ext_get_cached_store,
            commands::body_ext_list_store,
            commands::body_ext_delete_version,
            commands::body_ext_install,
            commands::body_ext_list_transfers,
            commands::body_ext_cancel_transfer,
            commands::body_ext_retry_transfer,
            commands::body_ext_discard_transfer,
        ])
        .run(tauri::generate_context!())
        .expect("error while running GameSaver v2 Tauri application");
}
