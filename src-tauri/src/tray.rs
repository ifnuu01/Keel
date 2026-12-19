use crate::contracts::TrayCloseBehavior;
use crate::docker::EngineLifecycleState;
use crate::state::{AppState, KEEL_APP_NAME, KEEL_WSL_DISTRO};
use crate::telemetry::{self, TELEMETRY_EVENT_NAME};
use crate::wsl::build_hidden_command;
use tauri::image::Image;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{
    AppHandle, CloseRequestApi, Emitter, Manager, WebviewUrl, WebviewWindowBuilder, Window,
};
use tracing::{error, info, warn};

pub const MAIN_WINDOW_LABEL: &str = "main";
const MAIN_WINDOW_WIDTH: f64 = 1240.0;
const MAIN_WINDOW_HEIGHT: f64 = 800.0;
const MAIN_WINDOW_MIN_WIDTH: f64 = 960.0;
const MAIN_WINDOW_MIN_HEIGHT: f64 = 640.0;

const TRAY_ID: &str = "keel-tray";
const TRAY_OPEN_ID: &str = "tray_open_keel";
const TRAY_SLEEP_ENGINE_ID: &str = "tray_sleep_engine";
const TRAY_RESTART_ENGINE_ID: &str = "tray_restart_engine";
const TRAY_QUIT_ID: &str = "tray_quit_keel";

const EMBEDDED_TRAY_ICON_PNG: &[u8] = include_bytes!("../icons/32x32.png");

/// Recreates (or shows/focuses) the `"main"` `WebView2` window and resumes telemetry + event bridge.
///
/// Serialized by `window_lifecycle_lock` so rapid tray clicks or single-instance activations
/// never spawn duplicate `"main"` windows or panic.
pub fn ensure_main_window(app: &AppHandle) {
    let state = app.state::<AppState>();
    let _guard = state.window_lifecycle_lock.lock();

    if let Some(existing) = app.get_webview_window(MAIN_WINDOW_LABEL) {
        let _ = existing.unminimize();
        let _ = existing.show();
        let _ = existing.set_focus();
        state.telemetry_controller.start(app.clone());
        state.start_docker_event_bridge(app.clone());
        return;
    }

    match WebviewWindowBuilder::new(app, MAIN_WINDOW_LABEL, WebviewUrl::App("index.html".into()))
        .title(KEEL_APP_NAME)
        .inner_size(MAIN_WINDOW_WIDTH, MAIN_WINDOW_HEIGHT)
        .min_inner_size(MAIN_WINDOW_MIN_WIDTH, MAIN_WINDOW_MIN_HEIGHT)
        .resizable(true)
        .center()
        .decorations(false)
        .build()
    {
        Ok(window) => {
            let _ = window.show();
            let _ = window.set_focus();
            state.telemetry_controller.start(app.clone());
            state.start_docker_event_bridge(app.clone());
        }
        Err(err) => {
            error!(error = %err, "Failed to recreate Keel main window from tray");
        }
    }
}

/// Initiates a non-blocking graceful quit: stops UI tasks, hides the main window,
/// performs bounded parallel container shutdown + `keel-wsl` termination on the async runtime,
/// and then calls `app.exit(0)`.
pub fn spawn_graceful_quit(app: AppHandle) {
    let state = app.state::<AppState>();
    if !state.begin_quitting() {
        return;
    }
    state.stop_background_ui_tasks();
    if let Some(window) = app.get_webview_window(MAIN_WINDOW_LABEL) {
        let _ = window.hide();
    }
    tauri::async_runtime::spawn(async move {
        let exit_state = app.state::<AppState>();
        exit_state.shutdown_all_background_services_graceful().await;
        app.exit(0);
    });
}

/// Handles `WindowEvent::CloseRequested` on the `"main"` window according to [`TrayCloseBehavior`].
pub fn handle_main_window_close_requested(window: &Window, api: &CloseRequestApi) {
    let state = window.state::<AppState>();
    // Always suspend telemetry & active UI channels before hiding or destroying the window.
    state.stop_background_ui_tasks();

    if state.is_quitting() {
        return;
    }

    if !state.should_minimize_to_tray() {
        api.prevent_close();
        spawn_graceful_quit(window.app_handle().clone());
        return;
    }

    api.prevent_close();
    match state.tray_close_behavior() {
        TrayCloseBehavior::HideWindow => {
            if let Err(err) = window.hide() {
                warn!(error = %err, "Failed to hide main window on close-to-tray");
            }
        }
        TrayCloseBehavior::DestroyWebview => {
            if let Err(err) = window.destroy() {
                warn!(error = %err, "Failed to destroy main window on close-to-tray");
            }
        }
    }
}

/// Restarts the Docker Engine inside `keel-wsl` (with `CREATE_NO_WINDOW`) and reconnects bollard.
fn spawn_restart_engine_from_tray(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        info!("Restart Engine requested from system tray");
        let _ = tokio::task::spawn_blocking(|| {
            let mut cmd = build_hidden_command("wsl.exe");
            cmd.args([
                "-d",
                KEEL_WSL_DISTRO,
                "-u",
                "root",
                "--",
                "sh",
                "-c",
                "service docker restart || rc-service docker restart || true",
            ]);
            let _ = cmd.output();
        })
        .await;

        let state = app.state::<AppState>();
        let reconnect_res = state.reconnect_docker_client().await;
        if let Err(err) = &reconnect_res {
            warn!(error = %err, "Docker Engine reconnect after tray restart reported offline");
        }

        if app.get_webview_window(MAIN_WINDOW_LABEL).is_some() {
            if reconnect_res.is_ok() {
                state.start_docker_event_bridge(app.clone());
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
            if let Some(window) = app.get_webview_window(MAIN_WINDOW_LABEL) {
                let _ = window.emit(TELEMETRY_EVENT_NAME, &snapshot);
            }
        }
    });
}

/// Updates the tray icon tooltip to reflect Running, Sleeping, Waking, or Stopped engine state.
pub fn update_tray_engine_state(app: &AppHandle, state: EngineLifecycleState) {
    let tooltip = match state {
        EngineLifecycleState::Running => "Keel · Engine Running",
        EngineLifecycleState::Sleeping => "Keel · Sleeping (CLI wake ready)",
        EngineLifecycleState::Waking => "Keel · Waking Engine...",
        EngineLifecycleState::Stopped => "Keel · Engine Stopped",
    };
    if let Some(tray) = app.tray_by_id(TRAY_ID) {
        let _ = tray.set_tooltip(Some(tooltip));
    }
}

/// Puts `keel-wsl` to sleep while keeping the Named Pipe bridge open for CLI wake-on-demand.
fn spawn_sleep_engine_from_tray(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let state = app.state::<AppState>();
        let status = state.sleep_engine().await;
        let _ = app.emit(crate::commands::ENGINE_STATUS_EVENT, &status);
        if let Some(window) = app.get_webview_window(MAIN_WINDOW_LABEL) {
            let configured_gb = state.config.read().await.wsl_memory_gb;
            let active_alerts = state.telemetry.read().await.active_alerts;
            let snapshot = telemetry::sample_once(None, configured_gb, active_alerts).await;
            {
                let mut guard = state.telemetry.write().await;
                *guard = snapshot.clone();
            }
            let _ = window.emit(TELEMETRY_EVENT_NAME, &snapshot);
        }
    });
}

/// Builds and registers Keel's Windows system tray icon and context menu.
pub fn setup_system_tray(app: &tauri::App) -> tauri::Result<()> {
    let open_item = MenuItem::with_id(app, TRAY_OPEN_ID, "Open Keel", true, None::<&str>)?;
    let sleep_item = MenuItem::with_id(
        app,
        TRAY_SLEEP_ENGINE_ID,
        "Sleep Engine (Keep CLI Ready)",
        true,
        None::<&str>,
    )?;
    let restart_item = MenuItem::with_id(
        app,
        TRAY_RESTART_ENGINE_ID,
        "Restart Engine",
        true,
        None::<&str>,
    )?;
    let separator = PredefinedMenuItem::separator(app)?;
    let quit_item = MenuItem::with_id(app, TRAY_QUIT_ID, "Quit Keel", true, None::<&str>)?;

    let menu = Menu::with_items(
        app,
        &[
            &open_item,
            &sleep_item,
            &restart_item,
            &separator,
            &quit_item,
        ],
    )?;

    let mut tray_builder = TrayIconBuilder::with_id(TRAY_ID)
        .menu(&menu)
        .tooltip("Keel - Lightweight Docker & Dev Runtime")
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            TRAY_OPEN_ID => ensure_main_window(app),
            TRAY_SLEEP_ENGINE_ID => spawn_sleep_engine_from_tray(app.clone()),
            TRAY_RESTART_ENGINE_ID => spawn_restart_engine_from_tray(app.clone()),
            TRAY_QUIT_ID => spawn_graceful_quit(app.clone()),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                ensure_main_window(tray.app_handle());
            }
        });

    if let Some(icon) = app.default_window_icon().cloned() {
        tray_builder = tray_builder.icon(icon);
    } else if let Ok(icon) = Image::from_bytes(EMBEDDED_TRAY_ICON_PNG) {
        tray_builder = tray_builder.icon(icon);
    }

    let _tray = tray_builder.build(app)?;
    Ok(())
}
