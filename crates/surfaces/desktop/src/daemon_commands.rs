use crate::daemon::{DaemonNotification, DaemonSettings, DaemonSupervisor, NotificationRoute, notification_route_for};
use crate::window_state::WindowStateStore;
use crate::state::{DesktopSnapshot, DesktopState, WorkMode};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tauri::{Manager, State};

type D<'a> = State<'a, Arc<DaemonSupervisor>>;

pub fn snapshot(state: &DesktopState, daemon: &DaemonSupervisor) -> DesktopSnapshot {
    let mut s = state.snapshot();
    let info = daemon.info();
    s.daemon_status = info.status.clone();
    s.daemon = Some(info);
    s
}

fn system_notification(kind: &str) {
    let body = match kind {
        "approval" => "有任务等待你的批准",
        "question" => "有任务需要你的处理",
        "failed" => "任务执行失败",
        "completed" => "任务已完成",
        _ => return,
    };
    std::thread::spawn(move || {
        #[cfg(target_os = "linux")]
        let mut cmd = {
            let mut c = std::process::Command::new("notify-send");
            c.args(["--app-name=MicroCrab", "MicroCrab", body]);
            c
        };
        #[cfg(target_os = "macos")]
        let mut cmd = {
            let mut c = std::process::Command::new("osascript");
            c.args([
                "-e",
                &format!("display notification \"{body}\" with title \"MicroCrab\""),
            ]);
            c
        };
        #[cfg(windows)]
        let mut cmd = {
            use std::os::windows::process::CommandExt;
            let mut c = std::process::Command::new("powershell");
            c.creation_flags(0x08000000);
            c.args(["-NoProfile","-NonInteractive","-Command",&format!(
                "[Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime] > $null; $t = [Windows.UI.Notifications.ToastNotificationManager]::GetTemplateContent([Windows.UI.Notifications.ToastTemplateType]::ToastText02); $x = $t.GetElementsByTagName('text'); $x.Item(0).AppendChild($t.CreateTextNode('MicroCrab')) > $null; $x.Item(1).AppendChild($t.CreateTextNode('{body}')) > $null; [Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier('site.zhihou.microcrab.desktop').Show([Windows.UI.Notifications.ToastNotification]::new($t))"
            )]);
            c
        };
        let _ = cmd
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    });
}

pub fn setup(app: &tauri::AppHandle) -> Result<(), Box<dyn std::error::Error>> {
    let d = app.state::<Arc<DaemonSupervisor>>().inner().clone();
    let state = app.state::<DesktopState>().inner().clone();
    let root = std::env::var_os("MICROCRAB_DESKTOP_DATA_DIR")
        .map(std::path::PathBuf::from)
        .map(Ok)
        .unwrap_or_else(|| app.path().app_local_data_dir())?;
    let settings = root.join("desktop-settings.json");
    let window_state_path = root.join("window-state.json");
    let win_store = app.state::<WindowStateStore>().inner();
    let saved_layout = win_store.init(window_state_path);
    d.configure_paths(root, settings)?;
    let mode = d.saved_mode();
    state.set_work_mode(mode.clone());

    let handle = app.clone();
    let weak = Arc::downgrade(&d);
    d.set_notifier(Arc::new(move |n| {
        let focused = handle
            .get_webview_window("main")
            .and_then(|w| w.is_focused().ok())
            .unwrap_or(false);
        let Some(d) = weak.upgrade() else { return };
        let mut notification = n.clone();
        match notification_route_for(focused, &notification.kind) {
            NotificationRoute::Suppress => {}
            NotificationRoute::InApp => d.record_notification(notification),
            NotificationRoute::System => {
                system_notification(&notification.kind);
                notification.background = true;
                d.record_notification(notification);
            }
        }
    }));

    if let Some(win) = app.get_webview_window("main") {
        let _ = win.set_size(tauri::Size::Logical(tauri::LogicalSize::new(
            f64::from(saved_layout.width),
            f64::from(saved_layout.height),
        )));
        if let (Some(x), Some(y)) = (saved_layout.x, saved_layout.y) {
            let _ = win.set_position(tauri::Position::Physical(tauri::PhysicalPosition::new(x, y)));
        }
        if saved_layout.maximized {
            let _ = win.maximize();
        }
        let h = app.clone();
        win.on_window_event(move |event| {
            match event {
                tauri::WindowEvent::Resized(_) | tauri::WindowEvent::Moved(_) => {
                    if let Some(w) = h.get_webview_window("main") {
                        let scale = w.scale_factor().unwrap_or(1.0).max(0.5);
                        let maximized = w.is_maximized().unwrap_or(false);
                        let size = w.inner_size().ok().map(|s| {
                            (
                                (f64::from(s.width) / scale).round() as u32,
                                (f64::from(s.height) / scale).round() as u32,
                            )
                        });
                        let pos = w.outer_position().ok().map(|p| (p.x, p.y));
                        h.state::<WindowStateStore>().update_geometry(
                            size.map(|s| s.0),
                            size.map(|s| s.1),
                            pos.map(|p| p.0),
                            pos.map(|p| p.1),
                            Some(maximized),
                        );
                    }
                }
                tauri::WindowEvent::CloseRequested { api, .. } => {
                if ALLOW_EXIT.load(Ordering::SeqCst) {
                    return;
                }
                api.prevent_close();
                let d = h.state::<Arc<DaemonSupervisor>>().inner().clone();
                if d.info().running_tasks > 0 {
                    if let Some(w) = h.get_webview_window("main") {
                        let _ =
                            w.eval("window.dispatchEvent(new Event('microcrab-confirm-exit'));");
                    }
                } else {
                    begin_exit(h.clone());
                }
                }
                _ => {}
            }
        });
    }
    if mode == WorkMode::LocalDaemon {
        tauri::async_runtime::spawn(async move {
            let _guard = d.mode_lock.lock().await;
            if state.work_mode() == WorkMode::LocalDaemon {
                let _ = d.start().await;
            }
        });
    }
    Ok(())
}

static ALLOW_EXIT: AtomicBool = AtomicBool::new(false);
static EXITING: AtomicBool = AtomicBool::new(false);

fn begin_exit(app: tauri::AppHandle) {
    if EXITING.swap(true, Ordering::SeqCst) {
        return;
    }
    tauri::async_runtime::spawn(async move {
        let d = app.state::<Arc<DaemonSupervisor>>().inner().clone();
        d.cancel_starting();
        d.stop().await;
        ALLOW_EXIT.store(true, Ordering::SeqCst);
        app.exit(0);
    });
}

#[tauri::command]
pub async fn desktop_exit(app: tauri::AppHandle) -> Result<(), String> {
    begin_exit(app);
    Ok(())
}

#[tauri::command]
pub fn desktop_focus_window(app: tauri::AppHandle) -> Result<(), String> {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.unminimize();
        w.set_focus().map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[tauri::command]
pub async fn desktop_daemon_start(d: D<'_>, state: State<'_, DesktopState>) -> Result<(), String> {
    let _guard = d.mode_lock.lock().await;
    if state.work_mode() != WorkMode::LocalDaemon {
        return Err("desktop is in server mode".into());
    }
    d.start().await
}

#[tauri::command]
pub async fn desktop_daemon_stop(
    d: D<'_>,
    state: State<'_, DesktopState>,
    confirmed: Option<bool>,
) -> Result<(), String> {
    if d.info().running_tasks > 0 && confirmed != Some(true) {
        return Err("confirmation_required".into());
    }
    d.cancel_starting();
    let _guard = d.mode_lock.lock().await;
    let _ = state;
    d.stop().await;
    Ok(())
}

#[tauri::command]
pub async fn desktop_daemon_restart(
    d: D<'_>,
    state: State<'_, DesktopState>,
    confirmed: Option<bool>,
) -> Result<(), String> {
    let _guard = d.mode_lock.lock().await;
    if state.work_mode() != WorkMode::LocalDaemon {
        return Err("desktop is in server mode".into());
    }
    if d.info().running_tasks > 0 && confirmed != Some(true) {
        return Err("confirmation_required".into());
    }
    d.restart().await
}

#[tauri::command]
pub fn desktop_daemon_logs(d: D<'_>) -> Vec<String> {
    d.logs()
}

#[tauri::command]
pub fn desktop_daemon_check_executable(d: D<'_>) -> Result<String, String> {
    d.check_executable()
}

#[tauri::command]
pub async fn desktop_daemon_configure(
    d: D<'_>,
    state: State<'_, DesktopState>,
    settings: DaemonSettings,
) -> Result<(), String> {
    let _guard = d.mode_lock.lock().await;
    d.update_settings(settings)?;
    d.persist(&state.work_mode())
}

#[tauri::command]
pub fn desktop_daemon_dismiss_notification(d: D<'_>, id: u64) {
    d.dismiss_notification(id);
}

#[tauri::command]
pub fn desktop_notify_event(
    app: tauri::AppHandle,
    d: D<'_>,
    state: State<'_, DesktopState>,
    session_id: String,
    kind: String,
) -> Result<(), String> {
    // The local daemon already publishes these events for every session.
    if state.work_mode() == WorkMode::LocalDaemon {
        return Ok(());
    }
    let focused = app
        .get_webview_window("main")
        .and_then(|w| w.is_focused().ok())
        .unwrap_or(true);
    let id = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|dur| dur.as_millis() as u64)
        .unwrap_or(1);
    match notification_route_for(focused, &kind) {
        NotificationRoute::Suppress => {}
        NotificationRoute::InApp => {
            d.record_notification(DaemonNotification {
                id,
                session_id,
                kind,
                background: false,
                request_id: None,
            });
        }
        NotificationRoute::System => {
            system_notification(&kind);
            d.record_notification(DaemonNotification {
                id,
                session_id,
                kind,
                background: true,
                request_id: None,
            });
        }
    }
    Ok(())
}
