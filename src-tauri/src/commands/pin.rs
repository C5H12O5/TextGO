use super::capture::{clear_captured_image, CaptureRegion};
// renamed because the close_pin parameter shares the name
use super::window::{position_docked_toolbar, restore_focus as restore_focus_target};
use crate::error::AppError;
use crate::platform::FocusTarget;
use serde::Serialize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use tauri::{AppHandle, Emitter, Manager};

/// Label of the floating window that keeps a captured region on screen.
pub const PIN_WINDOW: &str = "pin";

/// Whether the toolbar is attached below the pinned capture instead of following the cursor.
pub static TOOLBAR_DOCKED: AtomicBool = AtomicBool::new(false);

/// The capture currently shown in the pin window.
struct PinState {
    capture_id: u64,
    // application that had focus before the OCR shortcut, restored before actions run
    focus: Option<FocusTarget>,
    // identifier of that application, which app-specific rules are matched against
    app_id: String,
    // where the pin was last placed, in window placement coordinates (logical points on
    // macOS, physical pixels on Windows), which are also enigo's mouse coordinates;
    // kept here because macOS applies window moves later, so reading them back is stale
    frame: CaptureRegion,
}

static PIN_STATE: Mutex<Option<PinState>> = Mutex::new(None);

/// Move the pin window so that the image it shows starts at a position in window placement
/// coordinates.
fn place_pin_window(app: &AppHandle, x: i32, y: i32) -> Result<(), AppError> {
    let window = app
        .get_webview_window(PIN_WINDOW)
        .ok_or("Pin window not found")?;
    #[cfg(target_os = "macos")]
    window.set_position(tauri::LogicalPosition::new(x as f64, y as f64))?;
    // physical pixels are global on Windows; logical ones depend on the window's current monitor
    #[cfg(not(target_os = "macos"))]
    {
        // Windows places the outer edge, and a borderless window with a shadow keeps an invisible
        // resize border around its content, as thick as the scale of its current monitor asks for
        let outer = window.outer_position()?;
        let inner = window.inner_position()?;
        window.set_position(tauri::PhysicalPosition::new(
            x - (inner.x - outer.x),
            y - (inner.y - outer.y),
        ))?;
    }
    Ok(())
}

/// Show a captured region in the pin window at the place it was taken from.
pub fn show_pin(
    app: &AppHandle,
    capture_id: u64,
    region: CaptureRegion,
    focus: Option<FocusTarget>,
    app_id: String,
) -> Result<(), AppError> {
    let window = app
        .get_webview_window(PIN_WINDOW)
        .ok_or("Pin window not found")?;

    // record the frame first so mouse presses on the new pin are recognized right away
    *PIN_STATE.lock()? = Some(PinState {
        capture_id,
        focus,
        app_id,
        frame: region,
    });

    #[cfg(target_os = "macos")]
    {
        use tauri_nspanel::ManagerExt;

        // resize before moving: AppKit keeps the bottom-left corner when resizing, so a resize
        // after the move would shift the pin by the change in height from the previous capture
        window.set_size(tauri::LogicalSize::new(
            region.width as f64,
            region.height as f64,
        ))?;
        place_pin_window(app, region.x, region.y)?;
        // AppKit panels must be shown from the main thread
        let app_handle = app.clone();
        app.run_on_main_thread(move || match app_handle.get_webview_panel(PIN_WINDOW) {
            // become key to receive Escape and copy shortcuts without activating TextGO
            Ok(panel) => panel.show_and_make_key(),
            Err(_) => log::error!("Pin panel not found"),
        })?;
    }
    #[cfg(not(target_os = "macos"))]
    {
        // move first so a DPI change on the new monitor cannot override the final size
        place_pin_window(app, region.x, region.y)?;
        window.set_size(tauri::PhysicalSize::new(region.width, region.height))?;
        window.show()?;
        // the border above was measured before the window took on the scale of a new monitor
        place_pin_window(app, region.x, region.y)?;
        window.set_always_on_top(false)?;
        window.set_always_on_top(true)?;
        window.set_focus()?;
    }

    window.emit("show-pin", serde_json::json!({ "captureId": capture_id }))?;
    Ok(())
}

/// Whether a capture is currently pinned.
pub fn is_pin_open() -> bool {
    PIN_STATE.lock().map(|s| s.is_some()).unwrap_or(false)
}

/// Whether the given capture is the one currently pinned.
pub fn is_current_pin(capture_id: u64) -> bool {
    PIN_STATE
        .lock()
        .map(|state| state.as_ref().is_some_and(|s| s.capture_id == capture_id))
        .unwrap_or(false)
}

/// Get the capture currently pinned.
///
/// A hidden webview may only load its page once its window is shown, so on the first capture
/// the pin page can start after `show-pin` was sent and asks for the capture instead.
#[tauri::command]
pub fn get_pinned_capture() -> Option<u64> {
    PIN_STATE
        .lock()
        .ok()?
        .as_ref()
        .map(|state| state.capture_id)
}

/// Identifier of the application the pinned capture was taken from.
pub fn pin_source_app_id() -> Option<String> {
    Some(PIN_STATE.lock().ok()?.as_ref()?.app_id.clone())
}

/// Application that had focus when the pinned capture was started.
pub fn pin_source_focus() -> Option<FocusTarget> {
    PIN_STATE.lock().ok()?.as_ref()?.focus
}

/// Frame of the pinned capture in window placement coordinates.
pub fn pin_frame() -> Option<CaptureRegion> {
    PIN_STATE.lock().ok()?.as_ref().map(|state| state.frame)
}

/// Whether a point in enigo mouse coordinates is inside the pin window.
pub fn is_point_in_pin(x: f64, y: f64) -> bool {
    pin_frame().is_some_and(|frame| contains(frame, x, y))
}

fn contains(frame: CaptureRegion, x: f64, y: f64) -> bool {
    let (left, top) = (frame.x as f64, frame.y as f64);
    x >= left && x <= left + frame.width as f64 && y >= top && y <= top + frame.height as f64
}

/// Take the pinned capture's state, only if it is `capture_id` when one is given.
///
/// Checking and taking under one lock keeps a request for a replaced capture from closing
/// the capture that replaced it.
fn take_pin(capture_id: Option<u64>) -> Option<PinState> {
    let mut state = PIN_STATE.lock().ok()?;
    match capture_id {
        Some(id) if state.as_ref().is_none_or(|s| s.capture_id != id) => None,
        _ => state.take(),
    }
}

/// Close the pin window and the toolbar docked to it.
///
/// Returns the focus target saved for the closed capture.
pub fn dismiss_pin(app: &AppHandle) -> Option<FocusTarget> {
    let state = take_pin(None);
    release_pin(app, state.as_ref().map(|state| state.capture_id));
    state.and_then(|state| state.focus)
}

/// Hide the pin window and the toolbar docked to it, and release the capture image.
///
/// `capture_id` is the capture that was pinned, if any; the main window then forgets its text.
fn release_pin(app: &AppHandle, capture_id: Option<u64>) {
    clear_captured_image();

    #[cfg(target_os = "macos")]
    {
        use tauri_nspanel::ManagerExt;
        // AppKit panels must be hidden from the main thread
        let app_handle = app.clone();
        let _ = app.run_on_main_thread(move || {
            if let Ok(panel) = app_handle.get_webview_panel(PIN_WINDOW) {
                panel.hide();
            }
        });
    }
    #[cfg(not(target_os = "macos"))]
    if let Some(window) = app.get_webview_window(PIN_WINDOW) {
        let _ = window.hide();
    }
    let _ = app.emit_to(PIN_WINDOW, "hide-pin", ());
    if let Some(capture_id) = capture_id {
        let _ = app.emit_to(
            "main",
            "pin-closed",
            serde_json::json!({ "captureId": capture_id }),
        );
    }

    if TOOLBAR_DOCKED.swap(false, Ordering::Relaxed) {
        if let Some(toolbar) = app.get_webview_window("toolbar") {
            // the close request is intercepted in lib.rs to hide the toolbar
            let _ = toolbar.close();
        }
    }
}

/// Result of a request to close the pinned capture.
#[derive(Serialize, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ClosedPin {
    /// Whether this request closed the capture; false if it was already closed or replaced.
    closed: bool,
    /// Whether keyboard focus is back in the application the capture was taken from.
    focus_restored: bool,
}

/// Close the pinned capture.
///
/// `capture_id` ignores requests for a capture that has already been replaced.
/// With `restore_focus`, wait until the source application has keyboard focus again,
/// so that pasted results reach it instead of TextGO.
///
/// Reports whether this request closed the capture, so callers can drop work for one the user
/// already dismissed, and whether focus was restored, so keyboard output is never sent to
/// whatever application happens to be in front instead.
#[tauri::command]
pub async fn close_pin(
    app: AppHandle,
    capture_id: Option<u64>,
    restore_focus: Option<bool>,
) -> Result<ClosedPin, AppError> {
    let Some(state) = take_pin(capture_id) else {
        return Ok(ClosedPin {
            closed: false,
            focus_restored: false,
        });
    };
    release_pin(&app, Some(state.capture_id));
    let focus_restored = if restore_focus.unwrap_or(false) {
        restore_pin_source(state.focus, restore_focus_target).await
    } else {
        false
    };
    Ok(ClosedPin {
        closed: true,
        focus_restored,
    })
}

/// Give focus back to the application a capture was taken from.
async fn restore_pin_source<Restore, Restored>(focus: Option<FocusTarget>, restore: Restore) -> bool
where
    Restore: FnOnce(FocusTarget) -> Restored,
    Restored: std::future::Future<Output = Result<(), AppError>>,
{
    let Some(target) = focus else {
        log::warn!("No source application was saved for the closed pin");
        return false;
    };
    match restore(target).await {
        Ok(()) => true,
        Err(error) => {
            // a popup or copy can still run; keyboard output must not
            log::warn!("Failed to restore focus after closing pin: {}", error);
            false
        }
    }
}

/// Pin position at the start of a drag.
#[derive(Serialize)]
pub struct PinPosition {
    /// Window placement coordinates (logical points on macOS, physical pixels on Windows).
    x: f64,
    y: f64,
    /// Placement units per CSS pixel, to convert pointer movement.
    scale: f64,
}

/// Get the pin position used as the origin of a drag.
#[tauri::command]
pub fn get_pin_position(app: AppHandle) -> Result<PinPosition, AppError> {
    let frame = pin_frame().ok_or("No capture is pinned")?;
    #[cfg(target_os = "macos")]
    let scale = {
        let _ = &app;
        1.0
    };
    // WebView2 also scales CSS pixels by the text size from the accessibility settings
    #[cfg(not(target_os = "macos"))]
    let scale = app
        .get_webview_window(PIN_WINDOW)
        .ok_or("Pin window not found")?
        .scale_factor()?
        * crate::platform::get_text_scale_factor();
    Ok(PinPosition {
        x: frame.x as f64,
        y: frame.y as f64,
        scale,
    })
}

/// Move the pin window, keeping a docked toolbar attached.
///
/// `x` and `y` are window placement coordinates, as returned by `get_pin_position`.
#[tauri::command]
pub fn move_pin(app: AppHandle, x: f64, y: f64) -> Result<(), AppError> {
    let (x, y) = (x.round() as i32, y.round() as i32);
    {
        let mut state = PIN_STATE.lock()?;
        let Some(state) = state.as_mut() else {
            return Ok(());
        };
        state.frame.x = x;
        state.frame.y = y;
    }
    place_pin_window(&app, x, y)?;

    if TOOLBAR_DOCKED.load(Ordering::Relaxed) {
        if let Some(toolbar) = app.get_webview_window("toolbar") {
            position_docked_toolbar(&app, &toolbar)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closing_a_replaced_capture_keeps_the_current_pin() {
        let frame = CaptureRegion {
            x: 0,
            y: 0,
            width: 10,
            height: 10,
        };
        *PIN_STATE.lock().unwrap() = Some(PinState {
            capture_id: 2,
            focus: None,
            app_id: String::new(),
            frame,
        });
        assert!(take_pin(Some(1)).is_none());
        assert!(is_current_pin(2));
        assert_eq!(take_pin(Some(2)).map(|state| state.capture_id), Some(2));
        assert!(!is_pin_open());
        assert!(take_pin(Some(2)).is_none());
    }

    #[test]
    fn focus_counts_as_restored_only_when_the_source_was_activated() {
        let restore =
            |result: Result<(), AppError>| move |_target: FocusTarget| std::future::ready(result);
        let source = FocusTarget::default();
        assert!(tauri::async_runtime::block_on(restore_pin_source(
            Some(source),
            restore(Ok(()))
        )));
        assert!(!tauri::async_runtime::block_on(restore_pin_source(
            Some(source),
            restore(Err("source quit".into()))
        )));
        assert!(!tauri::async_runtime::block_on(restore_pin_source(
            None,
            restore(Ok(()))
        )));
    }

    #[test]
    fn pin_hit_testing_includes_the_edges() {
        let frame = CaptureRegion {
            x: -100,
            y: 20,
            width: 50,
            height: 30,
        };
        assert!(contains(frame, -100.0, 20.0));
        assert!(contains(frame, -50.0, 50.0));
        assert!(!contains(frame, -101.0, 30.0));
        assert!(!contains(frame, -75.0, 50.5));
    }
}
