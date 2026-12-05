use crate::commands::{
    get_shortcut_context, handle_manual_copy, is_pin_open, is_point_in_pin, read_selection,
    send_copy_keys, CopyEpoch, CopyGuard, ShortcutHandlerGuard, AUTOMATIC_COPY_KEYS,
    CAPTURE_ACTIVE, TOOLBAR_DOCKED,
};
use crate::error::AppError;
use crate::input::lock_enigo;
use crate::platform;
use crate::{
    is_triple_click_tracked, APP_HANDLE, COPY_ON_SELECT, IBEAM_CURSOR, LONG_PRESS,
    LONG_PRESS_DURATION, MOUSE_CLICK_EPOCH, SHORTCUT_PAUSED, SHORTCUT_SUSPEND,
    SIMULATED_INPUT_MARKER, TOOLBAR_HIDE_ON_SCROLL, TOOLBAR_MENU_OPEN,
};
use enigo::{Direction, Key as EnigoKey, Keyboard, Mouse};
use log::{debug, warn};
use rdev::{Button, Event, EventType, Key};
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tauri::{Emitter, Manager};

#[cfg(target_os = "windows")]
const WINDOWS_KEY_C: u32 = 0x43;
#[cfg(target_os = "windows")]
const WINDOWS_LEFT_CONTROL: i32 = 0xA2;
#[cfg(target_os = "windows")]
const WINDOWS_RIGHT_CONTROL: i32 = 0xA3;

#[cfg(target_os = "windows")]
#[link(name = "user32")]
unsafe extern "system" {
    unsafe fn GetAsyncKeyState(vkey: i32) -> i16;
}

#[cfg(target_os = "windows")]
fn windows_control_key_pressed() -> bool {
    let left_control_state = unsafe { GetAsyncKeyState(WINDOWS_LEFT_CONTROL) } as u16;
    let right_control_state = unsafe { GetAsyncKeyState(WINDOWS_RIGHT_CONTROL) } as u16;

    left_control_state & 0x8000 != 0 || right_control_state & 0x8000 != 0
}

#[cfg(target_os = "macos")]
const MACOS_KEY_C: u32 = 8;
#[cfg(target_os = "macos")]
const MACOS_LEFT_COMMAND: u32 = 55;
#[cfg(target_os = "macos")]
const MACOS_RIGHT_COMMAND: u32 = 54;
#[cfg(target_os = "macos")]
const CG_EVENT_SOURCE_STATE_HID_SYSTEM_STATE: i32 = 1;

#[cfg(target_os = "macos")]
#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    unsafe fn CGEventSourceKeyState(state_id: i32, key: u16) -> bool;
}

#[cfg(target_os = "macos")]
fn macos_command_key_pressed() -> bool {
    let left_command_pressed = unsafe {
        CGEventSourceKeyState(
            CG_EVENT_SOURCE_STATE_HID_SYSTEM_STATE,
            MACOS_LEFT_COMMAND as u16,
        )
    };
    let right_command_pressed = unsafe {
        CGEventSourceKeyState(
            CG_EVENT_SOURCE_STATE_HID_SYSTEM_STATE,
            MACOS_RIGHT_COMMAND as u16,
        )
    };

    left_command_pressed || right_command_pressed
}

/// Mouse click data.
#[derive(Clone, Copy)]
struct Click {
    time: Instant,
    pos: (f64, f64),
    valid_cursor: bool,
    count: u8,
    third_pressed: bool,
    epoch: u64,
}

// long press tracking states
static LONG_PRESS_EPOCH: AtomicU64 = AtomicU64::new(0);
static LONG_PRESS_TRIGGERED: AtomicBool = AtomicBool::new(false);

// mouse event tracking states
thread_local! {
    static DRAG_START_POS: Cell<Option<(f64, f64)>> = const { Cell::new(None) };
    static DRAG_PRESS_WINDOW: Cell<Option<platform::PressedWindow>> = const { Cell::new(None) };
    static LAST_CLICK: Cell<Option<Click>> = const { Cell::new(None) };
    static IS_DRAGGING: Cell<bool> = const { Cell::new(false) };
    static IS_VALID_CURSOR: Cell<bool> = const { Cell::new(false) };
    static SHIFT_PRESSED: Cell<bool> = const { Cell::new(false) };
    static COPY_MODIFIERS: RefCell<HashSet<Key>> = RefCell::default();
    // a press inside the pinned capture moves it or selects its recognized text
    static PRESS_IN_PIN: Cell<bool> = const { Cell::new(false) };
}

// thresholds for drag and consecutive click detection
const MIN_DRAG_DISTANCE: f64 = 8.0;
const DRAG_SHORTCUT: &str = "MouseClick+MouseMove";
const MAX_DBCLICK_DISTANCE: f64 = 3.0;
const MAX_DBCLICK_INTERVAL: Duration = Duration::from_millis(500);
const DBCLICK_SHORTCUT: &str = "MouseClick+MouseClick";
const TRIPLE_CLICK_SHORTCUT: &str = "MouseClick+MouseClick+MouseClick";

/// Handle mouse event.
pub fn handle_mouse_event(event: Event) {
    // An automatic copy must not look like physical input cancelling a pending double click.
    if event.extra_data as u64 == u64::from(SIMULATED_INPUT_MARKER)
        && (COPY_ON_SELECT.load(Ordering::Relaxed) || AUTOMATIC_COPY_KEYS.load(Ordering::Relaxed))
        && matches!(
            event.event_type,
            EventType::KeyPress(_) | EventType::KeyRelease(_)
        )
    {
        return;
    }
    // A selection read or a paste suspends shortcut handling while it holds the clipboard.
    // A copy the user makes meanwhile must still be seen, or its restore would undo it.
    detect_user_copy_operation(&event);
    // check if shortcut handling is suspended or paused, or a screen region is being selected
    if SHORTCUT_SUSPEND.load(Ordering::Relaxed) > 0
        || SHORTCUT_PAUSED.load(Ordering::Relaxed)
        || CAPTURE_ACTIVE.load(Ordering::Relaxed)
    {
        if matches!(
            event.event_type,
            EventType::ButtonPress(Button::Left) | EventType::ButtonRelease(Button::Left)
        ) {
            DRAG_PRESS_WINDOW.set(None);
        }
        if is_triple_click_tracked() {
            cancel_pending_click(true);
        }
        // keep the physical Shift state, e.g. when an OCR shortcut's letter key is released
        // first and Shift only over the selector; a stale Shift turns later clicks into Shift+Click
        match event.event_type {
            EventType::KeyPress(Key::ShiftLeft | Key::ShiftRight) => SHIFT_PRESSED.set(true),
            EventType::KeyRelease(Key::ShiftLeft | Key::ShiftRight) => SHIFT_PRESSED.set(false),
            _ => (),
        }
        return;
    }

    if is_triple_click_tracked() {
        match event.event_type {
            EventType::KeyPress(_) | EventType::Wheel { .. } => cancel_pending_click(true),
            EventType::ButtonPress(button) if button != Button::Left => {
                cancel_pending_click(true);
            }
            _ => (),
        }
    }

    match event.event_type {
        EventType::ButtonPress(Button::Left) => {
            // TextGO's own pin window must not trigger selection shortcuts
            let in_pin = is_pin_open() && mouse_pos().is_ok_and(|(x, y)| is_point_in_pin(x, y));
            PRESS_IN_PIN.set(in_pin);
            if in_pin {
                DRAG_PRESS_WINDOW.set(None);
                cancel_pending_click(true);
                return;
            }
            let _ = handle_mouse_press();
        }
        EventType::MouseMove { .. } if PRESS_IN_PIN.get() => (),
        EventType::MouseMove { x, y } => {
            let _ = handle_mouse_move(x, y);
        }
        EventType::ButtonRelease(Button::Left) if PRESS_IN_PIN.replace(false) => (),
        EventType::ButtonRelease(Button::Left) => {
            if let Err(error) = handle_mouse_release() {
                warn!("Could not process mouse release: {error}");
            }
        }
        EventType::KeyPress(key) => {
            // track shift key state
            if matches!(key, Key::ShiftLeft | Key::ShiftRight) {
                #[cfg(target_os = "windows")]
                if SHIFT_PRESSED.get() {
                    // ignore repeated key press on Windows
                    return;
                }

                SHIFT_PRESSED.set(true);
            }

            // close native action menu on key press
            if matches!(close_native_menu(key, event.platform_code), Ok(true)) {
                return;
            }

            // hide toolbar on key press
            let _ = hide_toolbar(false);
        }
        EventType::KeyRelease(Key::ShiftLeft) | EventType::KeyRelease(Key::ShiftRight) => {
            SHIFT_PRESSED.set(false);
        }
        EventType::Wheel { .. } if TOOLBAR_HIDE_ON_SCROLL.load(Ordering::Relaxed) => {
            // hide toolbar on wheel scroll
            let _ = hide_toolbar(false);
        }
        _ => (),
    }
}

/// Observe manual copies, ignoring all input injected by TextGO.
fn detect_user_copy_operation(event: &Event) {
    // Our copy events can arrive after the selection's suspension guard has been dropped.
    if event.extra_data as u64 == u64::from(SIMULATED_INPUT_MARKER) {
        return;
    }

    let (key, pressed) = match event.event_type {
        EventType::KeyPress(key) => (key, true),
        EventType::KeyRelease(key) => (key, false),
        _ => return,
    };
    if matches!(
        key,
        Key::ShiftLeft
            | Key::ShiftRight
            | Key::ControlLeft
            | Key::ControlRight
            | Key::Alt
            | Key::AltGr
            | Key::MetaLeft
            | Key::MetaRight
            | Key::Function
    ) {
        COPY_MODIFIERS.with_borrow_mut(|held| {
            if pressed {
                held.insert(key);
            } else {
                held.remove(&key);
            }
        });
    } else if pressed && is_manual_copy_key(key, cfg!(target_os = "windows")) {
        let copy = copy_modifiers_match(|| false);
        #[cfg(target_os = "windows")]
        let copy = copy
            || COPY_MODIFIERS.with_borrow(|held| {
                terminal_copy_chord(key, held, platform::windows_terminal_focused)
            });
        if copy {
            handle_manual_copy();
        }
    }
}

// Ctrl+Insert is the other standard copy chord on Windows.
fn is_manual_copy_key(key: Key, windows: bool) -> bool {
    key == Key::KeyC || (windows && key == Key::Insert)
}

// Windows Terminal also binds Ctrl+Shift+C to Copy. In a browser the same
// chord can open the element inspector without writing to the clipboard.
#[cfg(any(target_os = "windows", test))]
fn terminal_copy_chord(
    key: Key,
    held: &HashSet<Key>,
    terminal_focused: impl FnOnce() -> bool,
) -> bool {
    if key != Key::KeyC {
        return false;
    }
    let mut control = false;
    let mut shift = false;
    for modifier in held {
        match modifier {
            Key::ControlLeft | Key::ControlRight => control = true,
            Key::ShiftLeft | Key::ShiftRight => shift = true,
            _ => return false,
        }
    }
    control && shift && terminal_focused()
}

fn copy_modifiers_match(system_copy_modifier: impl FnOnce() -> bool) -> bool {
    COPY_MODIFIERS.with_borrow(|held| {
        if held.is_empty() {
            return system_copy_modifier();
        }
        held.iter().all(|key| {
            #[cfg(target_os = "windows")]
            {
                matches!(key, Key::ControlLeft | Key::ControlRight)
            }
            #[cfg(target_os = "macos")]
            {
                matches!(key, Key::MetaLeft | Key::MetaRight)
            }
        })
    })
}

/// Handle mouse press event (detect drag start).
fn handle_mouse_press() -> Result<(), AppError> {
    // cancel pending double click before fetching selection
    // preserve the click sequence for triple click detection
    cancel_pending_click(false);
    let pressed_at = Instant::now();
    let origin = COPY_ON_SELECT
        .load(Ordering::Relaxed)
        .then(platform::mouse_press_window)
        .flatten();
    // A plain destination click can move focus within the same window.
    CopyEpoch::begin_mouse_press();
    DRAG_PRESS_WINDOW.set(origin);

    // start tracking potential drag
    let pos = mouse_pos()?;
    record_third_press(pressed_at, pos);
    DRAG_START_POS.set(Some(pos));
    IS_DRAGGING.set(false);

    // record if cursor is I-Beam
    let is_valid_cursor = is_ibeam_cursor();
    IS_VALID_CURSOR.set(is_valid_cursor);

    // reset long press trigger state
    LONG_PRESS_TRIGGERED.store(false, Ordering::Relaxed);

    // start long press detection if enabled
    if is_valid_cursor && LONG_PRESS.load(Ordering::Relaxed) {
        let duration = LONG_PRESS_DURATION.load(Ordering::Relaxed);
        let epoch = LONG_PRESS_EPOCH
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);

        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_millis(duration)).await;

            // check if long press is still valid
            if LONG_PRESS_EPOCH.load(Ordering::Relaxed) == epoch {
                debug!("Long press triggered after {}ms", duration);
                LONG_PRESS_TRIGGERED.store(true, Ordering::Relaxed);
                let _ = emit_event("LongPress", None);
            }
        });
    }

    // hide toolbar on mouse press
    hide_toolbar(true)?;

    Ok(())
}

/// Handle mouse move event (detect dragging).
fn handle_mouse_move(x: f64, y: f64) -> Result<(), AppError> {
    if let Some((start_x, start_y)) = DRAG_START_POS.get() {
        // check if moved enough to be considered a drag
        if distance((x, y), (start_x, start_y)) >= MIN_DRAG_DISTANCE {
            IS_DRAGGING.set(true);
            // invalidate long press if dragging starts
            LONG_PRESS_EPOCH.fetch_add(1, Ordering::Relaxed);
        }
    }

    Ok(())
}

/// Handle mouse release event (detect drag end, double click or triple click).
fn handle_mouse_release() -> Result<(), AppError> {
    // invalidate long press if mouse is released
    LONG_PRESS_EPOCH.fetch_add(1, Ordering::Relaxed);

    // reset drag start position
    DRAG_START_POS.set(None);

    let triple_click_tracked = is_triple_click_tracked();
    if triple_click_tracked
        && (LONG_PRESS_TRIGGERED.load(Ordering::Relaxed)
            || IS_DRAGGING.get()
            || SHIFT_PRESSED.get())
    {
        cancel_pending_click(true);
    }

    // skip other events if long press was triggered
    if LONG_PRESS_TRIGGERED.load(Ordering::Relaxed) {
        LONG_PRESS_TRIGGERED.store(false, Ordering::Relaxed);
        IS_DRAGGING.set(false);
        return Ok(());
    }

    // only process text selection if cursor was valid
    // inspired by https://github.com/0xfullex/selection-hook
    let is_valid_cursor = IS_VALID_CURSOR.get() || is_ibeam_cursor();

    if let Some(shortcut) = take_selection_gesture() {
        if is_valid_cursor {
            emit_event(shortcut, None)?;
        }
        return Ok(());
    }

    // Rules remain exclusive. Capture an automatic double-click copy while its source still has focus.
    let pos = mouse_pos()?;
    let (count, epoch) = record_click(Instant::now(), pos, is_valid_cursor, triple_click_tracked);
    let captured = count == 2
        && match CopyEpoch::begin_mouse_selection() {
            Some(copy_epoch) => {
                start_automatic_selection(DBCLICK_SHORTCUT, copy_epoch, Some(epoch))?
            }
            None => false,
        };
    match count {
        2 if captured => (),
        2 if triple_click_tracked => {
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(MAX_DBCLICK_INTERVAL).await;
                if is_triple_click_tracked()
                    && !SHORTCUT_PAUSED.load(Ordering::Relaxed)
                    && SHORTCUT_SUSPEND.load(Ordering::Relaxed) == 0
                {
                    let _ = emit_event(DBCLICK_SHORTCUT, Some(epoch));
                }
            });
        }
        2 => emit_event(DBCLICK_SHORTCUT, None)?,
        3 => emit_event(TRIPLE_CLICK_SHORTCUT, None)?,
        _ => (),
    }

    Ok(())
}

// Consume release state before any fallible store lookup or event delivery.
fn take_selection_gesture() -> Option<&'static str> {
    if IS_DRAGGING.replace(false) {
        return Some(DRAG_SHORTCUT);
    }
    if SHIFT_PRESSED.get() {
        #[cfg(target_os = "macos")]
        SHIFT_PRESSED.set(false);
        return Some("Shift+MouseClick");
    }
    None
}

/// Record whether the current press qualifies as a third click.
fn record_third_press(now: Instant, pos: (f64, f64)) {
    LAST_CLICK.set(LAST_CLICK.get().map(|mut click| {
        click.third_pressed = click.count == 2
            && now.duration_since(click.time) < MAX_DBCLICK_INTERVAL
            && distance(pos, click.pos) < MAX_DBCLICK_DISTANCE;
        click
    }));
}

/// Record mouse release and update consecutive click count.
fn record_click(
    now: Instant,
    pos: (f64, f64),
    is_valid_cursor: bool,
    triple_click_tracked: bool,
) -> (u8, u64) {
    let epoch = *MOUSE_CLICK_EPOCH.lock().unwrap_or_else(|e| e.into_inner());
    let mut click = Click {
        time: now,
        pos,
        valid_cursor: is_valid_cursor,
        count: 1,
        third_pressed: false,
        epoch,
    };
    if let Some(last) = LAST_CLICK.get() {
        let valid_interval = if last.count == 2 {
            last.third_pressed
        } else {
            now.duration_since(last.time) < MAX_DBCLICK_INTERVAL
        };
        if last.epoch == epoch
            && (is_valid_cursor || last.valid_cursor)
            && valid_interval
            && distance(pos, last.pos) < MAX_DBCLICK_DISTANCE
        {
            click.count = last.count + 1;
            click.valid_cursor |= last.valid_cursor;
        }
    }
    debug!("Detected mouse click count: {}", click.count);
    LAST_CLICK.set(
        if click.count == 3 || (click.count == 2 && !triple_click_tracked) {
            None
        } else {
            Some(click)
        },
    );
    (click.count, epoch)
}

/// Cancel pending double click and optionally reset click sequence.
fn cancel_pending_click(reset_sequence: bool) {
    let mut current_epoch = MOUSE_CLICK_EPOCH.lock().unwrap_or_else(|e| e.into_inner());
    let epoch = *current_epoch;
    *current_epoch = epoch.wrapping_add(1);
    // only the mouse listener updates its thread-local click state
    LAST_CLICK.set(
        LAST_CLICK
            .get()
            .filter(|click| !reset_sequence && click.epoch == epoch)
            .map(|mut click| {
                click.epoch = epoch.wrapping_add(1);
                click
            }),
    );
}

/// Dispatch pending double click if its epoch is still valid.
fn dispatch_pending_double_click(
    epoch: u64,
    dispatch: impl FnOnce() -> Result<(), AppError>,
) -> Result<bool, AppError> {
    let mut current_epoch = MOUSE_CLICK_EPOCH.lock().unwrap_or_else(|e| e.into_inner());
    if *current_epoch != epoch {
        return Ok(false);
    }
    *current_epoch = epoch.wrapping_add(1);
    dispatch()?;
    Ok(true)
}

/// Calculate distance between two points.
fn distance(p1: (f64, f64), p2: (f64, f64)) -> f64 {
    ((p1.0 - p2.0).powi(2) + (p1.1 - p2.1).powi(2)).sqrt()
}

/// Get current mouse position using enigo.
/// Returns physical coordinates on Windows, logical coordinates on macOS.
fn mouse_pos() -> Result<(f64, f64), AppError> {
    Ok(lock_enigo()?
        .as_ref()?
        .location()
        .map(|(x, y)| (x as f64, y as f64))?)
}

/// Check if current cursor is I-beam.
fn is_ibeam_cursor() -> bool {
    if IBEAM_CURSOR.load(Ordering::Relaxed) {
        platform::is_ibeam_cursor()
    } else {
        // if I-beam cursor check is disabled, consider all cursors as valid
        true
    }
}

/// Bind the capture to this gesture before yielding to the clipboard or frontend.
/// Returns false when the gesture cannot be captured and should be emitted as it is
/// with copy on select off; the frontend then reads the selection itself.
fn start_automatic_selection(
    shortcut: &'static str,
    copy_epoch: CopyEpoch,
    double_click: Option<u64>,
) -> Result<bool, AppError> {
    let deadline = tokio::time::Instant::now() + MAX_DBCLICK_INTERVAL;
    let Some(app) = APP_HANDLE.lock()?.clone() else {
        return Ok(false);
    };
    let (source, app_id) = match route_gesture(
        shortcut,
        DRAG_PRESS_WINDOW.take().and_then(|origin| origin.id()),
        platform::get_selection_window(),
        |source| get_shortcut_context(&app, shortcut, Some(source)),
    ) {
        GestureRoute::Capture(source, app_id) => (source, app_id),
        GestureRoute::Ordinary => return Ok(false),
        GestureRoute::Blocked => return Ok(true),
    };
    let guard = CopyGuard::Automatic(copy_epoch, source);
    if !guard.is_current() {
        return Ok(true);
    }
    // Clipboard capture can still complete if the frontend is temporarily unreachable.
    let notified = app.emit(
        "shortcut",
        serde_json::json!({
            "shortcut": shortcut, "captureId": copy_epoch, "pending": true
        }),
    );
    if let Err(error) = &notified {
        warn!("Could not announce automatic selection: {error}");
    }

    tauri::async_runtime::spawn(async move {
        let capture = read_selection(app.clone(), true, guard);
        let dispatch = |selection: Option<String>| -> Result<(), AppError> {
            if notified.is_ok() && guard.is_current() {
                app.emit(
                    "shortcut",
                    gesture_payload(shortcut, &app_id, copy_epoch, selection),
                )?;
            }
            Ok(())
        };
        let result = if let Some(epoch) = double_click {
            copy_before_double_click_rules(
                epoch,
                capture,
                tokio::time::sleep_until(deadline),
                || guard.can_read(),
                dispatch,
            )
            .await
        } else {
            capture.await.and_then(|selection| {
                if selection
                    .as_ref()
                    .is_some_and(|text| text.trim().is_empty())
                {
                    Ok(())
                } else {
                    dispatch(selection)
                }
            })
        };
        if let Err(error) = result {
            warn!("Could not complete automatic selection: {error}");
        }
    });
    Ok(true)
}

/// A captured selection completes its pending capture. Without one (the clipboard
/// could not be backed up), the event matches copy on select off.
fn gesture_payload(
    shortcut: &str,
    app_id: &str,
    copy_epoch: CopyEpoch,
    selection: Option<String>,
) -> serde_json::Value {
    match selection {
        Some(selection) => serde_json::json!({
            "shortcut": shortcut, "selection": selection, "appId": app_id, "captureId": copy_epoch
        }),
        None => serde_json::json!({ "shortcut": shortcut, "selection": "", "appId": app_id }),
    }
}

#[derive(Debug, PartialEq, Eq)]
enum GestureRoute {
    Capture(platform::SelectionWindow, String),
    /// Emit the gesture as with copy on select off.
    Ordinary,
    /// A blacklist rule matches the source.
    Blocked,
}

/// Only a blacklist match suppresses the gesture. When the source cannot be bound
/// to the gesture, its rules still run through the ordinary selection read.
fn route_gesture(
    shortcut: &str,
    pressed: Option<isize>,
    source: Option<platform::SelectionWindow>,
    context: impl FnOnce(
        platform::SelectionWindow,
    ) -> Result<crate::commands::FrontmostContext, AppError>,
) -> GestureRoute {
    let Some(source) = source else {
        return GestureRoute::Ordinary;
    };
    if shortcut == DRAG_SHORTCUT && pressed != Some(source.window) {
        return GestureRoute::Ordinary;
    }
    match context(source) {
        Ok(context) if context.unconfirmed_page => GestureRoute::Ordinary,
        Ok(context) if context.blocked => GestureRoute::Blocked,
        Ok(context) => GestureRoute::Capture(source, context.app_id),
        Err(_) => GestureRoute::Ordinary,
    }
}

async fn copy_before_double_click_rules(
    epoch: u64,
    capture: impl std::future::Future<Output = Result<Option<String>, AppError>>,
    deadline: impl std::future::Future<Output = ()>,
    source_still_active: impl FnOnce() -> bool,
    dispatch: impl FnOnce(Option<String>) -> Result<(), AppError>,
) -> Result<(), AppError> {
    let selection = capture.await?;
    if selection
        .as_ref()
        .is_some_and(|text| text.trim().is_empty())
    {
        return Ok(());
    }
    deadline.await;
    // A captured rule still needs its source. An ordinary read runs as with the feature off.
    if selection.is_none() || source_still_active() {
        dispatch_pending_double_click(epoch, || dispatch(selection))?;
    }
    Ok(())
}

fn mouse_shortcut_app_id(app: &tauri::AppHandle, shortcut: &str) -> Option<String> {
    match get_shortcut_context(app, shortcut, None) {
        Ok(context) if context.blocked => None,
        Ok(context) => Some(context.app_id),
        Err(_) => Some(String::new()),
    }
}

/// Emit mouse event; the frontend fetches the selection when needed.
fn emit_event(shortcut: &'static str, click_epoch: Option<u64>) -> Result<(), AppError> {
    if shortcut != "LongPress" && click_epoch.is_none() {
        if let Some(copy_epoch) = CopyEpoch::begin_mouse_selection() {
            if start_automatic_selection(shortcut, copy_epoch, None)? {
                return Ok(());
            }
        }
    }
    let app = APP_HANDLE.lock()?.clone();
    if let Some(app) = app {
        let Some(app_id) = mouse_shortcut_app_id(&app, shortcut) else {
            return Ok(());
        };
        let dispatch = || -> Result<(), AppError> {
            app.emit(
                "shortcut",
                serde_json::json!({
                    "shortcut": shortcut,
                    "selection": "",
                    "appId": app_id
                }),
            )?;
            Ok(())
        };
        if let Some(epoch) = click_epoch {
            // Recheck after the blacklist lookup, before invalidating a newer selection.
            dispatch_pending_double_click(epoch, dispatch)?;
        } else {
            dispatch()?;
        }
    }

    Ok(())
}

/// Close native action menu if it is open.
/// Returns true when the key was handled and should not hide the toolbar.
fn close_native_menu(key: Key, platform_code: u32) -> Result<bool, AppError> {
    #[cfg(target_os = "windows")]
    let _ = platform_code;

    if !TOOLBAR_MENU_OPEN.load(Ordering::Relaxed) {
        return Ok(false);
    }

    if matches!(key, Key::Escape) {
        TOOLBAR_MENU_OPEN.store(false, Ordering::Relaxed);
        return Ok(false);
    }

    #[cfg(target_os = "windows")]
    if matches!(key, Key::ControlLeft | Key::ControlRight) {
        return Ok(true);
    }

    #[cfg(target_os = "macos")]
    if matches!(key, Key::MetaLeft | Key::MetaRight)
        || matches!(platform_code, MACOS_LEFT_COMMAND | MACOS_RIGHT_COMMAND)
    {
        return Ok(true);
    }

    #[cfg(target_os = "windows")]
    let copy_shortcut = (matches!(key, Key::KeyC) || platform_code == WINDOWS_KEY_C)
        && copy_modifiers_match(windows_control_key_pressed);

    #[cfg(target_os = "macos")]
    let copy_shortcut = (matches!(key, Key::KeyC) || platform_code == MACOS_KEY_C)
        && copy_modifiers_match(macos_command_key_pressed);

    if TOOLBAR_MENU_OPEN.swap(false, Ordering::Relaxed) {
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_millis(10)).await;

            let _guard = ShortcutHandlerGuard::suspend();
            let escape_result = (|| -> Result<(), AppError> {
                let mut enigo_guard = lock_enigo()?;
                let enigo = enigo_guard.as_mut()?;
                Ok(enigo.key(EnigoKey::Escape, Direction::Click)?)
            })();

            if let Err(error) = escape_result {
                debug!("Native menu close failed: {:?}", error);
                return;
            }

            if copy_shortcut {
                tokio::time::sleep(Duration::from_millis(100)).await;

                if let Some(app) = APP_HANDLE
                    .lock()
                    .ok()
                    .and_then(|guard| guard.as_ref().cloned())
                {
                    let _ = app.run_on_main_thread(|| {
                        let _ = send_copy_keys(Some(true), Some(true));
                    });
                } else {
                    let _ = send_copy_keys(Some(true), Some(true));
                }
            }
        });

        return Ok(false);
    }

    Ok(false)
}

/// Hide toolbar if click is outside its bounds.
fn hide_toolbar(check_position: bool) -> Result<(), AppError> {
    // a toolbar docked to a pinned capture closes with the pin
    if TOOLBAR_DOCKED.load(Ordering::Relaxed) {
        return Ok(());
    }

    // get toolbar window
    let toolbar = APP_HANDLE
        .lock()?
        .as_ref()
        .and_then(|app| app.get_webview_window("toolbar"))
        .ok_or("Toolbar window not available")?;

    // check if toolbar is visible
    if !toolbar.is_visible().unwrap_or(false) {
        return Ok(());
    }

    // if no need to check position, hide directly
    if !check_position {
        let _ = toolbar.close();
        return Ok(());
    }

    // get mouse click position
    let (click_x, click_y) = mouse_pos()?;

    // get scale factor for coordinate conversion
    #[cfg(target_os = "windows")]
    let scale_factor = 1.0;
    #[cfg(not(target_os = "windows"))]
    let scale_factor = toolbar
        .current_monitor()?
        .map(|m| m.scale_factor())
        .unwrap_or(1.0);

    // get toolbar position and size
    // convert to logical coordinates on macOS
    let toolbar_pos = toolbar.outer_position()?;
    let toolbar_size = toolbar.outer_size()?;
    let toolbar_x = toolbar_pos.x as f64 / scale_factor;
    let toolbar_y = toolbar_pos.y as f64 / scale_factor;
    let toolbar_width = toolbar_size.width as f64 / scale_factor;
    let toolbar_height = toolbar_size.height as f64 / scale_factor;

    // check if click is outside toolbar bounds
    let is_outside = click_x < toolbar_x
        || click_x > toolbar_x + toolbar_width
        || click_y < toolbar_y
        || click_y > toolbar_y + toolbar_height;

    if is_outside {
        // the close request is intercepted in lib.rs to emit hide event
        let _ = toolbar.close();
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::SystemTime;

    /// Click epochs, copy epochs and the setting are process-wide.
    fn lock_shared_state() -> std::sync::MutexGuard<'static, ()> {
        crate::commands::COPY_STATE_TEST
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    fn context(blocked: bool, unconfirmed_page: bool) -> crate::commands::FrontmostContext {
        crate::commands::FrontmostContext {
            blocked: blocked || unconfirmed_page,
            unconfirmed_page,
            app_id: "app".into(),
        }
    }

    #[test]
    fn drag_only_captures_the_window_where_the_button_was_pressed() {
        let source = platform::SelectionWindow {
            process: 12,
            window: 3,
        };
        for (pressed, released, route) in [
            (
                Some(3),
                Some(source),
                GestureRoute::Capture(source, "app".into()),
            ),
            // Same app, another window already has a selection: read it only as with
            // copy on select off, never into the clipboard.
            (Some(2), Some(source), GestureRoute::Ordinary),
            (None, Some(source), GestureRoute::Ordinary), // press window not resolved
            (Some(3), None, GestureRoute::Ordinary),
        ] {
            let captured = matches!(route, GestureRoute::Capture(..));
            assert_eq!(
                route_gesture(DRAG_SHORTCUT, pressed, released, |_| {
                    assert!(captured, "unexpected context lookup in the destination");
                    Ok(context(false, false))
                }),
                route
            );
        }
    }

    #[test]
    fn only_a_blacklist_match_suppresses_a_gesture_that_cannot_be_captured() {
        let source = platform::SelectionWindow {
            process: 12,
            window: 3,
        };
        assert_eq!(
            route_gesture(DBCLICK_SHORTCUT, None, None, |_| panic!("no source")),
            GestureRoute::Ordinary
        );
        for (blocked, unconfirmed_page, route) in [
            (true, false, GestureRoute::Blocked),
            (false, true, GestureRoute::Ordinary),
            (false, false, GestureRoute::Capture(source, "app".into())),
        ] {
            assert_eq!(
                route_gesture(DBCLICK_SHORTCUT, None, Some(source), |_| {
                    Ok(context(blocked, unconfirmed_page))
                }),
                route
            );
        }
        assert_eq!(
            route_gesture(DBCLICK_SHORTCUT, None, Some(source), |_| Err(
                "store unavailable".into()
            )),
            GestureRoute::Ordinary
        );
    }

    #[test]
    fn an_unavailable_capture_is_delivered_like_copy_on_select_off() {
        let epoch = CopyEpoch::default();
        assert_eq!(
            gesture_payload(DRAG_SHORTCUT, "app", epoch, Some("word".into())),
            serde_json::json!({
                "shortcut": DRAG_SHORTCUT, "selection": "word", "appId": "app", "captureId": 0
            })
        );
        // No captureId: the frontend reads the selection as for an ordinary gesture.
        assert_eq!(
            gesture_payload(DRAG_SHORTCUT, "app", epoch, None),
            serde_json::json!({ "shortcut": DRAG_SHORTCUT, "selection": "", "appId": "app" })
        );
    }

    #[test]
    fn release_consumes_gesture_state_even_when_dispatch_fails() {
        IS_DRAGGING.set(true);
        SHIFT_PRESSED.set(false);
        let dispatch = || -> Result<(), AppError> {
            if take_selection_gesture().is_some() {
                return Err("emit failed".into());
            }
            Ok(())
        };
        assert!(dispatch().is_err());
        assert!(dispatch().is_ok());
        SHIFT_PRESSED.set(true);
        assert!(dispatch().is_err());
        assert_eq!(SHIFT_PRESSED.get(), cfg!(target_os = "windows"));
        SHIFT_PRESSED.set(false);
    }

    #[test]
    fn click_sequences_keep_double_and_triple_clicks_exclusive() {
        let _test = lock_shared_state();
        let start = Instant::now();
        let pos = (10.0, 10.0);

        // check click counts with and without triple click registration
        for (registered, expected) in [(false, [1, 2, 1, 2]), (true, [1, 2, 3, 1])] {
            cancel_pending_click(true);
            for (index, count) in expected.into_iter().enumerate() {
                cancel_pending_click(false);
                record_third_press(start + Duration::from_millis(index as u64 * 100), pos);
                assert_eq!(
                    record_click(
                        start + Duration::from_millis(index as u64 * 100),
                        pos,
                        true,
                        registered,
                    )
                    .0,
                    count,
                );
            }
        }

        // check interval, distance and cursor limits for consecutive clicks
        for (interval, offset, valid_cursor, expected) in [
            (499, 2.0, true, 3),
            (500, 0.0, true, 1),
            (100, 3.0, true, 1),
            (100, 0.0, false, 1),
        ] {
            cancel_pending_click(true);
            let mut count = 0;
            for index in 0..3 {
                cancel_pending_click(false);
                record_third_press(
                    start + Duration::from_millis(index * interval),
                    (pos.0 + index as f64 * offset, pos.1),
                );
                count = record_click(
                    start + Duration::from_millis(index * interval),
                    (pos.0 + index as f64 * offset, pos.1),
                    valid_cursor,
                    true,
                )
                .0;
            }
            assert_eq!(count, expected);
        }

        // emit once on timeout and start a new click sequence afterward
        cancel_pending_click(true);
        record_click(start, pos, true, true);
        let (_, epoch) = record_click(start + Duration::from_millis(100), pos, true, true);
        let mut emitted = 0;
        assert!(dispatch_pending_double_click(epoch, || {
            emitted += 1;
            Ok(())
        })
        .unwrap());
        assert!(
            !dispatch_pending_double_click(epoch, || panic!("duplicate double click")).unwrap()
        );
        assert_eq!(emitted, 1);
        cancel_pending_click(false);
        assert_eq!(
            record_click(start + Duration::from_millis(601), pos, true, true).0,
            1,
        );

        // cancel pending double click on third press and preserve the click count
        let (_, epoch) = record_click(start + Duration::from_millis(700), pos, true, true);
        cancel_pending_click(false);
        record_third_press(start + Duration::from_millis(750), pos);
        assert!(!dispatch_pending_double_click(epoch, || panic!("canceled double click")).unwrap());
        assert_eq!(
            record_click(start + Duration::from_millis(800), pos, true, true).0,
            3,
        );

        // cancel pending double click and reset the click sequence on other input
        record_click(start + Duration::from_millis(900), pos, true, true);
        let (_, epoch) = record_click(start + Duration::from_millis(1000), pos, true, true);
        cancel_pending_click(true);
        assert!(!dispatch_pending_double_click(epoch, || panic!("canceled double click")).unwrap());
        assert_eq!(
            record_click(start + Duration::from_millis(1100), pos, true, true).0,
            1,
        );

        // invalidate click state when registration changes or handling is suspended
        *MOUSE_CLICK_EPOCH.lock().unwrap() += 1;
        cancel_pending_click(false);
        assert_eq!(
            record_click(start + Duration::from_millis(1200), pos, true, false).0,
            1,
        );
        cancel_pending_click(true);

        // accept a timely third press even if release occurs after 500ms
        // reject late presses or clicks outside the distance limit
        for (press_ms, press_offset, release_offset, expected) in [
            (450, 0.0, 0.0, 3),
            (499, 0.0, 0.0, 3),
            (500, 0.0, 0.0, 1),
            (501, 0.0, 0.0, 1),
            (450, 3.0, 0.0, 1),
            (450, 0.0, 3.0, 1),
        ] {
            cancel_pending_click(true);
            record_click(start, pos, true, true);
            let second_release = start + Duration::from_millis(100);
            let (_, epoch) = record_click(second_release, pos, true, true);
            cancel_pending_click(false);
            record_third_press(
                second_release + Duration::from_millis(press_ms),
                (pos.0 + press_offset, pos.1),
            );
            assert!(!dispatch_pending_double_click(epoch, || panic!(
                "double before third release"
            ))
            .unwrap());
            assert_eq!(
                record_click(
                    second_release + Duration::from_millis(550),
                    (pos.0 + release_offset, pos.1),
                    true,
                    true,
                )
                .0,
                expected,
            );
        }

        // invalidate recorded third press on other gestures or epoch changes
        for reset_sequence in [false, true] {
            cancel_pending_click(true);
            record_click(start, pos, true, true);
            record_click(start + Duration::from_millis(100), pos, true, true);
            cancel_pending_click(false);
            record_third_press(start + Duration::from_millis(550), pos);
            if reset_sequence {
                cancel_pending_click(true);
            } else {
                *MOUSE_CLICK_EPOCH.lock().unwrap() += 1;
            }
            assert_eq!(
                record_click(start + Duration::from_millis(650), pos, true, true).0,
                1,
            );
        }

        // cancel during blacklist or lock preparation before the final dispatch check
        cancel_pending_click(true);
        record_click(start, pos, true, true);
        let (_, epoch) = record_click(start + Duration::from_millis(100), pos, true, true);
        std::thread::spawn(|| cancel_pending_click(true))
            .join()
            .unwrap();
        assert!(!dispatch_pending_double_click(epoch, || panic!("stale dispatch")).unwrap());

        // finish event dispatch before another thread can cancel it
        cancel_pending_click(true);
        record_click(start, pos, true, true);
        let (_, epoch) = record_click(start + Duration::from_millis(100), pos, true, true);
        let (start_cancel, cancel_ready) = std::sync::mpsc::channel();
        let (lock_checked, lock_result) = std::sync::mpsc::channel();
        let cancellation = std::thread::spawn(move || {
            cancel_ready.recv().unwrap();
            let available = MOUSE_CLICK_EPOCH.try_lock().is_ok();
            lock_checked.send(available).unwrap();
            cancel_pending_click(true);
        });
        assert!(dispatch_pending_double_click(epoch, || {
            start_cancel.send(()).unwrap();
            assert!(
                !lock_result.recv().unwrap(),
                "cancellation slipped ahead of emit"
            );
            Ok(())
        })
        .unwrap());
        cancellation.join().unwrap();
        assert!(!dispatch_pending_double_click(epoch, || panic!("replayed dispatch")).unwrap());
        cancel_pending_click(true);
    }

    #[test]
    fn double_click_copies_before_destination_press_or_triple_click() {
        let _test = lock_shared_state();
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let source = (10., 10.);
            let start = Instant::now();
            for destination in [None, Some((50., 50.)), Some(source)] {
                cancel_pending_click(true);
                record_click(start, source, true, true);
                let second = start + Duration::from_millis(50);
                let (count, epoch) = record_click(second, source, true, true);
                assert_eq!(count, 2);
                let clipboard = Cell::new("original");
                let double_rule = Cell::new(false);
                copy_before_double_click_rules(
                    epoch,
                    async {
                        clipboard.set("word");
                        Ok(Some("word".into()))
                    },
                    async {
                        if let Some(pos) = destination {
                            // A new press cancels the pending rule, preserving a possible third click.
                            assert_eq!(clipboard.get(), "word");
                            cancel_pending_click(false);
                            record_third_press(second + Duration::from_millis(50), pos);
                            let (count, _) =
                                record_click(second + Duration::from_millis(60), pos, true, true);
                            assert_eq!(count, if pos == source { 3 } else { 1 });
                        }
                    },
                    || true,
                    |selection| {
                        assert_eq!(selection.as_deref(), Some("word"));
                        double_rule.set(true);
                        Ok(())
                    },
                )
                .await
                .unwrap();
                assert_eq!(clipboard.get(), "word");
                assert_eq!(double_rule.get(), destination.is_none());
            }
            // Another window became active without a mouse press.
            let epoch = *MOUSE_CLICK_EPOCH.lock().unwrap();
            copy_before_double_click_rules(
                epoch,
                async { Ok(Some("word".into())) },
                async {},
                || false,
                |_| panic!("dispatched a rule after losing the source window"),
            )
            .await
            .unwrap();
            // Without a capture the rule still waits for a possible third click, then
            // runs like copy on select off, which does not track the source window.
            for third_click in [false, true] {
                cancel_pending_click(true);
                record_click(start, source, true, true);
                let (_, epoch) =
                    record_click(start + Duration::from_millis(50), source, true, true);
                let dispatched = Cell::new(false);
                copy_before_double_click_rules(
                    epoch,
                    async { Ok(None) },
                    async {
                        if third_click {
                            cancel_pending_click(false);
                        }
                    },
                    || panic!("an ordinary read does not need the source window"),
                    |selection| {
                        assert_eq!(selection, None);
                        dispatched.set(true);
                        Ok(())
                    },
                )
                .await
                .unwrap();
                assert_eq!(dispatched.get(), !third_click);
            }
            cancel_pending_click(true);
        });
    }

    #[test]
    fn ctrl_insert_is_a_manual_copy_only_on_windows() {
        for windows in [true, false] {
            assert!(is_manual_copy_key(Key::KeyC, windows));
            assert_eq!(is_manual_copy_key(Key::Insert, windows), windows);
            assert!(!is_manual_copy_key(Key::KeyV, windows));
        }
    }

    #[test]
    fn shift_released_during_a_screen_selection_is_not_kept() {
        let _test = lock_shared_state();
        let key_event = |event_type| Event {
            time: SystemTime::now(),
            unicode: None,
            event_type,
            platform_code: 0,
            position_code: 0,
            usb_hid: 0,
            extra_data: 0,
        };
        // Shift was down when the OCR shortcut fired, then released over the selector
        SHIFT_PRESSED.set(true);
        CAPTURE_ACTIVE.store(true, Ordering::Relaxed);
        handle_mouse_event(key_event(EventType::KeyRelease(Key::ShiftLeft)));
        let released = !SHIFT_PRESSED.get();
        handle_mouse_event(key_event(EventType::KeyPress(Key::ShiftRight)));
        let pressed = SHIFT_PRESSED.get();
        handle_mouse_event(key_event(EventType::KeyRelease(Key::ShiftRight)));
        CAPTURE_ACTIVE.store(false, Ordering::Relaxed);
        assert!(released);
        assert!(pressed);
        assert!(!SHIFT_PRESSED.get());
        assert_eq!(take_selection_gesture(), None);
    }

    #[test]
    fn manual_copy_requires_only_the_platform_copy_modifier() {
        let _test = lock_shared_state();
        let _suspended = ShortcutHandlerGuard::suspend();
        #[cfg(target_os = "macos")]
        let (left, right, other) = (Key::MetaLeft, Key::MetaRight, Key::ControlLeft);
        #[cfg(target_os = "windows")]
        let (left, right, other) = (Key::ControlLeft, Key::ControlRight, Key::MetaLeft);
        let key = |event_type| {
            handle_mouse_event(Event {
                time: SystemTime::now(),
                unicode: None,
                event_type,
                platform_code: 0,
                position_code: 0,
                usb_hid: 0,
                extra_data: 0,
            })
        };
        COPY_MODIFIERS.with_borrow_mut(HashSet::clear);
        let before = CopyEpoch::current();
        key(EventType::KeyPress(left));
        key(EventType::KeyPress(right));
        key(EventType::KeyRelease(left));
        for extra in [Key::Alt, Key::AltGr, other, Key::Function] {
            key(EventType::KeyPress(extra));
            key(EventType::KeyPress(Key::KeyC));
            key(EventType::KeyRelease(Key::KeyC));
            key(EventType::KeyRelease(extra));
            assert_eq!(CopyEpoch::current(), before);
        }
        key(EventType::KeyPress(Key::KeyC));
        key(EventType::KeyRelease(Key::KeyC));
        key(EventType::KeyRelease(right));
        assert_ne!(CopyEpoch::current(), before);
        assert!(!copy_modifiers_match(|| false));
    }

    #[test]
    fn shift_copy_is_specific_to_windows_terminal() {
        let mut held = HashSet::from([Key::ControlRight, Key::ShiftLeft]);
        assert!(terminal_copy_chord(Key::KeyC, &held, || true));
        assert!(!terminal_copy_chord(Key::KeyC, &held, || false));
        assert!(!terminal_copy_chord(Key::Insert, &held, || unreachable!()));
        held.insert(Key::Alt);
        assert!(!terminal_copy_chord(Key::KeyC, &held, || unreachable!()));
    }

    #[test]
    fn copy_detection_distinguishes_simulated_and_user_input() {
        let _test = lock_shared_state();
        #[cfg(target_os = "macos")]
        let modifier = Key::MetaLeft;
        #[cfg(target_os = "windows")]
        let modifier = Key::ControlLeft;

        // Exercise the listener while a selection read suspends shortcuts (copy on select
        // off), while they are paused, and after a late synthetic release.
        for (suspended, paused, marker, should_interrupt) in [
            (false, false, SIMULATED_INPUT_MARKER, false),
            (true, false, SIMULATED_INPUT_MARKER, false),
            (false, true, SIMULATED_INPUT_MARKER, false),
            (true, false, 0, true),
            (true, false, enigo::EVENT_MARKER, true),
            (false, true, 0, true),
            (false, false, 0, true),
            (false, false, enigo::EVENT_MARKER, true),
        ] {
            assert!(!COPY_ON_SELECT.load(Ordering::Relaxed));
            let _suspended = suspended.then(ShortcutHandlerGuard::suspend);
            SHORTCUT_PAUSED.store(paused, Ordering::Relaxed);
            COPY_MODIFIERS.with_borrow_mut(HashSet::clear);
            let pending_copy = CopyEpoch::current();
            for event_type in [
                EventType::KeyPress(modifier),
                EventType::KeyPress(Key::KeyC),
                EventType::KeyRelease(Key::KeyC),
                EventType::KeyRelease(modifier),
            ] {
                let event = Event {
                    time: SystemTime::now(),
                    unicode: None,
                    event_type,
                    platform_code: 0,
                    position_code: 0,
                    usb_hid: 0,
                    extra_data: marker as _,
                };
                handle_mouse_event(event);
            }
            SHORTCUT_PAUSED.store(false, Ordering::Relaxed);
            assert_eq!(
                pending_copy != CopyEpoch::current(),
                should_interrupt,
                "unexpected copy interruption for marker {marker:#x} \
                 (suspended: {suspended}, paused: {paused})",
            );
        }
    }
}
