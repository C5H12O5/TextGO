use super::pin::{is_pin_open, pin_frame, pin_source_focus, PIN_WINDOW, TOOLBAR_DOCKED};
use crate::error::AppError;
use crate::input::lock_enigo;
use crate::platform;
use crate::TOOLBAR_MENU_OPEN;
use enigo::Mouse;
use log::debug;
use serde::{Deserialize, Serialize};
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};
use tauri::{
    AppHandle, Emitter, LogicalPosition, LogicalSize, Manager, Monitor, Position, WebviewWindow,
};

// structure to hold window placement information
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowPlacement {
    pub screen_size: Option<LogicalSize<f64>>,
    pub screen_position: Option<LogicalPosition<f64>>,
    pub window_position: LogicalPosition<f64>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ToolbarPosition {
    Top,
    TopRight,
    Right,
    Bottom,
    BottomRight,
}

// window position offset from cursor
const WINDOW_OFFSET: i32 = 5;

// additional toolbar offset range in logical pixels, matching TOOLBAR_POSITION_OFFSET
const TOOLBAR_POSITION_OFFSET_MIN: i32 = -200;
const TOOLBAR_POSITION_OFFSET_MAX: i32 = 200;

// bottom safe area offset to avoid taskbar/dock
const SAFE_AREA_BOTTOM: i32 = 80;

// transparent padding around the visible toolbar, matching the toolbar page layout
const TOOLBAR_INSET: f64 = 5.0;

// gap between a pinned capture and the toolbar docked to it
const DOCKED_TOOLBAR_GAP: f64 = 6.0;

// maximum wait time for window initialization
const INITIALIZATION_TIMEOUT_MS: u64 = 5000;

// maximum time to wait for the popup source application to regain focus
const FOCUS_RESTORE_TIMEOUT_MS: u64 = 1000;

// interval between repeated activation requests while the source is still inactive
const FOCUS_RESTORE_RETRY_MS: u64 = 250;

// maximum time to wait for the source to restore keyboard focus after activation
const FOCUS_READY_TIMEOUT_MS: u64 = 300;

// delay after keyboard focus returns so the source can finish handling activation
const FOCUS_SETTLE_MS: u64 = 50;

// interval between source focus checks
const FOCUS_RESTORE_INTERVAL_MS: u64 = 10;

// initialization flags for popup and toolbar windows
static POPUP_INITIALIZED: AtomicBool = AtomicBool::new(false);
static TOOLBAR_INITIALIZED: AtomicBool = AtomicBool::new(false);
static TOOLBAR_POSITION: Mutex<ToolbarPosition> = Mutex::new(ToolbarPosition::BottomRight);
// logical width of the part of a docked toolbar centered on its capture (the tool row,
// with its padding); the rows below it may be wider and only extend to the right
static DOCKED_TOOLBAR_ANCHOR: Mutex<Option<f64>> = Mutex::new(None);
static TOOLBAR_POSITION_OFFSET: Mutex<(i32, i32)> = Mutex::new((0, 0));
static POPUP_SOURCE_FOCUS: LazyLock<Mutex<Option<platform::FocusTarget>>> =
    LazyLock::new(|| Mutex::new(None));

/// Activate a focus target and wait until it can receive keyboard input.
///
/// The operating system reports the new foreground application before that application has
/// restored its focused control, so input sent as soon as activation is reported can be lost.
async fn restore_focus_with<T, Activate, IsActive, IsReady, Sleep, SleepFuture>(
    target: T,
    activate: Activate,
    is_active: IsActive,
    is_ready: IsReady,
    sleep: Sleep,
) -> Result<(), AppError>
where
    T: Copy,
    Activate: Fn(T) -> Result<(), AppError>,
    IsActive: Fn(T) -> bool,
    IsReady: Fn(T) -> bool,
    Sleep: Fn(Duration) -> SleepFuture,
    SleepFuture: Future<Output = ()>,
{
    activate(target)?;

    let interval = Duration::from_millis(FOCUS_RESTORE_INTERVAL_MS);
    let retry_checks = FOCUS_RESTORE_RETRY_MS / FOCUS_RESTORE_INTERVAL_MS;
    let max_checks = FOCUS_RESTORE_TIMEOUT_MS / FOCUS_RESTORE_INTERVAL_MS;
    let mut active = false;
    for check in 0..=max_checks {
        if is_active(target) {
            active = true;
            break;
        }
        if check == max_checks {
            break;
        }
        // the system can ignore an activation request while windows are still changing
        if check > 0 && check % retry_checks == 0 {
            if let Err(error) = activate(target) {
                debug!("Failed to repeat popup source activation: {}", error);
            }
        }
        sleep(interval).await;
    }
    if !active {
        return Err("Failed to restore focus to popup source application".into());
    }

    // continue after the timeout because some applications never report their focused control
    let ready_checks = FOCUS_READY_TIMEOUT_MS / FOCUS_RESTORE_INTERVAL_MS;
    for check in 0..=ready_checks {
        if is_ready(target) {
            break;
        }
        if check == ready_checks {
            debug!("Popup source did not report keyboard focus before timeout");
            break;
        }
        sleep(interval).await;
    }
    sleep(Duration::from_millis(FOCUS_SETTLE_MS)).await;

    Ok(())
}

/// Activate a focus target and wait until it can receive keyboard input.
pub(crate) async fn restore_focus(target: platform::FocusTarget) -> Result<(), AppError> {
    restore_focus_with(
        target,
        platform::activate_focus_target,
        platform::is_focus_target_active,
        platform::is_focus_target_ready,
        tokio::time::sleep,
    )
    .await
}

/// Show main window.
#[tauri::command]
pub fn show_main_window(app: AppHandle) {
    show_window(&app, "main");
}

/// Hide main window.
#[tauri::command]
pub fn hide_main_window(app: AppHandle) {
    hide_window(&app, "main");
}

/// Toggle main window visibility.
#[tauri::command]
pub fn toggle_main_window(app: AppHandle) {
    toggle_window(&app, "main");
}

/// Navigate to a specific page in the main window.
#[tauri::command]
pub fn navigate_to(app: AppHandle, url: String) {
    if let Some(window) = app.get_webview_window("main") {
        // a stalled load restarts at the destination; a loaded page navigates itself
        if !reload_unfinished_main_page(&window, Some(&url)) {
            let _ = window.emit("goto", url);
        }
    }
    show_window(&app, "main");
}

/// Mark popup window as initialized.
#[tauri::command]
pub fn mark_popup_initialized() {
    POPUP_INITIALIZED.store(true, Ordering::Relaxed);
}

/// Mark toolbar window as initialized.
#[tauri::command]
pub fn mark_toolbar_initialized() {
    TOOLBAR_INITIALIZED.store(true, Ordering::Relaxed);
}

/// Get the stable content scale used to size the toolbar window.
#[tauri::command]
pub fn get_toolbar_zoom_factor() -> f64 {
    #[cfg(target_os = "windows")]
    {
        platform::get_text_scale_factor()
    }
    #[cfg(not(target_os = "windows"))]
    {
        1.0
    }
}

/// Set toolbar native menu open state.
#[tauri::command]
pub fn set_toolbar_menu_open(open: bool) {
    TOOLBAR_MENU_OPEN.store(open, Ordering::Relaxed);
}

/// Set toolbar placement relative to the mouse or selection.
#[tauri::command]
pub fn set_toolbar_position(position: ToolbarPosition) -> Result<(), AppError> {
    *TOOLBAR_POSITION.lock()? = position;
    Ok(())
}

/// Update either toolbar offset without resetting the other axis.
#[tauri::command]
pub fn set_toolbar_position_offset(x: Option<i32>, y: Option<i32>) -> Result<(), AppError> {
    let mut offset = TOOLBAR_POSITION_OFFSET.lock()?;
    if let Some(x) = x {
        offset.0 = x.clamp(TOOLBAR_POSITION_OFFSET_MIN, TOOLBAR_POSITION_OFFSET_MAX);
    }
    if let Some(y) = y {
        offset.1 = y.clamp(TOOLBAR_POSITION_OFFSET_MIN, TOOLBAR_POSITION_OFFSET_MAX);
    }
    Ok(())
}

/// Show popup window and position it near the cursor.
#[tauri::command]
pub fn show_popup(app: AppHandle, payload: String, mouse: Option<bool>) -> Result<(), AppError> {
    *POPUP_SOURCE_FOCUS.lock()? = platform::get_focus_target();

    if let Some(window) = app.get_webview_window("popup") {
        // position window near cursor
        position_window_near_cursor(&window, mouse.unwrap_or(false))?;

        // show and focus window
        if !POPUP_INITIALIZED.load(Ordering::Relaxed) {
            show_window(&app, "popup");
        }

        // wait for initialization and emit event
        wait_and_emit(&POPUP_INITIALIZED, window, payload);
    } else {
        return Err("Popup window not found".into());
    }

    Ok(())
}

/// Show popup window and position it at the given logical position.
#[tauri::command]
pub fn show_popup_sameplace(
    app: AppHandle,
    payload: String,
    placement: WindowPlacement,
) -> Result<(), AppError> {
    let mut source_focus = POPUP_SOURCE_FOCUS.lock()?;
    if source_focus.is_none() {
        *source_focus = platform::get_focus_target();
    }
    drop(source_focus);

    if let Some(window) = app.get_webview_window("popup") {
        // set window position with safe area constraints if screen info is provided
        let position = if let (Some(screen_size), Some(screen_position)) =
            (placement.screen_size, placement.screen_position)
        {
            // get popup window size
            let window_size = window.outer_size()?;
            let scale_factor = window.scale_factor()?;
            let window_width = window_size.width as f64 / scale_factor;
            let window_height = window_size.height as f64 / scale_factor;

            // get screen size and position
            let screen_width = screen_size.width;
            let screen_height = screen_size.height;
            let screen_x = screen_position.x;
            let screen_y = screen_position.y;

            // calculate safe area for window
            let safe_area_bottom = SAFE_AREA_BOTTOM as f64 / scale_factor;
            let min_x = screen_x;
            let max_x = (screen_x + screen_width - window_width).max(min_x);
            let min_y = screen_y;
            let max_y = (screen_y + screen_height - window_height - safe_area_bottom).max(min_y);

            // clamp window position to safe area
            LogicalPosition {
                x: placement.window_position.x.clamp(min_x, max_x),
                y: placement.window_position.y.clamp(min_y, max_y),
            }
        } else {
            // use window position directly if screen info is not available
            placement.window_position
        };

        window.set_position(Position::Logical(position))?;

        // show and focus window
        if !POPUP_INITIALIZED.load(Ordering::Relaxed) {
            show_window(&app, "popup");
        }

        // wait for initialization and emit event
        wait_and_emit(&POPUP_INITIALIZED, window, payload);
    } else {
        return Err("Popup window not found".into());
    }

    Ok(())
}

/// Position toolbar window near the mouse or selection.
///
/// A docked toolbar is centered on its capture by `anchor_width`, the logical width of its
/// first part, or by its whole width when that is not given.
#[tauri::command]
pub fn position_toolbar(
    app: AppHandle,
    mouse: Option<bool>,
    anchor_width: Option<f64>,
) -> Result<(), AppError> {
    if let Some(window) = app.get_webview_window("toolbar") {
        if TOOLBAR_DOCKED.load(Ordering::Relaxed) {
            *DOCKED_TOOLBAR_ANCHOR.lock()? = anchor_width;
            position_docked_toolbar(&app, &window)?;
        } else {
            position_window_near_cursor(&window, mouse.unwrap_or(false))?;
        }
    } else {
        return Err("Toolbar window not found".into());
    }

    Ok(())
}

/// Show toolbar window and position it near the cursor.
///
/// With `docked`, attach it below the pinned screenshot OCR capture instead.
#[tauri::command]
pub fn show_toolbar(
    app: AppHandle,
    payload: String,
    mouse: Option<bool>,
    docked: Option<bool>,
) -> Result<(), AppError> {
    let docked = docked.unwrap_or(false);
    if docked && !is_pin_open() {
        // the pinned capture was closed before its toolbar could be shown
        return Ok(());
    }
    if TOOLBAR_DOCKED.swap(docked, Ordering::Relaxed) && !docked {
        // another selection took over the toolbar; the pin can no longer change tools
        let _ = app.emit_to(PIN_WINDOW, "pin-toolbar-detached", ());
    }
    // the pin window may own focus, so use the application saved when the capture started
    *POPUP_SOURCE_FOCUS.lock()? = if docked {
        pin_source_focus()
    } else {
        platform::get_focus_target()
    };

    if let Some(window) = app.get_webview_window("toolbar") {
        // position before setup so native-menu actions also inherit the current placement
        if docked {
            // the new toolbar reports its tool row once it is laid out
            *DOCKED_TOOLBAR_ANCHOR.lock()? = None;
            position_docked_toolbar(&app, &window)?;
        } else {
            position_window_near_cursor(&window, mouse.unwrap_or(false))?;
        }

        // show window without focusing
        if !TOOLBAR_INITIALIZED.load(Ordering::Relaxed) {
            show_toolbar_regardless(app.clone(), None)?;
        }

        // wait for initialization and emit event
        wait_and_emit(&TOOLBAR_INITIALIZED, window, payload);
    } else {
        return Err("Toolbar window not found".into());
    }

    Ok(())
}

/// Show toolbar window without focusing it.
///
/// When `only_if_hidden` is true, leave an already visible toolbar unchanged.
/// Return an error if the window/panel is missing or a visibility operation fails.
#[tauri::command]
pub fn show_toolbar_regardless(
    app: AppHandle,
    only_if_hidden: Option<bool>,
) -> Result<(), AppError> {
    let window = app
        .get_webview_window("toolbar")
        .ok_or("Toolbar window not found")?;
    if only_if_hidden.unwrap_or(false) && window.is_visible()? {
        return Ok(());
    }

    #[cfg(target_os = "macos")]
    {
        use tauri_nspanel::ManagerExt;

        let panel = app
            .get_webview_panel("toolbar")
            .map_err(|_| "Toolbar panel not found")?;
        // bring to front without making key
        panel.order_front_regardless();
    }
    #[cfg(not(target_os = "macos"))]
    {
        window.show()?;
        // refresh z-order to ensure toolbar stays on top
        window.set_always_on_top(false)?;
        window.set_always_on_top(true)?;
    }

    Ok(())
}

/// Restore focus to the application that opened the popup.
#[tauri::command]
pub async fn focus_popup_source() -> Result<(), AppError> {
    let target = POPUP_SOURCE_FOCUS
        .lock()?
        .take()
        .ok_or("Popup source focus target not found")?;

    restore_focus(target).await
}

/// Wait for window initialization and emit event.
///
/// If already initialized, emit event immediately.
/// Otherwise, spawn async task to wait and then emit.
fn wait_and_emit(flag: &'static AtomicBool, window: WebviewWindow, payload: String) {
    // get window label and construct event name
    let window_label = window.label().to_string();
    let event_name = format!("show-{}", window_label);

    // if already initialized, emit immediately
    if flag.load(Ordering::Relaxed) {
        let _ = window.emit(&event_name, payload);
        return;
    }

    // spawn async task to wait for initialization and send data
    tauri::async_runtime::spawn(async move {
        // wait for initialization with timeout
        const CHECK_INTERVAL_MS: u64 = 10;
        const MAX_CHECKS: u64 = INITIALIZATION_TIMEOUT_MS / CHECK_INTERVAL_MS;
        for _ in 0..MAX_CHECKS {
            tokio::time::sleep(Duration::from_millis(CHECK_INTERVAL_MS)).await;
            if flag.load(Ordering::Relaxed) {
                break;
            }
        }

        // emit event after initialization or timeout
        let _ = window.emit(&event_name, payload);
    });
}

/// Calculate toolbar offsets using its current size in logical pixels.
fn toolbar_position_offset(
    position: ToolbarPosition,
    width: i32,
    height: i32,
    default_offset: i32,
    additional_offset: (i32, i32),
) -> (i32, i32) {
    let (x, y) = match position {
        ToolbarPosition::Top => (-width / 2, -height - WINDOW_OFFSET),
        ToolbarPosition::TopRight => (WINDOW_OFFSET, -height - WINDOW_OFFSET),
        ToolbarPosition::Right => (WINDOW_OFFSET, -height / 2),
        ToolbarPosition::Bottom => (-width / 2, WINDOW_OFFSET),
        ToolbarPosition::BottomRight => (default_offset, default_offset),
    };
    let offset_y = if matches!(position, ToolbarPosition::Top | ToolbarPosition::TopRight) {
        -additional_offset.1
    } else {
        additional_offset.1
    };
    (x + additional_offset.0, y + offset_y)
}

/// Place a toolbar centered below a pinned capture, like a screenshot tool.
///
/// `pin` and `area` are `(x, y, width, height)` and `toolbar` is the toolbar window size
/// including its transparent padding, all in window placement units; `anchor_width` is the
/// width of the window's left part that is centered, so rows below it can grow to the right
/// without moving it. `unit` is placement units per logical pixel, used for the fixed spacing.
/// The toolbar moves above the capture, then inside its bottom edge, when there is no room below.
fn docked_toolbar_origin(
    pin: (f64, f64, f64, f64),
    toolbar: (f64, f64),
    anchor_width: f64,
    area: (f64, f64, f64, f64),
    unit: f64,
) -> (f64, f64) {
    let (pin_x, pin_y, pin_width, pin_height) = pin;
    let (toolbar_width, toolbar_height) = toolbar;
    let (area_x, area_y, area_width, area_height) = area;
    let inset = TOOLBAR_INSET * unit;
    let gap = DOCKED_TOOLBAR_GAP * unit;

    // center the anchored part on the capture; its transparent padding is the same on both sides
    let x = pin_x + (pin_width - anchor_width) / 2.0;
    let max_x = (area_x + area_width - toolbar_width).max(area_x);
    let x = x.clamp(area_x, max_x);

    let below = pin_y + pin_height + gap - inset;
    let above = pin_y - gap + inset - toolbar_height;
    let y = if below + toolbar_height <= area_y + area_height {
        below
    } else if above >= area_y {
        above
    } else {
        // a capture covering the whole screen keeps the toolbar inside its bottom edge
        (pin_y + pin_height - toolbar_height)
            .clamp(area_y, (area_y + area_height - toolbar_height).max(area_y))
    };
    (x, y)
}

/// Attach the toolbar window below the pinned capture.
///
/// Works from the pin frame TextGO placed rather than reading the pin window back, because
/// macOS applies window moves later and Windows logical coordinates depend on each window's
/// monitor.
pub(crate) fn position_docked_toolbar(
    _app: &AppHandle,
    toolbar: &WebviewWindow,
) -> Result<(), AppError> {
    let frame = pin_frame().ok_or("No capture is pinned")?;
    let center_x = frame.x + (frame.width / 2) as i32;
    let center_y = frame.y + (frame.height / 2) as i32;
    let monitor = monitor_at(toolbar, center_x, center_y)?
        .or_else(|| toolbar.current_monitor().ok().flatten())
        .ok_or("No monitor found")?;
    let scale = monitor.scale_factor();
    let work_area = monitor.work_area();
    let toolbar_size = toolbar.outer_size()?;
    let toolbar_scale = toolbar.scale_factor()?;

    // placement units are logical points on macOS and physical pixels on Windows
    #[cfg(target_os = "macos")]
    let (physical_to_placement, unit) = (1.0 / scale, 1.0);
    #[cfg(not(target_os = "macos"))]
    let (physical_to_placement, unit) = (1.0, scale);
    // the toolbar keeps its logical size on the pin's monitor
    let toolbar_logical = (
        toolbar_size.width as f64 / toolbar_scale,
        toolbar_size.height as f64 / toolbar_scale,
    );
    let anchor_logical = DOCKED_TOOLBAR_ANCHOR
        .lock()?
        .map_or(toolbar_logical.0, |width| width.min(toolbar_logical.0));

    let (x, y) = docked_toolbar_origin(
        (
            frame.x as f64,
            frame.y as f64,
            frame.width as f64,
            frame.height as f64,
        ),
        (toolbar_logical.0 * unit, toolbar_logical.1 * unit),
        anchor_logical * unit,
        (
            work_area.position.x as f64 * physical_to_placement,
            work_area.position.y as f64 * physical_to_placement,
            work_area.size.width as f64 * physical_to_placement,
            work_area.size.height as f64 * physical_to_placement,
        ),
        unit,
    );
    #[cfg(target_os = "macos")]
    toolbar.set_position(Position::Logical(LogicalPosition { x, y }))?;
    #[cfg(not(target_os = "macos"))]
    toolbar.set_position(Position::Physical(tauri::PhysicalPosition {
        x: x.round() as i32,
        y: y.round() as i32,
    }))?;
    Ok(())
}

/// Find the monitor containing a cursor location reported by enigo.
///
/// enigo reports physical pixels on Windows and logical points on macOS.
pub(crate) fn monitor_at(
    window: &WebviewWindow,
    x: i32,
    y: i32,
) -> Result<Option<Monitor>, AppError> {
    Ok(window.available_monitors()?.into_iter().find(|m| {
        let pos = m.position();
        let size = m.size();

        // check against physical coordinates on Windows, logical on macOS
        #[cfg(target_os = "windows")]
        {
            x >= pos.x
                && x < pos.x + size.width as i32
                && y >= pos.y
                && y < pos.y + size.height as i32
        }
        #[cfg(not(target_os = "windows"))]
        {
            let scale = m.scale_factor();
            let logical_x = (pos.x as f64 / scale) as i32;
            let logical_y = (pos.y as f64 / scale) as i32;
            let logical_width = (size.width as f64 / scale) as i32;
            let logical_height = (size.height as f64 / scale) as i32;

            x >= logical_x
                && x < logical_x + logical_width
                && y >= logical_y
                && y < logical_y + logical_height
        }
    }))
}

/// Position a window near the mouse or selection with safe area constraints.
fn position_window_near_cursor(window: &WebviewWindow, mouse: bool) -> Result<(), AppError> {
    // get cursor position (may be physical or logical depending on platform)
    let mut mouse_position = true;

    #[allow(unused_mut)]
    let (mut x, mut y) = if mouse {
        // directly use mouse position from enigo
        lock_enigo()?.as_ref()?.location()?
    } else {
        // try to get selection location first, fall back to mouse position if failed
        match platform::get_cursor_location() {
            Ok(location) => {
                mouse_position = false;
                location
            }
            Err(_) => lock_enigo()?.as_ref()?.location()?,
        }
    };

    // get window size
    let window_size = window.outer_size()?;
    let window_width = window_size.width as i32;
    let window_height = window_size.height as i32;

    // get monitor at cursor position
    let monitor = monitor_at(window, x, y)?
        .or_else(|| window.current_monitor().ok().flatten())
        .ok_or_else(|| AppError::from("No monitor found"))?;

    let monitor_size = monitor.size();
    let monitor_position = monitor.position();
    let scale_factor = monitor.scale_factor();

    // convert physical pixels to logical pixels
    #[cfg(target_os = "windows")]
    {
        x = (x as f64 / scale_factor) as i32;
        y = (y as f64 / scale_factor) as i32;
    }

    let window_width = (window_width as f64 / scale_factor) as i32;
    let window_height = (window_height as f64 / scale_factor) as i32;
    let screen_width = (monitor_size.width as f64 / scale_factor) as i32;
    let screen_height = (monitor_size.height as f64 / scale_factor) as i32;
    let screen_x = (monitor_position.x as f64 / scale_factor) as i32;
    let screen_y = (monitor_position.y as f64 / scale_factor) as i32;

    // calculate safe area for window
    let safe_area_bottom = (SAFE_AREA_BOTTOM as f64 / scale_factor) as i32;
    let min_x = screen_x;
    let max_x = (screen_x + screen_width - window_width).max(min_x);
    let min_y = screen_y;
    let max_y = (screen_y + screen_height - window_height - safe_area_bottom).max(min_y);

    // set adjusted window position
    let window_offset = if mouse_position {
        WINDOW_OFFSET
    } else {
        -WINDOW_OFFSET
    };
    let (offset_x, offset_y) = if window.label() == "toolbar" {
        toolbar_position_offset(
            *TOOLBAR_POSITION.lock()?,
            window_width,
            window_height,
            window_offset,
            *TOOLBAR_POSITION_OFFSET.lock()?,
        )
    } else {
        (window_offset, window_offset)
    };
    window.set_position(Position::Logical(LogicalPosition {
        x: (x + offset_x).clamp(min_x, max_x) as f64,
        y: (y + offset_y).clamp(min_y, max_y) as f64,
    }))?;

    Ok(())
}

/// Whether the main window's page has finished loading.
///
/// The main window starts hidden when TextGO minimizes to the tray, so a load that stalls
/// (seen with the dev server while every window loads at once) would otherwise only show up
/// later as a blank window that never recovers.
static MAIN_PAGE_LOADED: AtomicBool = AtomicBool::new(false);

/// When the main window's current load started, or was first found unfinished.
static MAIN_PAGE_WAITING_SINCE: Mutex<Option<Instant>> = Mutex::new(None);

// how long a main page may take to load before showing the window loads it again
const MAIN_PAGE_STALL: Duration = Duration::from_secs(10);

/// Record page loads of every window.
///
/// A reload (a language change, or the dev server) runs a page's startup again, so the toolbar
/// and popup must report again before events are sent to them.
pub fn track_page_load(webview: &tauri::Webview, payload: &tauri::webview::PageLoadPayload<'_>) {
    let loaded = matches!(payload.event(), tauri::webview::PageLoadEvent::Finished);
    debug!(
        "{} window page {}: {}",
        webview.label(),
        if loaded { "loaded" } else { "loading" },
        payload.url()
    );
    match webview.label() {
        "main" => {
            MAIN_PAGE_LOADED.store(loaded, Ordering::Relaxed);
            if let Ok(mut since) = MAIN_PAGE_WAITING_SINCE.lock() {
                *since = (!loaded).then(Instant::now);
            }
        }
        "toolbar" if !loaded => TOOLBAR_INITIALIZED.store(false, Ordering::Relaxed),
        "popup" if !loaded => POPUP_INITIALIZED.store(false, Ordering::Relaxed),
        _ => {}
    }
}

/// Whether a main page load that began at `since` has taken long enough to count as stalled.
///
/// Startup shows the main window before its first load can finish, so a load only counts as
/// stalled once it has run for `MAIN_PAGE_STALL`; one never seen starting is timed from now.
fn main_page_stalled(since: &mut Option<Instant>, now: Instant) -> bool {
    let started = *since.get_or_insert(now);
    if now.duration_since(started) < MAIN_PAGE_STALL {
        return false;
    }
    // the new load gets the same time before it can be restarted again
    *since = Some(now);
    true
}

/// Load the main window's page again if its load has stalled.
///
/// With `destination`, the new load opens that route, because a page that is still loading
/// cannot receive a navigation event. Returns whether the page was loaded again.
fn reload_unfinished_main_page(window: &WebviewWindow, destination: Option<&str>) -> bool {
    if MAIN_PAGE_LOADED.load(Ordering::Relaxed) {
        return false;
    }
    let stalled = MAIN_PAGE_WAITING_SINCE
        .lock()
        .map(|mut since| main_page_stalled(&mut since, Instant::now()))
        .unwrap_or(false);
    if !stalled {
        return false;
    }
    // navigating restarts a load that is stuck; a page that never started has nothing to go back to
    let result = match window.url() {
        Ok(url) if url.scheme() != "about" => {
            let target = destination
                .and_then(|route| url.join(route).ok())
                .unwrap_or(url);
            log::warn!(
                "Main window page never finished loading, loading {} again",
                target
            );
            window.navigate(target)
        }
        _ => {
            log::warn!("Main window page never finished loading, reloading it");
            window.reload()
        }
    };
    if let Err(error) = result {
        log::error!("Failed to reload main window: {}", error);
        return false;
    }
    true
}

/// Show and focus window.
pub fn show_window(app: &AppHandle, label: &str) -> Option<WebviewWindow> {
    if let Some(window) = app.get_webview_window(label) {
        if label == "main" {
            reload_unfinished_main_page(&window, None);
        }
        if window.is_minimized().unwrap_or(false) {
            // unminimize
            let _ = window.unminimize();
        } else {
            // show window
            let _ = window.show();
        }
        // focus window
        let _ = window.set_focus();

        Some(window)
    } else {
        None
    }
}

/// Hide window.
pub fn hide_window(app: &AppHandle, label: &str) -> Option<WebviewWindow> {
    if let Some(window) = app.get_webview_window(label) {
        let _ = window.hide();

        // also hide dock icon on macOS
        #[cfg(target_os = "macos")]
        if label == "main" {
            let _ = app.set_dock_visibility(false);
        }

        Some(window)
    } else {
        None
    }
}

/// Toggle window visibility.
pub fn toggle_window(app: &AppHandle, label: &str) -> Option<WebviewWindow> {
    if let Some(window) = app.get_webview_window(label) {
        // check if window is minimized
        if window.is_minimized().unwrap_or(false) {
            let _ = window.unminimize();
            return Some(window);
        }

        // check if window is not visible
        if !window.is_visible().unwrap_or(false) {
            return show_window(app, label);
        }

        // check if window is not focused
        #[cfg(target_os = "macos")]
        if !window.is_focused().unwrap_or(false) {
            return show_window(app, label);
        }

        // hide when window is visible and not minimized
        hide_window(app, label)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Run focus restoration with simulated platform state and record every delay.
    fn restore_focus_for_test(
        activations: &std::cell::Cell<u32>,
        active_after: Option<u32>,
        ready_after: Option<u32>,
        delays: &std::cell::RefCell<Vec<u64>>,
    ) -> Result<(), AppError> {
        let checks = std::cell::Cell::new(0);
        let ready_checks = std::cell::Cell::new(0);
        tauri::async_runtime::block_on(restore_focus_with(
            (),
            |_| {
                activations.set(activations.get() + 1);
                Ok(())
            },
            |_| {
                checks.set(checks.get() + 1);
                active_after.is_some_and(|after| checks.get() > after)
            },
            |_| {
                ready_checks.set(ready_checks.get() + 1);
                ready_after.is_some_and(|after| ready_checks.get() > after)
            },
            |delay| {
                delays.borrow_mut().push(delay.as_millis() as u64);
                std::future::ready(())
            },
        ))
    }

    #[test]
    fn docked_toolbar_prefers_below_then_above_then_inside_the_capture() {
        let area = (0.0, 0.0, 1000.0, 800.0);
        let toolbar = (210.0, 42.0);

        // below the capture, centered on it
        let (x, y) = docked_toolbar_origin((300.0, 100.0, 400.0, 200.0), toolbar, 210.0, area, 1.0);
        assert_eq!(x, 300.0 + (400.0 - 210.0) / 2.0);
        assert_eq!(y, 300.0 + DOCKED_TOOLBAR_GAP - TOOLBAR_INSET);

        // no room below the capture
        let (_, y) = docked_toolbar_origin((300.0, 500.0, 400.0, 290.0), toolbar, 210.0, area, 1.0);
        assert_eq!(y, 500.0 - DOCKED_TOOLBAR_GAP + TOOLBAR_INSET - 42.0);

        // full-screen capture keeps the toolbar inside it
        let (_, y) = docked_toolbar_origin((0.0, 0.0, 1000.0, 800.0), toolbar, 210.0, area, 1.0);
        assert_eq!(y, 800.0 - 42.0);

        // narrow captures at either screen edge keep the toolbar on screen
        let (x, _) = docked_toolbar_origin((0.0, 100.0, 50.0, 50.0), toolbar, 210.0, area, 1.0);
        assert_eq!(x, 0.0);
        let (x, _) = docked_toolbar_origin((980.0, 100.0, 20.0, 50.0), toolbar, 210.0, area, 1.0);
        assert_eq!(x, 1000.0 - 210.0);

        // physical pixels at 2x scale the fixed spacing too
        let (x, y) = docked_toolbar_origin(
            (600.0, 200.0, 800.0, 400.0),
            (420.0, 84.0),
            420.0,
            (0.0, 0.0, 2000.0, 1600.0),
            2.0,
        );
        assert_eq!(x, 600.0 + (800.0 - 420.0) / 2.0);
        assert_eq!(y, 600.0 + (DOCKED_TOOLBAR_GAP - TOOLBAR_INSET) * 2.0);
    }

    #[test]
    fn main_page_counts_as_stalled_only_after_loading_for_a_while() {
        let start = Instant::now();
        // showing the window during startup never restarts the first load
        let mut since = None;
        assert!(!main_page_stalled(&mut since, start));
        assert_eq!(since, Some(start));
        assert!(!main_page_stalled(
            &mut since,
            start + MAIN_PAGE_STALL - Duration::from_millis(1)
        ));
        // a load still unfinished after the stall time is restarted once, then timed again
        let later = start + MAIN_PAGE_STALL;
        assert!(main_page_stalled(&mut since, later));
        assert_eq!(since, Some(later));
        assert!(!main_page_stalled(
            &mut since,
            later + Duration::from_secs(1)
        ));
    }

    #[test]
    fn docked_toolbar_keeps_its_tool_row_centered_when_options_widen_it() {
        let area = (0.0, 0.0, 1000.0, 800.0);
        let pin = (300.0, 100.0, 400.0, 200.0);
        let (row_only, _) = docked_toolbar_origin(pin, (210.0, 42.0), 210.0, area, 1.0);
        let (with_options, _) = docked_toolbar_origin(pin, (330.0, 80.0), 210.0, area, 1.0);
        assert_eq!(row_only, with_options);

        // wider rows still stay on screen
        let (x, _) =
            docked_toolbar_origin((900.0, 100.0, 100.0, 50.0), (330.0, 80.0), 210.0, area, 1.0);
        assert_eq!(x, 1000.0 - 330.0);
    }

    #[test]
    fn focus_restore_waits_for_keyboard_focus_before_settling() {
        let activations = std::cell::Cell::new(0);
        let delays = std::cell::RefCell::new(Vec::new());
        restore_focus_for_test(&activations, Some(2), Some(3), &delays).unwrap();
        assert_eq!(activations.get(), 1);
        // two inactive checks, three unready checks, then the settle delay
        assert_eq!(*delays.borrow(), [10, 10, 10, 10, 10, FOCUS_SETTLE_MS]);
    }

    #[test]
    fn focus_restore_repeats_ignored_activation_requests() {
        let activations = std::cell::Cell::new(0);
        let delays = std::cell::RefCell::new(Vec::new());
        let retry_checks = (FOCUS_RESTORE_RETRY_MS / FOCUS_RESTORE_INTERVAL_MS) as u32;
        restore_focus_for_test(&activations, Some(retry_checks * 2 + 1), Some(0), &delays).unwrap();
        assert_eq!(activations.get(), 3);
    }

    #[test]
    fn focus_restore_continues_when_keyboard_focus_is_not_reported() {
        let activations = std::cell::Cell::new(0);
        let delays = std::cell::RefCell::new(Vec::new());
        restore_focus_for_test(&activations, Some(0), None, &delays).unwrap();
        let ready_checks = (FOCUS_READY_TIMEOUT_MS / FOCUS_RESTORE_INTERVAL_MS) as usize;
        assert_eq!(delays.borrow().len(), ready_checks + 1);
        assert_eq!(delays.borrow().last(), Some(&FOCUS_SETTLE_MS));
    }

    #[test]
    fn focus_restore_fails_when_source_never_activates() {
        let activations = std::cell::Cell::new(0);
        let delays = std::cell::RefCell::new(Vec::new());
        assert!(restore_focus_for_test(&activations, None, Some(0), &delays).is_err());
        let max_checks = (FOCUS_RESTORE_TIMEOUT_MS / FOCUS_RESTORE_INTERVAL_MS) as usize;
        assert_eq!(delays.borrow().len(), max_checks);
        assert!(delays
            .borrow()
            .iter()
            .all(|delay| *delay == FOCUS_RESTORE_INTERVAL_MS));
    }

    #[test]
    fn toolbar_positions_match_frontend_values() {
        let cases = [
            ("top", (280, 253)),
            ("top-right", (405, 253)),
            ("right", (405, 279)),
            ("bottom", (280, 305)),
            ("bottom-right", (405, 305)),
        ];
        for (value, expected) in cases {
            let position = serde_json::from_value(serde_json::json!(value)).unwrap();
            let (dx, dy) = toolbar_position_offset(position, 240, 42, WINDOW_OFFSET, (0, 0));
            assert_eq!((400 + dx, 300 + dy), expected, "{value}");
        }
    }

    #[test]
    fn default_toolbar_position_preserves_mouse_and_selection_offsets() {
        for offset in [WINDOW_OFFSET, -WINDOW_OFFSET] {
            assert_eq!(
                toolbar_position_offset(ToolbarPosition::BottomRight, 240, 42, offset, (0, 0)),
                (offset, offset)
            );
        }
    }

    #[test]
    fn centered_toolbar_positions_follow_window_size() {
        for (width, height) in [(409, 38), (466, 42), (523, 46)] {
            for position in [ToolbarPosition::Top, ToolbarPosition::Bottom] {
                let (dx, _) =
                    toolbar_position_offset(position, width, height, WINDOW_OFFSET, (0, 0));
                assert!((2 * dx + width).abs() <= 1);
            }
            let (dx, dy) = toolbar_position_offset(
                ToolbarPosition::Right,
                width,
                height,
                WINDOW_OFFSET,
                (0, 0),
            );
            assert_eq!(dx, WINDOW_OFFSET);
            assert!((2 * dy + height).abs() <= 1);
        }
    }

    #[test]
    fn toolbar_offsets_follow_selected_direction_with_both_signs() {
        let cases = [
            ("top", (300, 223), (260, 283)),
            ("top-right", (425, 223), (385, 283)),
            ("right", (425, 309), (385, 249)),
            ("bottom", (300, 335), (260, 275)),
            ("bottom-right", (425, 335), (385, 275)),
        ];
        for (value, positive, negative) in cases {
            let position = serde_json::from_value(serde_json::json!(value)).unwrap();
            for (offset, expected) in [((20, 30), positive), ((-20, -30), negative)] {
                let (dx, dy) = toolbar_position_offset(position, 240, 42, WINDOW_OFFSET, offset);
                assert_eq!((400 + dx, 300 + dy), expected, "{value}: {offset:?}");
            }
        }
    }

    #[test]
    fn toolbar_offset_updates_preserve_other_axis_and_clamp_values() {
        set_toolbar_position_offset(Some(25), Some(-30)).unwrap();
        set_toolbar_position_offset(Some(250), None).unwrap();
        assert_eq!(*TOOLBAR_POSITION_OFFSET.lock().unwrap(), (200, -30));
        set_toolbar_position_offset(None, Some(-250)).unwrap();
        assert_eq!(*TOOLBAR_POSITION_OFFSET.lock().unwrap(), (200, -200));
        set_toolbar_position_offset(Some(0), Some(0)).unwrap();
    }
}
