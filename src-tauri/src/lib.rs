pub mod commands;
pub mod config;
pub mod contracts;
pub mod databases;
pub mod diagnostics;
pub mod docker;
mod logging;
pub mod radar;
pub mod state;
pub mod telemetry;
pub mod tray;
pub mod updater;
pub mod wsl;

use crate::docker::EngineStatus;
use crate::state::AppState;
use crate::telemetry::TELEMETRY_EVENT_NAME;
use crate::tray::{
    ensure_main_window, handle_main_window_close_requested, setup_system_tray, MAIN_WINDOW_LABEL,
};
use tauri::{Emitter, Manager, RunEvent, WindowEvent};
use tauri_plugin_autostart::MacosLauncher;
use tracing::warn;

/// Shared CLI subcommand dispatcher for `keel` and `keel-cli`.
pub fn dispatch_cli_args(args: &[String]) -> Option<i32> {
    diagnostics::maybe_handle_cli_args(args)
        .or_else(|| docker::import::maybe_handle_import_cli_args(args))
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let data_dir = AppState::resolve_default_data_dir();
    logging::init(std::path::Path::new(&data_dir));
    let app_state = AppState::new(data_dir);

    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_autostart::init(
            MacosLauncher::LaunchAgent,
            None,
        ))
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            ensure_main_window(app);
        }))
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(app_state)
        .setup(|app| {
            setup_system_tray(app)?;

            let state = app.state::<AppState>();
            state.set_app_handle(app.handle().clone());
            if app.get_webview_window(MAIN_WINDOW_LABEL).is_some() {
                state.telemetry_controller.start(app.handle().clone());
            }
            state.idle_sleep_monitor.start(app.handle().clone());
            state.begin_startup_connect();

            // An app update replaces keel-cli.exe; installed shims must follow it.
            let shim_data_dir = state.data_dir.clone();
            drop(tauri::async_runtime::spawn_blocking(move || {
                wsl::cli_shim::refresh_installed_cli_shim(std::path::Path::new(&shim_data_dir));
            }));

            let startup_app = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                let state = startup_app.state::<AppState>();
                let status = if let Ok(client) = state.reconnect_docker_client().await {
                    client.to_engine_status(true, crate::docker::active_wsl_bridge_distro(), None)
                } else {
                    match state.discover_and_start_engine().await {
                        Ok(s) => s,
                        Err(err) => {
                            warn!(code = %err.code, error = %err, "WSL2 Docker engine startup failed at launch");
                            EngineStatus::offline(None, Some(err.to_string()))
                        }
                    }
                };

                state.finish_startup_connect();
                let _ = startup_app.emit(commands::ENGINE_STATUS_EVENT, &status);

                if status.connected {
                    state.start_docker_event_bridge(startup_app.clone());
                }

                let configured_gb = state.config.read().await.wsl_memory_gb;
                let active_alerts = state.telemetry.read().await.active_alerts;
                let client = state.docker_client.read().await.clone();
                let snapshot =
                    telemetry::sample_once(client.as_ref(), configured_gb, active_alerts).await;
                {
                    let mut guard = state.telemetry.write().await;
                    *guard = snapshot.clone();
                }
                if let Some(window) = startup_app.get_webview_window(MAIN_WINDOW_LABEL) {
                    let _ = window.emit(TELEMETRY_EVENT_NAME, &snapshot);
                }
            });
            Ok(())
        })
        .on_window_event(|window, event| {
            if window.label() != MAIN_WINDOW_LABEL {
                return;
            }
            if let WindowEvent::CloseRequested { api, .. } = event {
                handle_main_window_close_requested(window, api);
            }
        })
        .invoke_handler(tauri::generate_handler![
            commands::get_app_info,
            commands::get_app_config,
            commands::update_app_config,
            commands::get_telemetry_snapshot,
            commands::get_engine_status,
            commands::start_engine,
            commands::sleep_engine,
            commands::stop_engine,
            commands::reconnect_engine,
            commands::list_containers,
            commands::inspect_container,
            commands::create_container,
            commands::start_container,
            commands::stop_container,
            commands::restart_container,
            commands::pause_container,
            commands::unpause_container,
            commands::rename_container,
            commands::remove_container,
            commands::edit_recreate_container,
            commands::list_compose_stacks,
            commands::compose_up,
            commands::compose_group_action,
            commands::compose_down,
            commands::list_images,
            commands::pull_image,
            commands::tag_image,
            commands::push_image,
            commands::cancel_image_push,
            commands::remove_image,
            commands::remove_image_tags,
            commands::list_volumes,
            commands::remove_volume,
            commands::prune_reclaimable,
            docker::volume_backup::list_volume_backups,
            docker::volume_backup::backup_volume,
            docker::volume_backup::restore_volume_backup,
            docker::volume_backup::cancel_volume_transfer,
            docker::volume_backup::delete_volume_backup,
            docker::volume_backup::open_volume_backup_folder,
            commands::get_docker_daemon_config,
            commands::update_docker_daemon_config,
            commands::upload_registry_ca_cert,
            commands::delete_registry_ca_cert,
            wsl::get_wsl_status,
            wsl::get_wsl_recommended_profile,
            wsl::check_wsl_prerequisites,
            wsl::enable_wsl2_elevated,
            wsl::update_wsl_config,
            wsl::provision_keel_wsl,
            wsl::compact_keel_vhdx,
            wsl::get_engine_package_versions,
            wsl::upgrade_engine_packages,
            wsl::get_cli_shim_status,
            wsl::set_cli_shim_enabled,
            wsl::setup_docker_context_keel,
            wsl::restart_wsl2,
            radar::scan_dev_radar,
            radar::kill_radar_process,
            radar::kill_radar_orphans,
            radar::stop_radar_docker_container,
            radar::open_radar_url,
            databases::db_list_connections,
            databases::db_set_read_only,
            databases::db_save_manual_connection,
            databases::db_delete_manual_connection,
            databases::db_connect,
            databases::db_disconnect,
            databases::db_switch_database,
            databases::db_start_container_and_connect,
            databases::db_check_health,
            databases::db_list_tables,
            databases::db_get_table_structure,
            databases::db_inspect_table_structure,
            databases::db_scan_redis_keys,
            databases::db_query_rows,
            databases::db_insert_row,
            databases::db_update_row,
            databases::db_delete_row,
            databases::db_delete_rows_bulk,
            databases::db_export_csv,
            databases::db_sql_execute,
            databases::db_sql_cancel,
            databases::db_sql_list_databases,
            databases::db_sql_set_tab_database,
            databases::db_sql_close_tab,
            databases::db_sql_run_script,
            databases::db_sql_list_history,
            databases::db_sql_delete_history_entry,
            databases::db_sql_clear_history,
            databases::db_sql_list_snippets,
            databases::db_sql_save_snippet,
            databases::db_sql_delete_snippet,
            databases::db_sql_explain,
            databases::db_import_preview_csv,
            databases::db_import_csv,
            databases::db_import_sql,
            databases::db_import_cancel,
            databases::db_create_table,
            databases::db_truncate_table,
            databases::db_drop_table,
            databases::db_create_database,
            databases::db_drop_database,
            docker::builds_networks::list_builds,
            docker::builds_networks::list_active_builds,
            docker::builds_networks::cancel_build,
            docker::builds_networks::get_build_logs,
            docker::builds_networks::get_build_details,
            docker::builds_networks::delete_builds,
            docker::builds_networks::start_image_build,
            docker::builds_networks::list_buildkit_cache,
            docker::builds_networks::prune_buildkit_cache,
            docker::builds_networks::list_networks,
            docker::builds_networks::create_network,
            docker::builds_networks::remove_network,
            docker::builds_networks::remove_networks_bulk,
            docker::builds_networks::prune_unused_networks,
            docker::registry_auth::registry_list_profiles,
            docker::registry_auth::registry_login,
            docker::registry_auth::registry_logout,
            docker::logs_exec::start_container_logs,
            docker::logs_exec::stop_container_logs,
            docker::logs_exec::get_container_logs_snapshot,
            docker::logs_exec::start_exec_session,
            docker::logs_exec::write_exec_stdin,
            docker::logs_exec::resize_exec_session,
            docker::logs_exec::stop_exec_session,
            docker::logs_exec::stop_stream,
            diagnostics::run_diagnostics,
            diagnostics::export::export_diagnostics,
            docker::import::inspect_docker_desktop_import,
            docker::import::start_docker_desktop_import,
            docker::import::cancel_docker_desktop_import,
            updater::check_for_updates,
            updater::install_available_update,
        ]);

    match builder.build(tauri::generate_context!()) {
        Ok(app) => {
            app.run(|app_handle, event| match event {
                RunEvent::ExitRequested { api, .. } => {
                    let state = app_handle.state::<AppState>();
                    if state.should_minimize_to_tray() && !state.is_quitting() {
                        api.prevent_exit();
                    } else {
                        state.shutdown_all_background_services();
                    }
                }
                RunEvent::Exit => {
                    let state = app_handle.state::<AppState>();
                    state.shutdown_all_background_services();
                }
                _ => {}
            });
        }
        Err(err) => {
            #[allow(
                clippy::print_stderr,
                reason = "fatal startup error before Tauri UI or tracing is initialized"
            )]
            {
                eprintln!("Keel failed to start: {err}");
            }
        }
    }
}
