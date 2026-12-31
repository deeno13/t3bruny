//! The desktop shell: tray icon, popover window and plugins. Adapted from t3boat (see NOTICE).

use crate::app::App;
use crate::bruny::AuthEnv;
use crate::clock::SystemClock;
use crate::commands;
use crate::idle_nudge::{self, IdleNudgeAction, IdleNudgeNotifier};
use crate::mcp::McpServer;
use crate::paths::AppPaths;
use crate::worker_pool::WorkerPoolLeaseGuard;
use std::sync::Arc;
use tauri::image::Image;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{
    AppHandle, Emitter, LogicalPosition, Manager, Monitor, PhysicalPosition, Position, Rect,
    WebviewWindow, WindowEvent,
};
use tauri_plugin_autostart::MacosLauncher;
use tauri_plugin_notification::NotificationExt;

const POPOVER: &str = "popover";
const TRAY: &str = "main";
/// macOS tints the black template icon to its menu bar; other trays show it as it is.
const TRAY_ICON: &[u8] = if cfg!(target_os = "macos") {
    include_bytes!("../icons/tray@2x.png")
} else {
    include_bytes!("../icons/32x32.png")
};

pub fn run() {
    tracing_subscriber::fmt()
        .with_env_filter(std::env::var("RUST_LOG").unwrap_or_else(|_| "info".into()))
        .init();
    tauri::Builder::default()
        // First, so a second launch shows the running app and starts nothing else.
        .plugin(tauri_plugin_single_instance::init(|handle, _, _| {
            show_popover(handle, None)
        }))
        .plugin(tauri_plugin_autostart::init(
            MacosLauncher::LaunchAgent,
            None,
        ))
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_opener::init())
        .invoke_handler(commands::handler())
        .setup(|tauri| {
            #[cfg(target_os = "macos")]
            tauri.set_activation_policy(tauri::ActivationPolicy::Accessory);
            start_app(tauri.handle())?;
            build_tray(tauri.handle())?;
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building t3bruny")
        .run(|handle, event| match event {
            // A tray app keeps running with its window closed.
            tauri::RunEvent::ExitRequested {
                api, code: None, ..
            } => api.prevent_exit(),
            // The process ends without dropping anything, and an SSH session left behind would
            // keep its machine from pausing.
            tauri::RunEvent::Exit => {
                let app = handle.state::<Arc<App>>();
                // Takes a while, in which a closed tunnel could be opened again.
                restore_stay_awake(&app);
                app.connect.cancel_all();
                app.proxies.stop_all();
                app.transport.close_all();
                app.close_pulls();
            }
            _ => {}
        });
}

fn start_app(handle: &AppHandle) -> anyhow::Result<()> {
    let ui = handle.clone();
    let emit = Box::new(move |topic: &'static str, value| {
        let _ = ui.emit(topic, value);
    });
    let leases = Arc::new(WorkerPoolLeaseGuard::default());
    let app = App::new(
        AppPaths::for_user()?,
        AuthEnv::from_process(),
        Arc::new(SystemClock),
        leases.clone(),
        emit,
    )?;
    leases.bind(&app);
    // Again on every launch: the app may have moved since.
    if app.settings().launch_at_login
        && let Err(e) = commands::apply_launch_at_login(handle, true)
    {
        tracing::warn!("could not set launch at login: {e}");
    }
    handle.manage(app.clone());
    let mcp = McpServer::new(app.clone());
    handle.manage(mcp.clone());
    tauri::async_runtime::spawn(async move {
        if let Err(e) = mcp.start().await {
            tracing::warn!("could not start the MCP server: {e:#}");
        }
    });
    start_idle_nudges(handle, &app);
    #[cfg(target_os = "macos")]
    {
        let app = app.clone();
        crate::power::before_sleep_or_power_off(move || restore_stay_awake(&app));
    }
    tauri::async_runtime::spawn(app.run());
    Ok(())
}

/// Runs in `setup`, so on the main thread, which the notification delegate needs.
fn start_idle_nudges(handle: &AppHandle, app: &Arc<App>) {
    let (events, mut received) = tokio::sync::mpsc::unbounded_channel();
    let ui = handle.clone();
    let native = idle_nudge::install_native(
        Box::new(move |task| {
            let _ = ui.run_on_main_thread(task);
        }),
        events,
    );
    let notifier: Arc<dyn IdleNudgeNotifier> = match native {
        Some(native) => native,
        None => Arc::new(PlainNotifier(handle.clone())),
    };
    app.idle_nudges.set_notifier(notifier);
    let (handle, app) = (handle.clone(), app.clone());
    tauri::async_runtime::spawn(async move {
        while let Some(event) = received.recv().await {
            if event.action == IdleNudgeAction::OpenApp {
                let ui = handle.clone();
                let _ = handle.run_on_main_thread(move || show_popover(&ui, None));
                continue;
            }
            // Apart, so that a slow pause holds up no other click.
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                app.handle_idle_nudge_event(event).await;
            });
        }
    });
}

/// Without native actions: a notification that only says so. The popover has the buttons.
struct PlainNotifier(AppHandle);

impl IdleNudgeNotifier for PlainNotifier {
    fn backend(&self) -> idle_nudge::NotificationBackend {
        idle_nudge::NotificationBackend::UnbundledFallback
    }

    /// Nothing says so here.
    fn is_refused(&self) -> bool {
        false
    }

    fn deliver(&self, nudge: &idle_nudge::IdleNudge) {
        let shown = self.0.notification().builder().title(nudge.title()).show();
        if let Err(e) = shown {
            tracing::warn!("could not show an Idle Nudge: {e}");
        }
    }

    fn pause_failed(&self, _vm_id: &str, title: &str, reason: &str) {
        let notification = self.0.notification().builder();
        if let Err(e) = notification.title(title).body(reason).show() {
            tracing::warn!("could not show that a pause failed: {e}");
        }
    }

    fn clear(&self, _vm_id: &str) {}
}

fn build_tray(handle: &AppHandle) -> tauri::Result<()> {
    let open = MenuItem::with_id(handle, "open", "Open t3bruny", true, None::<&str>)?;
    let quit = MenuItem::with_id(handle, "quit", "Quit t3bruny", true, None::<&str>)?;
    TrayIconBuilder::with_id(TRAY)
        .icon_templated(Image::from_bytes(TRAY_ICON)?)
        .tooltip("t3bruny")
        .menu(&Menu::with_items(handle, &[&open, &quit])?)
        .show_menu_on_left_click(false)
        .on_menu_event(|handle, event| match event.id.as_ref() {
            "open" => show_popover(handle, None),
            "quit" => handle.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                rect: icon,
                position: cursor,
                ..
            } = event
            {
                toggle_popover(tray.app_handle(), Anchor { icon, cursor });
            }
        })
        .build(handle)?;

    if let Some(popover) = handle.get_webview_window(POPOVER) {
        let handle = handle.clone();
        popover.on_window_event(move |event| match event {
            WindowEvent::Focused(false) => hide_popover(&handle),
            // The popover lives as long as the app: closing it only hides it.
            WindowEvent::CloseRequested { api, .. } => {
                api.prevent_close();
                hide_popover(&handle);
            }
            _ => {}
        });
    }
    Ok(())
}

/// Puts back what Stay Awake changed, and returns only then: the process ends or the Mac sleeps
/// next.
fn restore_stay_awake(app: &Arc<App>) {
    let app = app.clone();
    // Not on this thread, so that what it tells the UI waits its turn on the event loop.
    let restore =
        tauri::async_runtime::spawn(async move { app.restore_all_work_stay_awake().await });
    let _ = tauri::async_runtime::block_on(restore);
}

/// The clicked tray icon, and the cursor that says which screen it is on: each has its own menu
/// bar on macOS.
struct Anchor {
    icon: Rect,
    cursor: PhysicalPosition<f64>,
}

fn toggle_popover(handle: &AppHandle, anchor: Anchor) {
    let Some(popover) = handle.get_webview_window(POPOVER) else {
        return;
    };
    if popover.is_visible().unwrap_or(false) {
        hide_popover(handle);
    } else {
        show_popover(handle, Some(anchor));
    }
}

fn show_popover(handle: &AppHandle, anchor: Option<Anchor>) {
    let Some(popover) = handle.get_webview_window(POPOVER) else {
        return;
    };
    let anchor = anchor.or_else(|| {
        let icon = handle.tray_by_id(TRAY)?.rect().ok()??;
        Some(Anchor {
            icon,
            cursor: handle.cursor_position().ok()?,
        })
    });
    if let Some(at) = anchor.and_then(|a| position(handle, &popover, &a)) {
        let _ = popover.set_position(at);
    }
    let _ = popover.show();
    let _ = popover.set_focus();
    set_open(handle, true);
}

fn hide_popover(handle: &AppHandle) {
    if let Some(popover) = handle.get_webview_window(POPOVER) {
        let _ = popover.hide();
    }
    set_open(handle, false);
}

fn set_open(handle: &AppHandle, open: bool) {
    if let Some(app) = handle.try_state::<Arc<App>>() {
        app.set_popover_open(open);
    }
}

/// Under the tray icon, or above it for a bottom taskbar, kept on the icon's screen.
///
/// macOS reports the icon in points times its own screen's scale and each monitor in points times
/// its scale, so with mixed scales those "physical" ranges overlap: there everything is worked out
/// in points. Elsewhere physical coordinates are one consistent space.
fn position(handle: &AppHandle, popover: &WebviewWindow, anchor: &Anchor) -> Option<Position> {
    const GAP: f64 = 6.0;
    const MENU_BAR_POINTS: f64 = 24.0;
    let macos = cfg!(target_os = "macos");
    let unit = |m: &Monitor| if macos { m.scale_factor() } else { 1.0 };
    let icon_on = |m: &Monitor| {
        let at = anchor.icon.position.to_physical::<f64>(m.scale_factor());
        let size = anchor.icon.size.to_physical::<f64>(m.scale_factor());
        let u = unit(m);
        (at.x / u, at.y / u, size.width / u, size.height / u)
    };
    let bounds = |m: &Monitor| {
        let (at, size, u) = (m.position(), m.size(), unit(m));
        (
            f64::from(at.x) / u,
            f64::from(at.y) / u,
            f64::from(size.width) / u,
            f64::from(size.height) / u,
        )
    };
    let holds = |m: &Monitor, x: f64, y: f64| {
        let (mx, my, mw, mh) = bounds(m);
        x >= mx && x < mx + mw && y >= my && y < my + mh
    };

    let monitors = handle.available_monitors().ok()?;
    let monitor = if macos {
        // Of the screens that could hold it, the one where the icon is as tall as a menu bar.
        let off = |m: &Monitor| (icon_on(m).3 / MENU_BAR_POINTS).ln().abs();
        let candidates = monitors
            .iter()
            .filter(|m| holds(m, icon_on(m).0, icon_on(m).1));
        candidates.min_by(|a, b| off(a).total_cmp(&off(b)))
    } else {
        monitors
            .iter()
            .find(|m| holds(m, anchor.cursor.x, anchor.cursor.y))
    }?;

    let scale = if macos { 1.0 } else { monitor.scale_factor() };
    let size = popover
        .outer_size()
        .ok()?
        .to_logical::<f64>(popover.scale_factor().ok()?);
    let (width, height, gap) = (size.width * scale, size.height * scale, GAP * scale);
    let (ix, iy, iw, ih) = icon_on(monitor);
    let (mx, my, mw, mh) = bounds(monitor);
    let x = (ix + iw / 2.0 - width / 2.0).clamp(mx + gap, (mx + mw - width - gap).max(mx + gap));
    let y = if iy < my + mh / 2.0 {
        iy + ih + gap
    } else {
        iy - height - gap
    };
    Some(if macos {
        LogicalPosition::new(x, y).into()
    } else {
        PhysicalPosition::new(x, y).into()
    })
}
