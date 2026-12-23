use super::ocr::{
    saved_ocr_options, start_recognition, warm_up_ocr, OcrInput, OcrOptions, Recognition,
};
use super::pin::{dismiss_pin, is_current_pin, is_pin_open, pin_source_app_id, show_pin};
use super::shortcut::has_ocr_shortcut;
use super::tray::localized_message;
use super::window::monitor_at;
use crate::error::AppError;
use crate::input::lock_enigo;
use crate::platform::{self, FocusTarget};
use crate::SETTINGS_STORE;
use enigo::Mouse;
use image::RgbaImage;
use log::{debug, error};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager, PhysicalPosition, PhysicalSize};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
use tauri_plugin_store::StoreExt;
use tokio::sync::Semaphore;

/// Label of the transparent overlay window used to select a screen region.
pub const CAPTURE_WINDOW: &str = "capture";

// time for windows TextGO just hid (an earlier pin or toolbar) to leave the screen
const WINDOW_HIDE_DELAY_MS: u64 = 80;

// longest wait for the pin to paint the capture before the overlay is removed; usually
// much shorter, but the first capture also waits for the pin page to load
const PIN_READY_TIMEOUT_MS: u64 = 1500;

// selections smaller than this in either dimension (logical pixels) are discarded
const MIN_CAPTURE_SIZE: f64 = 4.0;

/// Whether an OCR shortcut is preparing or showing the selection overlay.
///
/// Mouse shortcuts are ignored meanwhile, and the OCR shortcut cancels the selection.
pub static CAPTURE_ACTIVE: AtomicBool = AtomicBool::new(false);

// bumped by every start and cancel so a slow screen grab can tell it was superseded;
// changed only while holding the CAPTURE_SESSION lock
static CAPTURE_GENERATION: AtomicU64 = AtomicU64::new(0);

// a released selection is being cropped and pinned; the OCR shortcut waits for it
static CAPTURE_PINNING: AtomicBool = AtomicBool::new(false);

// A capture error and the screen recording alert share one native dialog at a time.
static OCR_DIALOG: Semaphore = Semaphore::const_new(1);

// startup has settled and the models for the saved OCR settings were loaded if a shortcut uses
// them; until then, changed settings need no loading of their own
static STARTUP_WARM_UP_DONE: AtomicBool = AtomicBool::new(false);

// held while loading models for changed OCR settings, which are loaded one after another
static OCR_PRELOAD: Mutex<()> = Mutex::new(());

/// A screen region in the coordinate space used for window placement:
/// logical points on macOS and physical pixels on Windows.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CaptureRegion {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// Byte offsets of the red, green and blue channels within a 4-byte pixel.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct PixelLayout {
    pub r: usize,
    pub g: usize,
    pub b: usize,
}

impl PixelLayout {
    /// Blue, green, red, unused alpha in memory: GDI and most macOS displays.
    pub const BGRA: Self = Self { r: 2, g: 1, b: 0 };
}

/// Screen pixels, owned or borrowed from the system to avoid copying a whole display.
pub(crate) type PixelData = Box<dyn AsRef<[u8]> + Send>;

/// The monitor under the overlay, grabbed when the shortcut was pressed.
pub(crate) struct ScreenImage {
    pub width: usize,
    pub height: usize,
    pub stride: usize,
    pub layout: PixelLayout,
    pub data: PixelData,
    // image pixels per overlay CSS pixel; on Windows the monitor scale, until the overlay
    // reports its own ratio with the selection
    pub scale: f64,
    // ICC profile of the color space the pixels are in, e.g. a Mac display's wide-gamut
    // profile; without one, viewers read the pixels as sRGB
    pub icc_profile: Option<Vec<u8>>,
    // the display as macOS returned it, taken by the overlay to keep the screen still
    #[cfg(target_os = "macos")]
    pub display_image: Option<macos::DisplayImage>,
}

impl ScreenImage {
    /// Copy a selection in overlay CSS pixels as an opaque RGBA image.
    fn crop(&self, selection: (f64, f64, f64, f64)) -> Result<RgbaImage, AppError> {
        let (width, height, rgba) = self.crop_rgba(selection);
        RgbaImage::from_raw(width, height, rgba).ok_or_else(|| "Invalid captured image".into())
    }

    /// Copy a selection in overlay CSS pixels as tightly packed opaque RGBA.
    fn crop_rgba(&self, (x, y, width, height): (f64, f64, f64, f64)) -> (u32, u32, Vec<u8>) {
        let to_pixel =
            |value: f64, max: usize| ((value * self.scale).round().max(0.0) as usize).min(max);
        // keep at least one pixel, even for a selection past the edge
        let left = to_pixel(x, self.width).min(self.width.saturating_sub(1));
        let top = to_pixel(y, self.height).min(self.height.saturating_sub(1));
        let right = to_pixel(x + width, self.width).max(left + 1);
        let bottom = to_pixel(y + height, self.height).max(top + 1);
        let (crop_width, crop_height) = (right - left, bottom - top);

        let mut rgba = Vec::with_capacity(crop_width * crop_height * 4);
        let PixelLayout { r, g, b } = self.layout;
        let data = (*self.data).as_ref();
        for row in top..bottom {
            let start = row * self.stride + left * 4;
            for pixel in data[start..start + crop_width * 4].as_chunks::<4>().0 {
                rgba.extend_from_slice(&[pixel[r], pixel[g], pixel[b], u8::MAX]);
            }
        }
        (crop_width as u32, crop_height as u32, rgba)
    }
}

/// When the stages of a capture finished, logged in one line with its recognition.
#[derive(Debug, Clone, Copy)]
pub(crate) struct CaptureTimeline {
    /// Captured image size in pixels.
    pub size: (u32, u32),
    /// Time from the shortcut to the screen grab, and to the overlay being shown (on macOS,
    /// handed to the main thread to show).
    pub grabbed: Duration,
    pub overlay: Duration,
    /// When the selection was released, and how long after it the PNG was ready and the pin
    /// reported it had painted the image (`None` if it never did).
    pub released: Instant,
    pub encoded: Duration,
    pub painted: Option<Duration>,
}

/// A pinned capture: its pixels, which OCR reads, the PNG the pin shows, and how it was taken.
#[derive(Clone)]
pub(crate) struct CapturedImage {
    pub pixels: Arc<RgbaImage>,
    pub png: Arc<Vec<u8>>,
    pub timeline: CaptureTimeline,
}

/// The pinned capture, and the recognition started when its selection was released.
struct Pinned {
    id: u64,
    image: CapturedImage,
    // handed to the first request for the same engine and language; later ones run again
    recognition: Option<Recognition>,
}

/// An OCR shortcut waiting for the user to select a region.
struct CaptureSession {
    shortcut: String,
    app_id: String,
    // time from the shortcut to the screen grab and to the overlay being shown
    grabbed: Duration,
    overlay: Duration,
    // physical position and scale factor of the monitor covered by the overlay
    monitor_position: PhysicalPosition<i32>,
    scale_factor: f64,
    // application that had focus when the shortcut was pressed
    focus: Option<FocusTarget>,
    // what the screen showed before the overlay appeared
    screen: ScreenImage,
}

impl CaptureSession {
    /// Convert selections with the pixel ratio the overlay reported.
    ///
    /// WebView2 multiplies the monitor scale by the text size from the accessibility settings,
    /// and a page moved to another monitor may still be laid out at the scale of the last one,
    /// so on Windows only the page knows how many pixels its CSS pixels cover.
    fn set_pixel_ratio(&mut self, pixel_ratio: f64) {
        if !pixel_ratio.is_finite() || pixel_ratio <= 0.0 {
            return;
        }
        if (pixel_ratio - self.scale_factor).abs() > 0.01 {
            debug!(
                "Capture overlay has {pixel_ratio} pixels per CSS pixel on a monitor scaled {}",
                self.scale_factor
            );
        }
        self.screen.scale = pixel_ratio;
    }

    /// Keep a selection in overlay CSS pixels inside the overlay, which covers the whole screen.
    fn clamp(&self, (x, y, width, height): (f64, f64, f64, f64)) -> (f64, f64, f64, f64) {
        let max_width = self.screen.width as f64 / self.screen.scale;
        let max_height = self.screen.height as f64 / self.screen.scale;
        let left = x.clamp(0.0, max_width);
        let top = y.clamp(0.0, max_height);
        let right = (x + width).clamp(left, max_width);
        let bottom = (y + height).clamp(top, max_height);
        (left, top, right - left, bottom - top)
    }

    /// Convert a selection in overlay CSS pixels to the window placement region.
    fn region(&self, selection: (f64, f64, f64, f64)) -> CaptureRegion {
        let (x, y) = (
            self.monitor_position.x as f64,
            self.monitor_position.y as f64,
        );
        // macOS places windows in global logical points, which are CSS pixels, and Windows in
        // physical virtual-screen pixels, which the screen image is made of
        let (origin, scale) = if cfg!(target_os = "macos") {
            ((x / self.scale_factor, y / self.scale_factor), 1.0)
        } else {
            ((x, y), self.screen.scale)
        };
        to_capture_region(origin, scale, selection)
    }
}

// active selection session (at most one at a time)
static CAPTURE_SESSION: Mutex<Option<CaptureSession>> = Mutex::new(None);

// the pinned capture, read by the pin window and the OCR engines
static CAPTURED_IMAGE: Mutex<Option<Pinned>> = Mutex::new(None);

// identifies captures so late OCR results never land on a newer pin
static CAPTURE_ID: AtomicU64 = AtomicU64::new(0);

// notified by the pin window once it has painted a capture
type PinReady = (u64, tokio::sync::oneshot::Sender<()>);
static PIN_READY: Mutex<Option<PinReady>> = Mutex::new(None);

/// Convert overlay coordinates to the coordinate space used for window placement, given where
/// the monitor starts in that space and how many of its units one CSS pixel covers.
fn to_capture_region(
    (origin_x, origin_y): (f64, f64),
    scale: f64,
    (x, y, width, height): (f64, f64, f64, f64),
) -> CaptureRegion {
    // round within the monitor, as the crop does, so the pin has exactly the size of its image;
    // halves would round the other way on a monitor at negative coordinates
    let place = |origin: f64, value: f64| origin.round() + (value.max(0.0) * scale).round();
    let left = place(origin_x, x);
    let top = place(origin_y, y);
    let right = place(origin_x, x + width);
    let bottom = place(origin_y, y + height);
    CaptureRegion {
        x: left as i32,
        y: top as i32,
        width: (right - left).max(1.0) as u32,
        height: (bottom - top).max(1.0) as u32,
    }
}

/// Release the dialog slot even if the window event loop drops the callback.
fn reserve_ocr_dialog(on_close: impl FnOnce(bool)) -> Option<impl FnOnce(bool)> {
    let permit = OCR_DIALOG.try_acquire().ok()?;
    Some(move |confirmed| {
        on_close(confirmed);
        drop(permit);
    })
}

/// The main window is usually hidden, so the dialog must be visible without a parent.
fn show_ocr_dialog(
    app: &AppHandle,
    message: String,
    buttons: MessageDialogButtons,
    on_close: impl FnOnce(bool) + Send + 'static,
) {
    let Some(on_close) = reserve_ocr_dialog(on_close) else {
        return;
    };
    let title = localized_message(app, "screenshot_ocr").unwrap_or_else(|| "TextGO".into());
    app.dialog()
        .message(message)
        .title(title)
        .kind(MessageDialogKind::Warning)
        .buttons(buttons)
        .show(on_close);
}

/// Show a screenshot OCR failure in a native dialog.
pub fn report_ocr_error(app: &AppHandle, message: impl Into<String>) {
    let message = message.into();
    error!("Screenshot OCR failed: {}", message);
    show_ocr_dialog(app, message, MessageDialogButtons::Ok, |_| {});
}

/// Tell the user screenshot OCR needs screen recording, with a button to its settings page.
#[cfg(target_os = "macos")]
fn report_screen_recording_required(app: &AppHandle) {
    log::warn!("Screenshot OCR needs screen recording permission");
    let message = localized_message(app, "ocr_permission_required")
        .unwrap_or_else(|| "Screen recording permission is required for screenshot OCR.".into());
    let open = localized_message(app, "ocr_permission_open_settings")
        .unwrap_or_else(|| "Open System Settings".into());
    // the in-app buttons space out two Chinese characters ("取 消"); native alerts do not
    let cancel = localized_message(app, "cancel")
        .map(|label| label.replace(' ', ""))
        .unwrap_or_else(|| "Cancel".into());
    show_ocr_dialog(
        app,
        message,
        MessageDialogButtons::OkCancelCustom(open, cancel),
        |open| {
            // asking first puts TextGO on the Screen Recording list, so there is a switch to turn on
            if open {
                let _ = super::permission::open_screen_recording();
            }
        },
    );
}

/// Start a region selection for an OCR shortcut, or cancel the one in progress.
///
/// The monitor under the mouse is grabbed first, so releasing the selection only crops
/// an image that is already in memory.
pub fn start_capture(
    app: &AppHandle,
    shortcut: String,
    mut app_id: String,
) -> Result<(), AppError> {
    // a released selection is still being pinned; it finishes within half a second
    if CAPTURE_PINNING.load(Ordering::Relaxed) {
        debug!("OCR shortcut pressed while a selection is being pinned, ignoring it");
        return Ok(());
    }
    // pressing the shortcut again always gets the user out of a selection
    if CAPTURE_ACTIVE.load(Ordering::Relaxed) {
        debug!("OCR shortcut pressed during a selection, cancelling it");
        abort_capture(app);
        return Ok(());
    }

    if OCR_DIALOG.available_permits() == 0 {
        return Ok(());
    }
    #[cfg(target_os = "macos")]
    if !super::permission::has_screen_recording_access() {
        report_screen_recording_required(app);
        return Ok(());
    }

    let pressed = Instant::now();
    let window = app
        .get_webview_window(CAPTURE_WINDOW)
        .ok_or("Capture window not found")?;
    let (x, y) = lock_enigo()?.as_ref()?.location()?;
    let monitor = monitor_at(&window, x, y)?
        .or_else(|| window.primary_monitor().ok().flatten())
        .ok_or("No monitor found")?;
    let monitor_position = *monitor.position();
    let monitor_size = *monitor.size();
    let scale_factor = monitor.scale_factor();

    // a new capture replaces the pinned one; when TextGO itself has focus (the pin always
    // does on Windows), keep the application the pinned capture was taken from
    let mut hid_window = false;
    let current_focus = platform::get_focus_target();
    let focus = if is_pin_open() {
        hid_window = true;
        let pinned_app_id = pin_source_app_id();
        let pinned_focus = dismiss_pin(app);
        match current_focus {
            Some(target) if !platform::is_own_focus_target(target) => Some(target),
            _ => {
                // the shortcut was read with TextGO in front, so rules match the application
                // the pinned capture came from, which is also where its output goes
                if let Some(pinned_app_id) = pinned_app_id {
                    app_id = pinned_app_id;
                }
                pinned_focus
            }
        }
    } else {
        current_focus
    };
    if let Some(toolbar) = app.get_webview_window("toolbar") {
        if toolbar.is_visible().unwrap_or(false) {
            hid_window = true;
            // the close request is intercepted in lib.rs to hide the toolbar
            let _ = toolbar.close();
        }
    }

    CAPTURE_ACTIVE.store(true, Ordering::Relaxed);
    // earlier shortcuts still matching or running must not show a toolbar or send output now
    let _ = app.emit_to("main", "capture-started", ());
    let generation = {
        let _session = CAPTURE_SESSION.lock()?;
        CAPTURE_GENERATION.fetch_add(1, Ordering::Relaxed) + 1
    };
    warm_up_ocr_engine(app);

    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        if hid_window {
            // keep the closed pin and toolbar out of the screen grab
            tokio::time::sleep(Duration::from_millis(WINDOW_HIDE_DELAY_MS)).await;
        }
        let screen = tauri::async_runtime::spawn_blocking(move || {
            grab_monitor(monitor_position, monitor_size, scale_factor, (x, y))
        })
        .await
        .map_err(|e| AppError::from(e.to_string()))
        .and_then(|result| result);
        let grabbed = pressed.elapsed();

        let mut current = match CAPTURE_SESSION.lock() {
            Ok(current) => current,
            Err(error) => {
                CAPTURE_ACTIVE.store(false, Ordering::Relaxed);
                report_ocr_error(&app, error.to_string());
                return;
            }
        };
        // the selection was cancelled while the screen was being grabbed; checked under the
        // session lock so a cancel cannot slip in before the overlay is shown
        if CAPTURE_GENERATION.load(Ordering::Relaxed) != generation {
            return;
        }
        #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
        let mut screen = match screen {
            Ok(screen) => screen,
            Err(error) => {
                drop(current);
                CAPTURE_ACTIVE.store(false, Ordering::Relaxed);
                report_ocr_error(&app, capture_failed_message(&app, &error));
                return;
            }
        };

        #[cfg(target_os = "macos")]
        let display_image = screen.display_image.take();

        *current = Some(CaptureSession {
            shortcut,
            app_id,
            grabbed,
            overlay: Duration::ZERO,
            monitor_position,
            scale_factor,
            focus,
            screen,
        });
        // window calls only queue work for the main thread, so holding the lock is safe
        let shown = show_capture_window(
            &app,
            monitor_position,
            monitor_size,
            scale_factor,
            #[cfg(target_os = "macos")]
            display_image,
        );
        if let Some(session) = current.as_mut() {
            session.overlay = pressed.elapsed();
        }
        drop(current);
        if let Err(error) = shown {
            abort_capture(&app);
            report_ocr_error(&app, error.to_string());
            return;
        }
        let _ = app.emit_to(CAPTURE_WINDOW, "show-capture", ());
    });

    Ok(())
}

/// Whether the main window recognizes a capture as soon as it is pinned: always for a Quick
/// Mode shortcut, and with "Recognize on Capture" (on by default) for one in Pin Mode.
fn recognizes_on_release(app: &AppHandle, shortcut: &str) -> bool {
    let Ok(store) = app.store(SETTINGS_STORE) else {
        return false;
    };
    recognizes_immediately(
        store.get("shortcuts").as_ref(),
        store.get("ocrAutoRecognize").as_ref(),
        shortcut,
    )
}

fn recognizes_immediately(
    shortcuts: Option<&serde_json::Value>,
    auto_recognize: Option<&serde_json::Value>,
    shortcut: &str,
) -> bool {
    let quiet = shortcuts
        .and_then(|groups| groups.get(shortcut))
        .and_then(|group| group.get("mode"))
        .and_then(serde_json::Value::as_str)
        == Some("quiet");
    quiet || auto_recognize.and_then(serde_json::Value::as_bool) != Some(false)
}

/// Load the selected OCR engine's models in the background, e.g. while the user selects a region.
fn warm_up_ocr_engine(app: &AppHandle) {
    let options = saved_ocr_options(app);
    tauri::async_runtime::spawn_blocking(move || warm_up_ocr(&options));
}

/// Load the selected OCR engine's models once startup has settled, if a shortcut uses them.
pub fn warm_up_ocr_after_startup(app: &AppHandle) {
    STARTUP_WARM_UP_DONE.store(true, Ordering::Relaxed);
    if has_ocr_shortcut(app) {
        warm_up_ocr_engine(app);
    }
}

/// Load the models for changed OCR settings, so the next capture does not wait for them.
///
/// Called by the main window after the settings are saved, and also when it first reads them.
#[tauri::command]
pub async fn preload_ocr_engine(app: AppHandle) -> Result<(), AppError> {
    if !STARTUP_WARM_UP_DONE.load(Ordering::Relaxed) || !has_ocr_shortcut(&app) {
        return Ok(());
    }
    tauri::async_runtime::spawn_blocking(move || {
        let _preload = OCR_PRELOAD.lock().unwrap_or_else(PoisonError::into_inner);
        // read only now: settings changed again during an earlier load are skipped
        warm_up_ocr(&saved_ocr_options(&app));
    })
    .await
    .map_err(|e| AppError::from(e.to_string()))
}

/// Explain a failed screen grab in the interface language, followed by its cause.
fn capture_failed_message(app: &AppHandle, error: &AppError) -> String {
    match localized_message(app, "ocr_capture_failed") {
        Some(message) => format!("{message}\n\n{error}"),
        None => error.to_string(),
    }
}

/// Grab the monitor under the cursor before the overlay covers it.
fn grab_monitor(
    position: PhysicalPosition<i32>,
    size: PhysicalSize<u32>,
    scale_factor: f64,
    cursor: (i32, i32),
) -> Result<ScreenImage, AppError> {
    #[cfg(target_os = "macos")]
    {
        let _ = (position, size, scale_factor);
        // enigo reports the cursor in global points, which identify the display
        macos::grab_display_at(cursor.0 as f64, cursor.1 as f64)
    }
    #[cfg(target_os = "windows")]
    {
        let _ = cursor;
        windows::grab_monitor(position, size, scale_factor)
    }
}

/// Cover the given monitor with the capture overlay and give it keyboard focus.
///
/// On macOS the overlay shows the grabbed display behind its page, so what the user selects is
/// what was captured, even when a video goes on playing or a menu closes meanwhile.
fn show_capture_window(
    app: &AppHandle,
    position: PhysicalPosition<i32>,
    size: PhysicalSize<u32>,
    scale_factor: f64,
    #[cfg(target_os = "macos")] display_image: Option<macos::DisplayImage>,
) -> Result<(), AppError> {
    let window = app
        .get_webview_window(CAPTURE_WINDOW)
        .ok_or("Capture window not found")?;

    #[cfg(target_os = "macos")]
    {
        use tauri::{LogicalPosition, LogicalSize};
        use tauri_nspanel::ManagerExt;

        // resize before moving: AppKit keeps the bottom-left corner when resizing, so a resize
        // after the move would shift the overlay by the change in height (e.g. after a capture
        // on a taller monitor) and leave part of the screen uncovered and clickable
        window.set_size(LogicalSize::new(
            size.width as f64 / scale_factor,
            size.height as f64 / scale_factor,
        ))?;
        // macOS positions windows in points, so use the target monitor's own scale factor
        window.set_position(LogicalPosition::new(
            position.x as f64 / scale_factor,
            position.y as f64 / scale_factor,
        ))?;
        // AppKit panels must be shown from the main thread
        let app_handle = app.clone();
        app.run_on_main_thread(move || match app_handle.get_webview_panel(CAPTURE_WINDOW) {
            Ok(panel) => {
                if let Some(image) = &display_image {
                    macos::show_backdrop(&panel.content_view(), image);
                }
                // become key to receive Escape without activating TextGO
                panel.show_and_make_key();
            }
            Err(_) => error!("Capture panel not found"),
        })?;
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = scale_factor;
        window.set_position(position)?;
        window.set_size(size)?;
        window.show()?;
        // refresh z-order so the overlay also covers the taskbar
        window.set_always_on_top(false)?;
        window.set_always_on_top(true)?;
        window.set_focus()?;
    }

    Ok(())
}

/// Hide the capture overlay.
fn hide_capture_window(app: &AppHandle) {
    #[cfg(target_os = "macos")]
    {
        use tauri_nspanel::ManagerExt;
        // AppKit panels must be hidden from the main thread
        let app_handle = app.clone();
        let _ = app.run_on_main_thread(move || {
            if let Ok(panel) = app_handle.get_webview_panel(CAPTURE_WINDOW) {
                panel.hide();
            }
            // release the grabbed display
            macos::clear_backdrop();
        });
    }
    #[cfg(not(target_os = "macos"))]
    if let Some(window) = app.get_webview_window(CAPTURE_WINDOW) {
        let _ = window.hide();
    }
    let _ = app.emit_to(CAPTURE_WINDOW, "hide-capture", ());
}

/// Close the overlay without capturing anything.
pub fn abort_capture(app: &AppHandle) {
    if let Ok(mut session) = CAPTURE_SESSION.lock() {
        CAPTURE_GENERATION.fetch_add(1, Ordering::Relaxed);
        session.take();
    }
    CAPTURE_ACTIVE.store(false, Ordering::Relaxed);
    // hiding a hidden overlay is harmless, and never leaves one on screen without a session
    hide_capture_window(app);
}

/// Cancel the selection when the overlay loses focus or is closed while the user is selecting.
///
/// Focus also moves to the pin while a finished selection is being pinned, which must not
/// remove the overlay early.
pub fn abort_open_selection(app: &AppHandle) {
    let selecting = CAPTURE_SESSION
        .lock()
        .map(|session| session.is_some())
        .unwrap_or(false);
    if selecting {
        abort_capture(app);
    }
}

/// Cancel the current region selection.
#[tauri::command]
pub fn cancel_capture(app: AppHandle) {
    abort_capture(&app);
}

/// Pin the selected region (in overlay CSS pixels) and hand it to the main window for OCR.
///
/// `pixel_ratio` is the overlay's own `devicePixelRatio`.
#[tauri::command]
pub async fn finish_capture(
    app: AppHandle,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    pixel_ratio: f64,
) -> Result<(), AppError> {
    let session = CAPTURE_SESSION.lock()?.take();
    let Some(mut session) = session else {
        // the selection was already cancelled; make sure the overlay is gone too
        abort_capture(&app);
        return Err("No screen capture in progress".into());
    };
    // CSS pixels are always points on macOS, whose scale the grabbed display already gave
    if cfg!(target_os = "windows") {
        session.set_pixel_ratio(pixel_ratio);
    }
    let selection = session.clamp((x, y, width, height));
    if selection.2 < MIN_CAPTURE_SIZE || selection.3 < MIN_CAPTURE_SIZE {
        abort_capture(&app);
        return Ok(());
    }

    CAPTURE_PINNING.store(true, Ordering::Relaxed);
    let result = pin_selection(&app, session, selection).await;
    CAPTURE_PINNING.store(false, Ordering::Relaxed);
    // the overlay stays until the pin is on screen to avoid a flash of the live screen
    abort_capture(&app);
    if let Err(error) = &result {
        report_ocr_error(&app, error.to_string());
    }
    result
}

async fn pin_selection(
    app: &AppHandle,
    session: CaptureSession,
    selection: (f64, f64, f64, f64),
) -> Result<(), AppError> {
    let released = Instant::now();
    let region = session.region(selection);
    let CaptureSession {
        shortcut,
        app_id,
        grabbed,
        overlay,
        focus,
        screen,
        ..
    } = session;
    // the whole screen is released once the selection is copied out of it
    let (pixels, icc_profile) = tauri::async_runtime::spawn_blocking(move || {
        Ok::<_, AppError>((screen.crop(selection)?, screen.icc_profile))
    })
    .await
    .map_err(|e| e.to_string())??;
    let pixels = Arc::new(pixels);
    let capture_id = CAPTURE_ID.fetch_add(1, Ordering::Relaxed) + 1;

    // when the main window will recognize the capture right away, start now instead of after
    // the pin has painted and the main window has asked; engines that read pixels need not
    // wait for the PNG either
    let mut recognition = None;
    let options = recognizes_on_release(app, &shortcut).then(|| saved_ocr_options(app));
    if let Some(options) = &options {
        if !OcrInput::needs_png(&options.engine) {
            let input = OcrInput::Pixels(pixels.clone());
            recognition = Some(start_recognition(capture_id, options, input));
        }
    }
    let encoding = pixels.clone();
    let png = tauri::async_runtime::spawn_blocking(move || {
        let (width, height) = encoding.dimensions();
        encode_png(width, height, encoding.as_raw(), icc_profile.as_deref())
    })
    .await
    .map_err(|e| e.to_string())??;
    let png = Arc::new(png);
    if let Some(options) = &options {
        if recognition.is_none() {
            let input = OcrInput::Png(png.clone());
            recognition = Some(start_recognition(capture_id, options, input));
        }
    }

    let timeline = CaptureTimeline {
        size: pixels.dimensions(),
        grabbed,
        overlay,
        released,
        encoded: released.elapsed(),
        painted: None,
    };
    let image = CapturedImage {
        pixels,
        png,
        timeline,
    };
    *CAPTURED_IMAGE.lock()? = Some(Pinned {
        id: capture_id,
        image,
        recognition,
    });

    // show the pin below the overlay and wait until it has painted the image
    let (ready, painted) = tokio::sync::oneshot::channel();
    *PIN_READY.lock()? = Some((capture_id, ready));
    show_pin(app, capture_id, region, focus, app_id.clone())?;
    let painted = tokio::time::timeout(Duration::from_millis(PIN_READY_TIMEOUT_MS), painted).await;
    if painted.is_err() {
        debug!("Pin did not report its image within {PIN_READY_TIMEOUT_MS} ms");
    }
    if let Some(pinned) = CAPTURED_IMAGE.lock()?.as_mut() {
        if pinned.id == capture_id && matches!(painted, Ok(Ok(()))) {
            pinned.image.timeline.painted = Some(released.elapsed());
        }
    }

    // the user may already have closed the pin while waiting
    if !is_current_pin(capture_id) {
        return Ok(());
    }
    app.emit(
        "ocr",
        serde_json::json!({
            "shortcut": shortcut,
            "appId": app_id,
            "captureId": capture_id
        }),
    )?;
    Ok(())
}

/// Called by the pin window once it shows the capture image.
#[tauri::command]
pub fn pin_image_ready(capture_id: u64) -> Result<(), AppError> {
    let mut ready = PIN_READY.lock()?;
    if ready.as_ref().is_some_and(|(id, _)| *id == capture_id) {
        if let Some((_, sender)) = ready.take() {
            let _ = sender.send(());
        }
    }
    Ok(())
}

/// Get the image of a pinned capture, refusing one that has been closed or replaced.
pub(crate) fn captured_image(capture_id: u64) -> Result<CapturedImage, AppError> {
    match CAPTURED_IMAGE.lock()?.as_ref() {
        Some(pinned) if pinned.id == capture_id => Ok(pinned.image.clone()),
        _ => Err("This screenshot is no longer pinned".into()),
    }
}

/// Get the image of a pinned capture, and the recognition started when it was released if that
/// read it with the given options. The recognition is handed out once, so asking again, such
/// as to retry after a failure, recognizes the capture anew.
pub(crate) fn take_capture_recognition(
    capture_id: u64,
    options: &OcrOptions,
) -> Result<(CapturedImage, Option<Recognition>), AppError> {
    match CAPTURED_IMAGE.lock()?.as_mut() {
        Some(pinned) if pinned.id == capture_id => {
            let recognition = pinned
                .recognition
                .take_if(|recognition| recognition.reads_with(options));
            Ok((pinned.image.clone(), recognition))
        }
        _ => Err("This screenshot is no longer pinned".into()),
    }
}

/// Release the pinned capture image.
pub fn clear_captured_image() {
    if let Ok(mut image) = CAPTURED_IMAGE.lock() {
        *image = None;
    }
}

/// Get a pinned capture as PNG bytes for display.
#[tauri::command]
pub fn get_captured_image(capture_id: u64) -> Result<tauri::ipc::Response, AppError> {
    Ok(tauri::ipc::Response::new(
        captured_image(capture_id)?.png.to_vec(),
    ))
}

/// Encode RGBA pixels as PNG, tagged with the ICC profile of their color space if given.
pub(crate) fn encode_png(
    width: u32,
    height: u32,
    rgba: &[u8],
    icc_profile: Option<&[u8]>,
) -> Result<Vec<u8>, AppError> {
    let mut output = Vec::new();
    {
        let mut info = png::Info::with_size(width, height);
        // written as an iCCP chunk, which the webview uses to show the pixels in their true colors
        info.icc_profile = icc_profile.map(Into::into);
        let mut encoder = png::Encoder::with_info(&mut output, info).map_err(|e| e.to_string())?;
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
        writer.write_image_data(rgba).map_err(|e| e.to_string())?;
    }
    Ok(output)
}

#[cfg(target_os = "macos")]
mod macos {
    use super::{PixelData, PixelLayout, ScreenImage};
    use crate::error::AppError;
    use core_foundation::string::CFStringRef;
    use core_graphics::color_space::kCGColorSpaceSRGB;
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2::{msg_send, MainThreadMarker, MainThreadOnly};
    use objc2_app_kit::{
        NSAutoresizingMaskOptions, NSView, NSViewLayerContentsRedrawPolicy, NSWindowOrderingMode,
    };
    use std::cell::RefCell;
    use std::ffi::c_void;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGPoint {
        x: f64,
        y: f64,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGSize {
        width: f64,
        height: f64,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGRect {
        origin: CGPoint,
        size: CGSize,
    }

    type CGImageRef = *mut c_void;
    type CGColorSpaceRef = *mut c_void;
    type CFDataRef = *const c_void;

    // CGBitmapInfo masks and values
    const ALPHA_INFO_MASK: u32 = 0x1F;
    const BYTE_ORDER_MASK: u32 = 0x7000;
    const BYTE_ORDER_32_LITTLE: u32 = 2 << 12;
    const ALPHA_PREMULTIPLIED_FIRST: u32 = 2;
    const ALPHA_FIRST: u32 = 4;
    const ALPHA_NONE_SKIP_FIRST: u32 = 6;

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGGetDisplaysWithPoint(
            point: CGPoint,
            max_displays: u32,
            displays: *mut u32,
            display_count: *mut u32,
        ) -> i32;
        fn CGMainDisplayID() -> u32;
        fn CGDisplayBounds(display: u32) -> CGRect;
        // deprecated in favour of ScreenCaptureKit but still available, and fast enough
        // to grab a display before the overlay appears
        fn CGDisplayCreateImage(display: u32) -> CGImageRef;
        fn CGImageGetWidth(image: CGImageRef) -> usize;
        fn CGImageGetHeight(image: CGImageRef) -> usize;
        fn CGImageGetBytesPerRow(image: CGImageRef) -> usize;
        fn CGImageGetBitsPerPixel(image: CGImageRef) -> usize;
        fn CGImageGetBitsPerComponent(image: CGImageRef) -> usize;
        fn CGImageGetBitmapInfo(image: CGImageRef) -> u32;
        fn CGImageGetDataProvider(image: CGImageRef) -> *mut c_void;
        fn CGDataProviderCopyData(provider: *mut c_void) -> CFDataRef;
        fn CGImageRelease(image: CGImageRef);
        fn CGImageGetColorSpace(image: CGImageRef) -> CGColorSpaceRef;
        fn CGColorSpaceCreateWithName(name: CFStringRef) -> CGColorSpaceRef;
        fn CGColorSpaceCopyICCData(space: CGColorSpaceRef) -> CFDataRef;
        fn CGColorSpaceRelease(space: CGColorSpaceRef);
        fn CGBitmapContextCreate(
            data: *mut c_void,
            width: usize,
            height: usize,
            bits_per_component: usize,
            bytes_per_row: usize,
            space: CGColorSpaceRef,
            bitmap_info: u32,
        ) -> *mut c_void;
        fn CGContextDrawImage(context: *mut c_void, rect: CGRect, image: CGImageRef);
        fn CGContextRelease(context: *mut c_void);
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFDataGetBytePtr(data: CFDataRef) -> *const u8;
        fn CFDataGetLength(data: CFDataRef) -> isize;
        fn CFRelease(value: *const c_void);
    }

    /// Channel order of a 32-bit CoreGraphics pixel in memory.
    pub(super) fn pixel_layout(bitmap_info: u32) -> PixelLayout {
        let alpha_first = matches!(
            bitmap_info & ALPHA_INFO_MASK,
            ALPHA_PREMULTIPLIED_FIRST | ALPHA_FIRST | ALPHA_NONE_SKIP_FIRST
        );
        let little = bitmap_info & BYTE_ORDER_MASK == BYTE_ORDER_32_LITTLE;
        match (alpha_first, little) {
            // ARGB stored little-endian
            (true, true) => PixelLayout::BGRA,
            (true, false) => PixelLayout { r: 1, g: 2, b: 3 },
            // RGBA stored little-endian
            (false, true) => PixelLayout { r: 3, g: 2, b: 1 },
            (false, false) => PixelLayout { r: 0, g: 1, b: 2 },
        }
    }

    /// A grabbed display, kept as the image that CoreGraphics returned.
    pub struct DisplayImage(CGImageRef);

    // CGImage is immutable and may be used from any thread
    unsafe impl Send for DisplayImage {}

    impl Drop for DisplayImage {
        fn drop(&mut self) {
            unsafe { CGImageRelease(self.0) };
        }
    }

    thread_local! {
        // view behind the overlay's page that shows the grabbed display; views belong to the
        // main thread, so no other thread ever has one here
        static BACKDROP: RefCell<Option<Retained<NSView>>> = const { RefCell::new(None) };
    }

    /// Show a grabbed display behind the transparent page of the overlay, given the overlay's
    /// content view. Must be called on the main thread.
    ///
    /// The window server gets the image directly. Handing a 5K display to the page instead
    /// takes it a quarter of a second or more to paint.
    pub fn show_backdrop(content: &NSView, image: &DisplayImage) {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        BACKDROP.with_borrow_mut(|backdrop| {
            let view = backdrop.get_or_insert_with(|| {
                let view = NSView::initWithFrame(NSView::alloc(mtm), content.bounds());
                view.setAutoresizingMask(
                    NSAutoresizingMaskOptions::ViewWidthSizable
                        | NSAutoresizingMaskOptions::ViewHeightSizable,
                );
                view.setWantsLayer(true);
                // the layer only ever shows the image set below
                view.setLayerContentsRedrawPolicy(NSViewLayerContentsRedrawPolicy::Never);
                content.addSubview_positioned_relativeTo(&view, NSWindowOrderingMode::Below, None);
                view
            });
            set_layer_contents(view, image.0);
        });
    }

    /// Remove the grabbed display from the overlay. Must be called on the main thread.
    pub fn clear_backdrop() {
        BACKDROP.with_borrow(|backdrop| {
            if let Some(view) = backdrop {
                set_layer_contents(view, std::ptr::null_mut());
            }
        });
    }

    /// Set the image a layer-backed view shows, or none for a null image.
    fn set_layer_contents(view: &NSView, image: CGImageRef) {
        // SAFETY: `contents` takes a CGImage, which the layer retains, or nil
        unsafe {
            let layer: Option<Retained<AnyObject>> = msg_send![view, layer];
            if let Some(layer) = layer {
                let _: () = msg_send![&*layer, setContents: image.cast::<AnyObject>()];
            }
        }
    }

    /// Pixels of a display image, kept in the CFData that CoreGraphics returned.
    struct CfData {
        data: CFDataRef,
        length: usize,
    }

    // CFData is immutable and may be used from any thread
    unsafe impl Send for CfData {}

    impl AsRef<[u8]> for CfData {
        fn as_ref(&self) -> &[u8] {
            // SAFETY: the pointer is non-null and valid for `length` bytes while `data` lives
            unsafe { std::slice::from_raw_parts(CFDataGetBytePtr(self.data), self.length) }
        }
    }

    impl Drop for CfData {
        fn drop(&mut self) {
            unsafe { CFRelease(self.data) };
        }
    }

    /// Borrow the pixels of a 32-bit, 8-bit-per-channel image.
    unsafe fn copy_pixels(image: CGImageRef) -> Option<CfData> {
        if CGImageGetBitsPerPixel(image) != 32 || CGImageGetBitsPerComponent(image) != 8 {
            return None;
        }
        let data = CGDataProviderCopyData(CGImageGetDataProvider(image));
        if data.is_null() {
            return None;
        }
        let length = CFDataGetLength(data).max(0) as usize;
        let data = CfData { data, length };
        (length > 0 && !CFDataGetBytePtr(data.data).is_null()).then_some(data)
    }

    /// ICC profile of a color space, if it has one.
    unsafe fn icc_profile(space: CGColorSpaceRef) -> Option<Vec<u8>> {
        if space.is_null() {
            return None;
        }
        let data = CGColorSpaceCopyICCData(space);
        if data.is_null() {
            return None;
        }
        let length = CFDataGetLength(data).max(0) as usize;
        let data = CfData { data, length };
        (length > 0 && !CFDataGetBytePtr(data.data).is_null()).then(|| data.as_ref().to_vec())
    }

    /// Draw an image into 8-bit BGRA pixels in a color space, converting its colors if needed.
    unsafe fn draw_into(
        image: CGImageRef,
        space: CGColorSpaceRef,
        (width, height): (usize, usize),
        pixels: &mut [u8],
    ) -> bool {
        if space.is_null() {
            return false;
        }
        let context = CGBitmapContextCreate(
            pixels.as_mut_ptr().cast(),
            width,
            height,
            8,
            width * 4,
            space,
            ALPHA_NONE_SKIP_FIRST | BYTE_ORDER_32_LITTLE,
        );
        if context.is_null() {
            return false;
        }
        let bounds = CGRect {
            origin: CGPoint { x: 0.0, y: 0.0 },
            size: CGSize {
                width: width as f64,
                height: height as f64,
            },
        };
        CGContextDrawImage(context, bounds, image);
        CGContextRelease(context);
        true
    }

    /// Redraw an image of any pixel format (e.g. 10-bit or HDR displays) as 8-bit BGRA, with
    /// the ICC profile of the color space it was drawn in.
    ///
    /// Colors stay in the image's own color space when it has a profile and fits 8 bits, and
    /// are converted to sRGB otherwise (e.g. from an extended-range HDR color space).
    unsafe fn draw_bgra(
        image: CGImageRef,
        width: usize,
        height: usize,
    ) -> Option<(Vec<u8>, Option<Vec<u8>>)> {
        let mut pixels = vec![0u8; width * 4 * height];
        let own = CGImageGetColorSpace(image);
        if let Some(profile) = icc_profile(own) {
            if draw_into(image, own, (width, height), &mut pixels) {
                return Some((pixels, Some(profile)));
            }
        }
        let srgb = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
        let drawn = draw_into(image, srgb, (width, height), &mut pixels);
        let profile = icc_profile(srgb);
        if !srgb.is_null() {
            CGColorSpaceRelease(srgb);
        }
        drawn.then_some((pixels, profile))
    }

    /// Grab the whole display containing a point in global coordinates.
    pub fn grab_display_at(x: f64, y: f64) -> Result<ScreenImage, AppError> {
        unsafe {
            let mut display = 0u32;
            let mut count = 0u32;
            let found = CGGetDisplaysWithPoint(CGPoint { x, y }, 1, &mut display, &mut count);
            if found != 0 || count == 0 {
                display = CGMainDisplayID();
            }
            let bounds = CGDisplayBounds(display);

            let image = CGDisplayCreateImage(display);
            if image.is_null() {
                return Err("Failed to capture the screen".into());
            }
            let display_image = DisplayImage(image);
            let width = CGImageGetWidth(image);
            let height = CGImageGetHeight(image);
            let stride = CGImageGetBytesPerRow(image);
            let layout = pixel_layout(CGImageGetBitmapInfo(image));
            let usable =
                |data: &CfData| width > 0 && stride >= width * 4 && data.length >= stride * height;
            // the pixels are in the display's own color space, a wide gamut like Display P3 on
            // most recent Macs; its profile travels with them so the pin shows the same colors
            let profile = icc_profile(CGImageGetColorSpace(image));
            type Grabbed = (PixelData, usize, PixelLayout, Option<Vec<u8>>);
            let grabbed: Option<Grabbed> = match copy_pixels(image) {
                // pixels without a profile are redrawn in sRGB, as untagged images are read
                Some(data) if usable(&data) && profile.is_some() => {
                    Some((Box::new(data), stride, layout, profile))
                }
                _ => draw_bgra(image, width, height).map(|(pixels, profile)| -> Grabbed {
                    (Box::new(pixels), width * 4, PixelLayout::BGRA, profile)
                }),
            };
            let (data, stride, layout, icc_profile) =
                grabbed.ok_or("Unsupported screen pixel format")?;
            if width == 0 || height == 0 {
                return Err("Captured screen is empty".into());
            }

            Ok(ScreenImage {
                width,
                height,
                stride,
                layout,
                data,
                // overlay CSS pixels are points on macOS
                scale: if bounds.size.width > 0.0 {
                    width as f64 / bounds.size.width
                } else {
                    1.0
                },
                icc_profile,
                display_image: Some(display_image),
            })
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use core_graphics::color_space::{kCGColorSpaceDisplayP3, kCGColorSpaceExtendedLinearSRGB};

        const ALPHA_PREMULTIPLIED_LAST: u32 = 1;
        const FLOAT_COMPONENTS: u32 = 1 << 8;
        const BYTE_ORDER_16_LITTLE: u32 = 1 << 12;

        #[link(name = "CoreGraphics", kind = "framework")]
        extern "C" {
            fn CGBitmapContextCreateImage(context: *mut c_void) -> CGImageRef;
        }

        // BGRA pixels and profile from `draw_bgra`, and the profile of the pixel's own color space
        type Redrawn = ((Vec<u8>, Option<Vec<u8>>), Option<Vec<u8>>);

        /// Redraw a single 16-bit-per-channel pixel (integer or half float) in a named color space.
        unsafe fn redraw_deep_pixel(name: CFStringRef, float: bool, mut rgba: [u16; 4]) -> Redrawn {
            let space = CGColorSpaceCreateWithName(name);
            let format = ALPHA_PREMULTIPLIED_LAST
                | BYTE_ORDER_16_LITTLE
                | if float { FLOAT_COMPONENTS } else { 0 };
            let context =
                CGBitmapContextCreate(rgba.as_mut_ptr().cast(), 1, 1, 16, 8, space, format);
            assert!(!context.is_null(), "unsupported test pixel format");
            let image = CGBitmapContextCreateImage(context);
            CGContextRelease(context);
            let redrawn = draw_bgra(image, 1, 1).expect("image was not redrawn");
            CGImageRelease(image);
            let profile = icc_profile(space);
            CGColorSpaceRelease(space);
            (redrawn, profile)
        }

        fn assert_close(actual: &[u8], expected: &[u8]) {
            let close = actual
                .iter()
                .zip(expected)
                .all(|(a, e)| a.abs_diff(*e) <= 2);
            assert!(close, "{actual:?} is not close to {expected:?}");
        }

        #[test]
        fn deep_display_p3_pixels_keep_their_colors_and_profile() {
            // 16-bit Display P3 (192, 64, 128), as 10-bit and deeper displays may be captured
            let ((pixels, profile), p3) = unsafe {
                redraw_deep_pixel(
                    kCGColorSpaceDisplayP3,
                    false,
                    [192 * 257, 64 * 257, 128 * 257, u16::MAX],
                )
            };
            assert!(p3.is_some());
            assert_eq!(profile, p3);
            // BGRA, not converted to another color space
            assert_close(&pixels[..3], &[128, 64, 192]);
        }

        #[test]
        fn extended_range_pixels_are_converted_to_srgb() {
            // half-float linear gray 0.5 in an HDR color space that 8 bits cannot hold
            let ((pixels, profile), _) = unsafe {
                redraw_deep_pixel(
                    kCGColorSpaceExtendedLinearSRGB,
                    true,
                    [0x3800, 0x3800, 0x3800, 0x3C00],
                )
            };
            let srgb = unsafe {
                let space = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
                let profile = icc_profile(space);
                CGColorSpaceRelease(space);
                profile
            };
            assert!(srgb.is_some());
            assert_eq!(profile, srgb);
            // linear 0.5 is 188 in the sRGB transfer curve
            assert_close(&pixels[..3], &[188, 188, 188]);
        }
    }
}

#[cfg(target_os = "windows")]
mod windows {
    use super::{PixelLayout, ScreenImage};
    use crate::error::AppError;
    use tauri::{PhysicalPosition, PhysicalSize};
    use windows::Win32::Graphics::Gdi::{
        BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC,
        GetDIBits, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CAPTUREBLT,
        DIB_RGB_COLORS, ROP_CODE, SRCCOPY,
    };

    /// Grab a monitor in physical virtual-screen pixels with GDI.
    pub fn grab_monitor(
        position: PhysicalPosition<i32>,
        size: PhysicalSize<u32>,
        scale_factor: f64,
    ) -> Result<ScreenImage, AppError> {
        let width = size.width as i32;
        let height = size.height as i32;
        if width <= 0 || height <= 0 {
            return Err("Invalid monitor size".into());
        }
        let mut pixels = vec![0u8; size.width as usize * size.height as usize * 4];

        unsafe {
            let screen = GetDC(None);
            if screen.is_invalid() {
                return Err("Failed to access the screen".into());
            }
            let memory = CreateCompatibleDC(Some(screen));
            let bitmap = CreateCompatibleBitmap(screen, width, height);
            let previous = SelectObject(memory, bitmap.into());

            let copied = BitBlt(
                memory,
                0,
                0,
                width,
                height,
                Some(screen),
                position.x,
                position.y,
                ROP_CODE(SRCCOPY.0 | CAPTUREBLT.0),
            );
            let mut info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width,
                    // negative height requests a top-down bitmap
                    biHeight: -height,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            // GetDIBits requires the bitmap not to be selected into a device context
            SelectObject(memory, previous);
            let lines = if copied.is_ok() {
                GetDIBits(
                    memory,
                    bitmap,
                    0,
                    size.height,
                    Some(pixels.as_mut_ptr().cast()),
                    &mut info,
                    DIB_RGB_COLORS,
                )
            } else {
                0
            };

            let _ = DeleteObject(bitmap.into());
            let _ = DeleteDC(memory);
            ReleaseDC(None, screen);

            copied.map_err(|e| e.to_string())?;
            if lines != height {
                return Err("Failed to read captured pixels".into());
            }
        }

        Ok(ScreenImage {
            width: size.width as usize,
            height: size.height as usize,
            stride: size.width as usize * 4,
            layout: PixelLayout::BGRA,
            data: Box::new(pixels),
            scale: scale_factor,
            // GDI returns the desktop as sRGB, which is how untagged images are shown
            icc_profile: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognition_starts_on_release_when_the_main_window_would_start_it_at_once() {
        let shortcuts = serde_json::json!({
            "Alt+A": { "mode": "quiet", "ocr": true },
            "Alt+S": { "mode": "toolbar", "ocr": true }
        });
        let (on, off) = (serde_json::json!(true), serde_json::json!(false));
        // Quick Mode always recognizes right away
        assert!(recognizes_immediately(
            Some(&shortcuts),
            Some(&off),
            "Alt+A"
        ));
        // Pin Mode does with "Recognize on Capture", which is on until it is turned off
        assert!(recognizes_immediately(Some(&shortcuts), Some(&on), "Alt+S"));
        assert!(recognizes_immediately(Some(&shortcuts), None, "Alt+S"));
        assert!(!recognizes_immediately(
            Some(&shortcuts),
            Some(&off),
            "Alt+S"
        ));
        // a shortcut missing from the settings is handled like one in Pin Mode
        assert!(!recognizes_immediately(None, Some(&off), "Alt+D"));
        assert!(recognizes_immediately(None, None, "Alt+D"));
    }

    #[test]
    fn ocr_dialogs_are_exclusive_until_the_response_runs_or_is_dropped() {
        let error = reserve_ocr_dialog(|_| {}).unwrap();
        assert!(reserve_ocr_dialog(|_| {}).is_none());
        error(true);

        for response in [false, true] {
            let mut received = None;
            let permission_alert = reserve_ocr_dialog(|answer| received = Some(answer)).unwrap();
            assert!(reserve_ocr_dialog(|_| {}).is_none());
            permission_alert(response);
            assert_eq!(received, Some(response));
        }

        let undispatched = reserve_ocr_dialog(|_| panic!("dialog was never shown")).unwrap();
        drop(undispatched);
        assert!(reserve_ocr_dialog(|_| {}).is_some());
    }

    #[test]
    fn capture_region_maps_overlay_pixels_to_placement_coordinates() {
        let selection = (10.4, 20.0, 100.0, 50.6);
        // logical points relative to the global display origin, as on macOS
        assert_eq!(
            to_capture_region((-1440.0, 200.0), 1.0, selection),
            CaptureRegion {
                x: -1430,
                y: 220,
                width: 100,
                height: 51,
            }
        );
        // physical pixels relative to the virtual screen origin, as on Windows
        assert_eq!(
            to_capture_region((-2880.0, 400.0), 2.0, selection),
            CaptureRegion {
                x: -2859,
                y: 440,
                width: 200,
                height: 101,
            }
        );
    }

    #[test]
    fn capture_region_clamps_to_the_overlay_and_keeps_a_minimum_size() {
        let region = to_capture_region((0.0, 0.0), 1.0, (-5.0, -5.0, 5.0, 5.0));
        assert_eq!(region.x, 0);
        assert_eq!(region.y, 0);
        assert_eq!(region.width, 1);
        assert_eq!(region.height, 1);
    }

    /// A 4x2 BGRA screen with padded rows whose pixels encode their own coordinates.
    fn test_screen(scale: f64) -> ScreenImage {
        let (width, height, stride) = (4, 2, 20);
        let mut data = vec![0xEE; stride * height];
        for y in 0..height {
            for x in 0..width {
                let offset = y * stride + x * 4;
                // blue = x, green = y, red = 100 + x, unused alpha
                data[offset..offset + 4].copy_from_slice(&[x as u8, y as u8, 100 + x as u8, 0]);
            }
        }
        ScreenImage {
            width,
            height,
            stride,
            layout: PixelLayout::BGRA,
            data: Box::new(data),
            scale,
            icc_profile: None,
            #[cfg(target_os = "macos")]
            display_image: None,
        }
    }

    #[test]
    fn crops_scale_css_pixels_and_convert_to_opaque_rgba() {
        // at 2x, CSS (0.5, 0.5, 1, 0.5) is pixels x 1..3, y 1..2
        let (width, height, rgba) = test_screen(2.0).crop_rgba((0.5, 0.5, 1.0, 0.5));
        assert_eq!((width, height), (2, 1));
        assert_eq!(rgba, [101, 1, 1, 255, 102, 1, 2, 255]);
    }

    #[test]
    fn crops_stay_inside_the_screen() {
        let (width, height, rgba) = test_screen(1.0).crop_rgba((3.0, 1.0, 50.0, 50.0));
        assert_eq!((width, height), (1, 1));
        assert_eq!(rgba, [103, 1, 3, 255]);

        // a selection entirely past the edge still yields one valid pixel
        let (width, height, rgba) = test_screen(1.0).crop_rgba((10.0, 10.0, 5.0, 5.0));
        assert_eq!((width, height), (1, 1));
        assert_eq!(rgba, [103, 1, 3, 255]);
    }

    fn test_session(scale_factor: f64) -> CaptureSession {
        CaptureSession {
            shortcut: String::new(),
            app_id: String::new(),
            grabbed: Duration::ZERO,
            overlay: Duration::ZERO,
            monitor_position: PhysicalPosition::new(0, 0),
            scale_factor,
            focus: None,
            screen: test_screen(scale_factor),
        }
    }

    #[test]
    fn selections_follow_the_pixel_ratio_of_the_overlay_page() {
        // a monitor scaled 125% with the text size at 160% shows two pixels per CSS pixel,
        // so the 4x2 screen is an overlay of 2x1 CSS pixels
        let mut session = test_session(1.25);
        session.set_pixel_ratio(2.0);
        let selection = session.clamp((1.0, 0.5, 50.0, 50.0));
        assert_eq!(selection, (1.0, 0.5, 1.0, 0.5));
        let (width, height, rgba) = session.screen.crop_rgba(selection);
        assert_eq!((width, height), (2, 1));
        assert_eq!(rgba, [102, 1, 2, 255, 103, 1, 3, 255]);

        // the monitor scale stands when the page reports nothing usable
        for ratio in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            let mut session = test_session(1.25);
            session.set_pixel_ratio(ratio);
            assert_eq!(session.screen.scale, 1.25);
        }
    }

    #[test]
    fn the_pin_has_exactly_the_size_of_its_image() {
        // at 150%, halves are common, also on a monitor left of and above the primary one
        let screen = test_screen(1.5);
        for x in [0.0, 1.0] {
            for width in [1.0, 5.0 / 3.0] {
                let selection = (x, 0.0, width, 1.0);
                let (crop_width, crop_height, _) = screen.crop_rgba(selection);
                let region = to_capture_region((-1920.0, -1080.0), 1.5, selection);
                assert_eq!((region.width, region.height), (crop_width, crop_height));
                assert_eq!(region.x, -1920 + (x * 1.5_f64).round() as i32);
                assert_eq!(region.y, -1080);
            }
        }
    }

    #[test]
    fn png_carries_the_color_profile_and_still_decodes_for_ocr() {
        let rgba = [255, 0, 0, 255, 0, 128, 255, 255];
        let profile = b"display color profile".repeat(40);
        let icc_profile = |png: &[u8]| {
            let reader = png::Decoder::new(std::io::Cursor::new(png))
                .read_info()
                .unwrap();
            reader.info().icc_profile.as_deref().map(<[u8]>::to_vec)
        };

        let tagged = encode_png(2, 1, &rgba, Some(&profile)).unwrap();
        assert_eq!(icc_profile(&tagged), Some(profile));
        // the built-in OCR engine decodes the capture with the image crate
        let decoded = image::load_from_memory(&tagged).unwrap().into_rgba8();
        assert_eq!(decoded.dimensions(), (2, 1));
        assert_eq!(decoded.into_raw(), rgba);

        let untagged = encode_png(2, 1, &rgba, None).unwrap();
        assert_eq!(icc_profile(&untagged), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn core_graphics_pixel_layouts_follow_alpha_position_and_byte_order() {
        // kCGImageAlphaNoneSkipFirst | kCGBitmapByteOrder32Little, the usual display format
        assert_eq!(macos::pixel_layout(6 | (2 << 12)), PixelLayout::BGRA);
        assert_eq!(macos::pixel_layout(2), PixelLayout { r: 1, g: 2, b: 3 });
        assert_eq!(
            macos::pixel_layout(1 | (2 << 12)),
            PixelLayout { r: 3, g: 2, b: 1 }
        );
        assert_eq!(macos::pixel_layout(5), PixelLayout { r: 0, g: 1, b: 2 });
    }
}
