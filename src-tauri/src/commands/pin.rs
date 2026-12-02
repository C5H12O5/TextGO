use super::capture::{clear_captured_image, CaptureRegion};
// renamed because the close_pin parameter shares the name
use super::window::{position_docked_toolbar, restore_focus as restore_focus_target};
use crate::error::AppError;
use crate::platform::FocusTarget;
use log::error;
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
    // where the pin was last placed, in window placement coordinates (logical points on
    // macOS, physical pixels on Windows), which are also enigo's mouse coordinates;
    // kept here because macOS applies window moves later, so reading them back is stale
    frame: CaptureRegion,
}

static PIN_STATE: Mutex<Option<PinState>> = Mutex::new(None);

/// Move the pin window to a position in window placement coordinates.
fn place_pin_window(app: &AppHandle, x: i32, y: i32) -> Result<(), AppError> {
    let window = app
        .get_webview_window(PIN_WINDOW)
        .ok_or("Pin window not found")?;
    #[cfg(target_os = "macos")]
    window.set_position(tauri::LogicalPosition::new(x as f64, y as f64))?;
    // physical pixels are global on Windows; logical ones depend on the window's current monitor
    #[cfg(not(target_os = "macos"))]
    window.set_position(tauri::PhysicalPosition::new(x, y))?;
    Ok(())
}

/// Show a captured region in the pin window at the place it was taken from.
pub fn show_pin(
    app: &AppHandle,
    capture_id: u64,
    region: CaptureRegion,
    focus: Option<FocusTarget>,
) -> Result<(), AppError> {
    let window = app
        .get_webview_window(PIN_WINDOW)
        .ok_or("Pin window not found")?;

    // record the frame first so mouse presses on the new pin are recognized right away
    *PIN_STATE.lock()? = Some(PinState {
        capture_id,
        focus,
        frame: region,
    });
    place_pin_window(app, region.x, region.y)?;

    #[cfg(target_os = "macos")]
    {
        use tauri_nspanel::ManagerExt;

        window.set_size(tauri::LogicalSize::new(
            region.width as f64,
            region.height as f64,
        ))?;
        // AppKit panels must be shown from the main thread
        let app_handle = app.clone();
        app.run_on_main_thread(move || match app_handle.get_webview_panel(PIN_WINDOW) {
            // become key to receive Escape and copy shortcuts without activating TextGO
            Ok(panel) => panel.show_and_make_key(),
            Err(_) => error!("Pin panel not found"),
        })?;
    }
    #[cfg(not(target_os = "macos"))]
    {
        window.set_size(tauri::PhysicalSize::new(region.width, region.height))?;
        window.show()?;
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

/// Close the pin window and the toolbar docked to it.
///
/// Returns the focus target saved for the closed capture.
pub fn dismiss_pin(app: &AppHandle) -> Option<FocusTarget> {
    let state = PIN_STATE.lock().ok().and_then(|mut state| state.take());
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

    if TOOLBAR_DOCKED.swap(false, Ordering::Relaxed) {
        if let Some(toolbar) = app.get_webview_window("toolbar") {
            // the close request is intercepted in lib.rs to hide the toolbar
            let _ = toolbar.close();
        }
    }

    state.and_then(|state| state.focus)
}

/// Close the pinned capture.
///
/// `capture_id` ignores requests for a capture that has already been replaced.
/// With `restore_focus`, wait until the source application has keyboard focus again,
/// so that pasted results reach it instead of TextGO.
///
/// Returns whether a pinned capture was closed, so callers can drop work for one the user
/// already dismissed.
#[tauri::command]
pub async fn close_pin(
    app: AppHandle,
    capture_id: Option<u64>,
    restore_focus: Option<bool>,
) -> Result<bool, AppError> {
    let open = match capture_id {
        Some(id) => is_current_pin(id),
        None => is_pin_open(),
    };
    if !open {
        return Ok(false);
    }
    let focus = dismiss_pin(&app);
    if restore_focus.unwrap_or(false) {
        if let Some(target) = focus {
            if let Err(error) = restore_focus_target(target).await {
                // the action can still run, e.g. a popup or copy does not need the source app
                log::warn!("Failed to restore focus after closing pin: {}", error);
            }
        }
    }
    Ok(true)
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
    #[cfg(not(target_os = "macos"))]
    let scale = app
        .get_webview_window(PIN_WINDOW)
        .ok_or("Pin window not found")?
        .scale_factor()?;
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
