use super::PasteProgress;
use crate::error::AppError;
use core_foundation::array::CFArray;
use core_foundation::base::{CFRange, CFType, CFTypeRef, TCFType};
use core_foundation::string::{CFString, CFStringRef};
use plist::Value;
use std::collections::HashMap;
use std::os::raw::c_void;
use std::path::Path;
use std::sync::Mutex;
use std::time::Instant;

// bounds validation constants
const MIN_VALID_WIDTH: f64 = 1.0;
const MAX_VALID_HEIGHT: f64 = 100.0;
const MAX_VALID_COORDINATE: f64 = 10000.0;

// editable accessibility roles
const EDITABLE_AX_ROLES: &[&str] = &["AXTextField", "AXTextArea", "AXComboBox"];

// AXValueType enumerations
// https://developer.apple.com/documentation/applicationservices/axvaluetype
const AX_VALUE_TYPE_CG_RECT: i32 = 3;
const AX_VALUE_TYPE_CF_RANGE: i32 = 4;

// track PIDs with their last processed time to avoid redundant AXAPI setup
// each PID entry is valid for 5 seconds, after which it's considered a new process
const PID_CACHE_EXPIRE_SECS: u64 = 5;
static PROCESSED_PIDS: Mutex<Option<HashMap<i32, Instant>>> = Mutex::new(None);

/// Native identifier for the application that owned focus before the popup opened.
pub type FocusTarget = i32;

/// Selection of the focused text element captured immediately before a paste.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PasteAnchor {
    location: isize,
    length: isize,
}

// NSPoint structure for macOS AppKit
#[repr(C)]
#[derive(Clone, Copy)]
struct NSPoint {
    x: f64,
    y: f64,
}

// CGRect structures for macOS CoreGraphics
#[repr(C)]
struct CGRect {
    origin: CGPoint,
    size: CGSize,
}

#[repr(C)]
struct CGPoint {
    x: f64,
    y: f64,
}

#[repr(C)]
struct CGSize {
    width: f64,
    height: f64,
}

// declare external functions from macOS ApplicationServices framework
#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    unsafe fn AXIsProcessTrusted() -> bool;

    unsafe fn AXUIElementCreateSystemWide() -> CFTypeRef;

    unsafe fn AXUIElementCreateApplication(pid: i32) -> CFTypeRef;

    unsafe fn _AXUIElementGetWindow(element: CFTypeRef, window: *mut u32) -> i32;

    unsafe fn AXUIElementGetPid(element: CFTypeRef, pid: *mut i32) -> i32;

    unsafe fn AXUIElementCopyAttributeValue(
        element: CFTypeRef,
        attribute: CFStringRef,
        value: *mut CFTypeRef,
    ) -> i32;

    unsafe fn AXUIElementSetAttributeValue(
        element: CFTypeRef,
        attribute: CFStringRef,
        value: CFTypeRef,
    ) -> i32;

    unsafe fn AXUIElementCopyParameterizedAttributeValue(
        element: CFTypeRef,
        attribute: CFStringRef,
        parameter: CFTypeRef,
        value: *mut CFTypeRef,
    ) -> i32;

    unsafe fn AXValueCreate(value_type: i32, value_ptr: *const c_void) -> CFTypeRef;

    unsafe fn AXValueGetValue(value: CFTypeRef, value_type: i32, value_ptr: *mut c_void) -> bool;
}

// declare external functions from macOS AppKit framework
#[link(name = "AppKit", kind = "framework")]
unsafe extern "C" {
    unsafe fn objc_getClass(name: *const i8) -> *const c_void;

    unsafe fn sel_registerName(str: *const i8) -> *const c_void;

    unsafe fn objc_msgSend() -> *const c_void;
}

/// Macro to simplify Objective-C method invocation with different return types.
macro_rules! objc_call {
    ($obj:expr, $sel:expr, $ret_type:ty) => {{
        type ObjCFn = unsafe extern "C" fn(*const c_void, *const c_void) -> $ret_type;
        let func: ObjCFn = std::mem::transmute(objc_msgSend as *const c_void);
        func($obj, $sel)
    }};
}

/// Invokes an Objective-C method that returns a pointer.
unsafe fn objc_call_ptr(obj: *const c_void, sel: *const c_void) -> *const c_void {
    objc_call!(obj, sel, *const c_void)
}

/// Invokes an Objective-C method that returns an NSPoint.
unsafe fn objc_call_point(obj: *const c_void, sel: *const c_void) -> NSPoint {
    objc_call!(obj, sel, NSPoint)
}

/// Invokes an Objective-C method that returns an i32.
unsafe fn objc_call_i32(obj: *const c_void, sel: *const c_void) -> i32 {
    objc_call!(obj, sel, i32)
}

/// Invokes an Objective-C method with an i32 argument that returns a pointer.
unsafe fn objc_call_ptr_i32(obj: *const c_void, sel: *const c_void, arg: i32) -> *const c_void {
    type ObjCFn = unsafe extern "C" fn(*const c_void, *const c_void, i32) -> *const c_void;
    let func: ObjCFn = std::mem::transmute(objc_msgSend as *const c_void);
    func(obj, sel, arg)
}

/// Invokes an Objective-C method with a usize argument that returns an Objective-C BOOL.
unsafe fn objc_call_bool_usize(obj: *const c_void, sel: *const c_void, arg: usize) -> bool {
    type ObjCFn = unsafe extern "C" fn(*const c_void, *const c_void, usize) -> i8;
    let func: ObjCFn = std::mem::transmute(objc_msgSend as *const c_void);
    func(obj, sel, arg) != 0
}

/// Check if two NSPoint values are equal with floating point tolerance.
#[inline]
fn ns_point_equals(p1: NSPoint, p2: NSPoint) -> bool {
    let x_equal = (p1.x - p2.x).abs() < f64::EPSILON;
    let y_equal = (p1.y - p2.y).abs() < f64::EPSILON;
    x_equal && y_equal
}

/// Get UI element attribute value.
fn get_element_attribute(element: &CFType, attribute: &str) -> Result<CFType, AppError> {
    unsafe {
        let mut value_ptr: CFTypeRef = std::ptr::null();
        let error_code = AXUIElementCopyAttributeValue(
            element.as_CFTypeRef(),
            CFString::new(attribute).as_concrete_TypeRef(),
            &mut value_ptr,
        );

        if error_code != 0 || value_ptr.is_null() {
            return Err(format!("Failed to get {}, error code: {}", attribute, error_code).into());
        }

        Ok(CFType::wrap_under_create_rule(value_ptr))
    }
}

/// Set UI element attribute value.
fn set_element_attribute(
    element: &CFType,
    attribute: &str,
    value: CFTypeRef,
) -> Result<(), AppError> {
    unsafe {
        let error_code = AXUIElementSetAttributeValue(
            element.as_CFTypeRef(),
            CFString::new(attribute).as_concrete_TypeRef(),
            value,
        );

        if error_code != 0 {
            return Err(format!("Failed to set {}, error code: {}", attribute, error_code).into());
        }

        Ok(())
    }
}

/// Get currently focused UI element.
fn get_focused_element() -> Result<CFType, AppError> {
    unsafe {
        // check accessibility permission
        if !AXIsProcessTrusted() {
            return Err("Accessibility permission not granted".into());
        }

        // create system-wide AXUIElement
        let sys_element_ptr = AXUIElementCreateSystemWide();
        if sys_element_ptr.is_null() {
            return Err("Failed to create system-wide AXUIElement".into());
        }
        let sys_element = CFType::wrap_under_create_rule(sys_element_ptr);

        // get focused element
        get_element_attribute(&sys_element, "AXFocusedUIElement")
    }
}

/// Get application element by PID.
fn get_application_element(pid: i32) -> Result<CFType, AppError> {
    unsafe {
        let app_element_ptr = AXUIElementCreateApplication(pid);
        if app_element_ptr.is_null() {
            return Err("Failed to create AXUIElement for application".into());
        }
        Ok(CFType::wrap_under_create_rule(app_element_ptr))
    }
}

/// Get the frontmost NSRunningApplication object using NSWorkspace.
/// Returns a raw pointer to the NSRunningApplication object.
fn get_frontmost_application() -> Option<*const c_void> {
    unsafe {
        // get NSWorkspace class
        let ns_workspace_class = objc_getClass(c"NSWorkspace".as_ptr());
        if ns_workspace_class.is_null() {
            return None;
        }

        // get sharedWorkspace selector
        let shared_workspace_sel = sel_registerName(c"sharedWorkspace".as_ptr());
        if shared_workspace_sel.is_null() {
            return None;
        }

        // call [NSWorkspace sharedWorkspace]
        let shared_workspace = objc_call_ptr(ns_workspace_class, shared_workspace_sel);
        if shared_workspace.is_null() {
            return None;
        }

        // get frontmostApplication selector
        let frontmost_app_sel = sel_registerName(c"frontmostApplication".as_ptr());
        if frontmost_app_sel.is_null() {
            return None;
        }

        // call [sharedWorkspace frontmostApplication]
        let frontmost_app = objc_call_ptr(shared_workspace, frontmost_app_sel);
        if frontmost_app.is_null() {
            return None;
        }

        Some(frontmost_app)
    }
}

/// Get the PID of the frontmost application using NSWorkspace.
/// This works even when AXAPI is not enabled for the application.
fn get_frontmost_app_pid() -> Option<i32> {
    unsafe {
        let frontmost_app = get_frontmost_application()?;

        // get processIdentifier selector
        let pid_sel = sel_registerName(c"processIdentifier".as_ptr());
        if pid_sel.is_null() {
            return None;
        }

        // call [frontmostApplication processIdentifier]
        let pid = objc_call_i32(frontmost_app, pid_sel);
        if pid <= 0 {
            return None;
        }

        Some(pid)
    }
}

/// Check whether a focus target is TextGO itself.
pub fn is_own_focus_target(target: FocusTarget) -> bool {
    u32::try_from(target).is_ok_and(|pid| pid == std::process::id())
}

/// Capture the application that currently owns focus.
pub fn get_focus_target() -> Option<FocusTarget> {
    get_frontmost_app_pid()
}

/// WindowServer reports windows in front-to-back order, including mouse-transparent panels.
fn windows_at_point(x: f64, y: f64) -> Option<Vec<isize>> {
    use core_foundation::{dictionary::CFDictionary, number::CFNumber};
    use core_graphics::{geometry::CGRect, window::*};

    let windows = copy_window_info(kCGWindowListOptionOnScreenOnly, kCGNullWindowID)?;
    let mut hits = Vec::new();
    for item in windows.iter() {
        let info = unsafe { CFDictionary::<CFString, CFType>::wrap_under_get_rule((*item).cast()) };
        let attr = |key| info.find(unsafe { CFString::wrap_under_get_rule(key) });
        let bounds = attr(unsafe { kCGWindowBounds })?.downcast::<CFDictionary>()?;
        let rect = CGRect::from_dict_representation(&bounds)?;
        if x >= rect.origin.x
            && x < rect.origin.x + rect.size.width
            && y >= rect.origin.y
            && y < rect.origin.y + rect.size.height
        {
            hits.push(
                attr(unsafe { kCGWindowNumber })?
                    .downcast::<CFNumber>()?
                    .to_i64()? as isize,
            );
        }
    }
    Some(hits)
}

pub(crate) struct PressedWindow(std::sync::mpsc::Receiver<isize>);

impl PressedWindow {
    pub(crate) fn id(self) -> Option<isize> {
        self.0.try_recv().ok()
    }
}

pub(crate) fn mouse_press_window() -> Option<PressedWindow> {
    use core_graphics::display::CGDisplay;
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSEvent, NSWindow};

    let point = NSEvent::mouseLocation();
    let y = CGDisplay::main().bounds().size.height - point.y;
    let at_press = windows_at_point(point.x, y)?;
    let app = crate::APP_HANDLE.lock().ok()?.clone()?;
    let (tx, rx) = std::sync::mpsc::channel();
    app.run_on_main_thread(move || {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let window = NSWindow::windowNumberAtPoint_belowWindowWithWindowNumber(point, 0, mtm);
        let Some(index) = at_press.iter().position(|&id| id == window) else {
            return;
        };
        // Hit-testing accounts for transparent panels. Trust it only if the windows
        // covering the press through the hit window are still in their original order.
        if index == 0
            || windows_at_point(point.x, y).is_some_and(|now| now.starts_with(&at_press[..=index]))
        {
            let _ = tx.send(window);
        }
    })
    .ok()?;
    Some(PressedWindow(rx))
}

pub(crate) fn get_selection_window() -> Option<super::SelectionWindow> {
    use core_foundation::{dictionary::CFDictionary, number::CFNumber};
    use core_graphics::window::*;

    let pid = get_frontmost_app_pid()?;
    let app = get_application_element(pid).ok()?;
    let focused = get_element_attribute(&app, "AXFocusedWindow").ok();
    let mut id = 0;
    if focused.is_some_and(|element| unsafe {
        _AXUIElementGetWindow(element.as_CFTypeRef(), &mut id) == 0 && id != 0
    }) {
        return Some(super::SelectionWindow {
            process: pid as u32,
            window: id as isize,
        });
    }

    // Without a focused AX window we can still bind a single visible window.
    // Z-order alone cannot distinguish a floating panel from a focused sibling.
    let windows = copy_window_info(kCGWindowListOptionOnScreenOnly, kCGNullWindowID)?;
    let candidates = windows.iter().filter_map(|item| unsafe {
        let info = CFDictionary::<CFString, CFNumber>::wrap_under_get_rule((*item).cast());
        let number = |key| info.find(CFString::wrap_under_get_rule(key))?.to_i64();
        if number(kCGWindowOwnerPID)? != i64::from(pid) {
            return None;
        }
        Some((number(kCGWindowLayer)?, number(kCGWindowNumber)?))
    });
    let window = unambiguous_window(candidates)?;
    Some(super::SelectionWindow {
        process: pid as u32,
        window: window as isize,
    })
}

fn unambiguous_window(windows: impl Iterator<Item = (i64, i64)>) -> Option<i64> {
    let mut candidates = windows.filter(|(layer, _)| matches!(layer, 0 | 3 | 8));
    let (_, window) = candidates.next()?;
    candidates.next().is_none().then_some(window)
}

pub(crate) fn clipboard_revision() -> Option<u64> {
    unsafe {
        let class = objc_getClass(c"NSPasteboard".as_ptr());
        let board = objc_call_ptr(class, sel_registerName(c"generalPasteboard".as_ptr()));
        (!board.is_null())
            .then(|| objc_call!(board, sel_registerName(c"changeCount".as_ptr()), isize) as u64)
    }
}

pub(crate) fn copy_modifiers() -> tauri_plugin_global_shortcut::Modifiers {
    use objc2_app_kit::{NSEvent, NSEventModifierFlags as Flags};
    use tauri_plugin_global_shortcut::Modifiers;

    let flags = NSEvent::modifierFlags_class();
    let mut modifiers = Modifiers::empty();
    for (flag, modifier) in [
        (Flags::Command, Modifiers::SUPER),
        (Flags::Control, Modifiers::CONTROL),
        (Flags::Option, Modifiers::ALT),
        (Flags::Shift, Modifiers::SHIFT),
        (Flags::Function, Modifiers::FN),
    ] {
        modifiers.set(modifier, flags.contains(flag));
    }
    modifiers
}

pub(crate) fn send_automatic_copy(
    source: super::SelectionWindow,
    allowed: impl FnOnce() -> bool,
) -> Result<bool, AppError> {
    use core_graphics::event::{CGEvent, CGEventFlags, EventField, KeyCode};
    use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
    use tauri_plugin_global_shortcut::{Code, Modifiers, Shortcut};

    let copy = Shortcut::new(Some(Modifiers::SUPER), Code::KeyC);
    if !crate::REGISTERED_SHORTCUTS.lock()?.contains_key(&copy.id) {
        return crate::commands::send_copy_chord(enigo::Key::Unicode('c'), false, allowed);
    }
    // Cmd+C belongs to a user rule. Deliver the copy directly to the source process.
    let event_source = CGEventSource::new(CGEventSourceStateID::Private)
        .map_err(|()| "Cannot create copy event source")?;
    let key_event = |down| {
        CGEvent::new_keyboard_event(event_source.clone(), KeyCode::ANSI_C, down)
            .map_err(|()| "Cannot create copy key event")
    };
    let events = [key_event(true)?, key_event(false)?];
    if !allowed() {
        return Ok(false);
    }
    for event in events {
        event.set_flags(CGEventFlags::CGEventFlagCommand);
        event.set_string("c");
        event.set_integer_value_field(
            EventField::EVENT_SOURCE_USER_DATA,
            crate::SIMULATED_INPUT_MARKER.into(),
        );
        event.post_to_pid(source.process as i32);
    }
    Ok(true)
}

/// Activate the application that owned focus before the popup opened.
pub fn activate_focus_target(target: FocusTarget) -> Result<(), AppError> {
    unsafe {
        let running_app_class = objc_getClass(c"NSRunningApplication".as_ptr());
        if running_app_class.is_null() {
            return Err("NSRunningApplication class not found".into());
        }

        let running_app_sel =
            sel_registerName(c"runningApplicationWithProcessIdentifier:".as_ptr());
        if running_app_sel.is_null() {
            return Err("NSRunningApplication PID selector not found".into());
        }

        let running_app = objc_call_ptr_i32(running_app_class, running_app_sel, target);
        if running_app.is_null() {
            return Err("Popup source application is no longer running".into());
        }

        let activate_sel = sel_registerName(c"activateWithOptions:".as_ptr());
        if activate_sel.is_null() {
            return Err("NSRunningApplication activation selector not found".into());
        }

        // NSApplicationActivateIgnoringOtherApps
        const ACTIVATE_IGNORING_OTHER_APPS: usize = 1 << 1;
        if !objc_call_bool_usize(running_app, activate_sel, ACTIVATE_IGNORING_OTHER_APPS) {
            return Err("Failed to activate popup source application".into());
        }

        Ok(())
    }
}

/// Check whether the popup source application currently owns focus.
pub fn is_focus_target_active(target: FocusTarget) -> bool {
    get_frontmost_app_pid() == Some(target)
}

/// Check whether the popup source application reports a focused UI element.
///
/// The frontmost application can change before the application restores its key window and
/// first responder, so keyboard input sent immediately after activation may be dropped.
pub fn is_focus_target_ready(target: FocusTarget) -> bool {
    let Ok(element) = get_focused_element() else {
        return false;
    };
    let mut pid = 0;
    let error_code = unsafe { AXUIElementGetPid(element.as_CFTypeRef(), &mut pid) };
    error_code == 0 && pid == target
}

/// Enable AXAPI for special applications (Chrome/Chromium and Electron apps).
/// Uses NSWorkspace to get frontmost app PID, bypassing AXAPI limitations.
/// Each PID is cached for a short duration to avoid redundant processing.
fn enable_axapi_for_special_apps() -> Result<(), AppError> {
    // get frontmost app PID via NSWorkspace
    let pid = get_frontmost_app_pid().ok_or("Failed to get frontmost app PID")?;
    let now = Instant::now();

    // check if this PID was recently processed
    {
        let mut processed = PROCESSED_PIDS.lock()?;
        if processed.is_none() {
            *processed = Some(HashMap::new());
        }

        if let Some(ref map) = *processed {
            if let Some(&last_time) = map.get(&pid) {
                // check if the cache is still valid
                if now.duration_since(last_time).as_secs() < PID_CACHE_EXPIRE_SECS {
                    // recently processed, skip
                    return Ok(());
                }
                // cache expired, continue to reprocess
            }
        }
    }

    // create AXUIElement for the application
    let app_element = get_application_element(pid)?;

    // Chrome/Chromium: set "AXEnhancedUserInterface" to true to enable AXAPI
    let _ = set_element_attribute(&app_element, "AXEnhancedUserInterface", unsafe {
        core_foundation::boolean::kCFBooleanTrue as CFTypeRef
    });
    // Electron Apps: set "AXManualAccessibility" to true to enable AXAPI
    let _ = set_element_attribute(&app_element, "AXManualAccessibility", unsafe {
        core_foundation::boolean::kCFBooleanTrue as CFTypeRef
    });

    // update the timestamp for this PID
    {
        let mut processed = PROCESSED_PIDS.lock()?;
        if let Some(ref mut map) = *processed {
            map.insert(pid, now);
        }
    }

    Ok(())
}

/// Get selected text attribute from given element.
fn get_selected_text(element: &CFType) -> Option<String> {
    // try to get selected text
    if let Ok(selected_text) = get_element_attribute(element, "AXSelectedText") {
        if let Some(text) = selected_text.downcast::<CFString>() {
            return Some(text.to_string());
        }
    }
    None
}

/// Get selected text range from given element.
fn get_selected_range(element: &CFType) -> Result<CFRange, AppError> {
    unsafe {
        // get currently selected text range
        let selected_text_range = get_element_attribute(element, "AXSelectedTextRange")?;

        // extract CFRange from AXValue
        let mut range = CFRange {
            location: 0,
            length: 0,
        };
        let get_range_success = AXValueGetValue(
            selected_text_range.as_CFTypeRef(),
            AX_VALUE_TYPE_CF_RANGE,
            &mut range as *mut _ as _,
        );
        if !get_range_success {
            return Err("Failed to get selection range".into());
        }

        Ok(range)
    }
}

/// Get selected text in currently focused element.
pub fn get_selection(automatic: bool) -> Result<Option<String>, AppError> {
    // get focused element, if failed, try to enable AXAPI for special apps and retry
    let focused_element = match get_focused_element() {
        Ok(element) => element,
        Err(_) => {
            // try to enable AXAPI for special applications
            // inspired by https://github.com/0xfullex/selection-hook
            let _ = enable_axapi_for_special_apps();
            // retry getting focused element
            get_focused_element()?
        }
    };

    // Strategy 1: try to get selected text directly from focused element
    if let Some(text) = get_selected_text(&focused_element) {
        return Ok(Some(text));
    }

    if automatic
        && get_selected_range(&focused_element)
            .is_ok_and(|range| range.location >= 0 && range.length == 0)
    {
        return Ok(Some(String::new()));
    }

    // Strategy 2: if focused element has no selected text, try traversing child elements
    if let Ok(ax_children) = get_element_attribute(&focused_element, "AXChildren") {
        if let Some(children) = ax_children.downcast::<CFArray>() {
            // traverse child element array
            for i in 0..children.len() {
                unsafe {
                    // get raw pointer from array directly
                    if let Some(child_ptr) = children.get(i).map(|item| *item as CFTypeRef) {
                        if !child_ptr.is_null() {
                            // wrap pointer as CFType
                            let child = CFType::wrap_under_get_rule(child_ptr);
                            if let Some(text) = get_selected_text(&child) {
                                if !automatic || !text.is_empty() {
                                    return Ok(Some(text));
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    Ok(None)
}

/// Get the coordinates of the bottom-right corner of the selected text.
pub fn get_cursor_location() -> Result<(i32, i32), AppError> {
    unsafe {
        // get focused element
        let focused_element = get_focused_element()?;

        // get selected text range
        let selected_range = get_selected_range(&focused_element)?;
        if selected_range.length == 0 {
            return Err("No text selected".into());
        }

        // create CFRange for the last character of the selection
        let last_range = CFRange {
            location: selected_range.location + selected_range.length - 1,
            length: 1,
        };

        // create AXValue for the last character range
        let last_range_ptr = AXValueCreate(AX_VALUE_TYPE_CF_RANGE, &last_range as *const _ as _);
        if last_range_ptr.is_null() {
            return Err("Failed to create last character range AXValue".into());
        }
        let last_range_value = CFType::wrap_under_create_rule(last_range_ptr);

        // get bounds for the last character using kAXBoundsForRangeParameterizedAttribute
        let mut bounds_ptr: CFTypeRef = std::ptr::null();
        let error_code = AXUIElementCopyParameterizedAttributeValue(
            focused_element.as_CFTypeRef() as _,
            CFString::new("AXBoundsForRange").as_concrete_TypeRef(),
            last_range_value.as_CFTypeRef(),
            &mut bounds_ptr,
        );
        if error_code != 0 || bounds_ptr.is_null() {
            return Err(
                format!("Failed to get bounds for range, error code: {}", error_code).into(),
            );
        }
        let bounds_value = CFType::wrap_under_create_rule(bounds_ptr);

        // extract CGRect from AXValue
        let mut rect = CGRect {
            origin: CGPoint { x: 0.0, y: 0.0 },
            size: CGSize {
                width: 0.0,
                height: 0.0,
            },
        };
        let get_rect_success = AXValueGetValue(
            bounds_value.as_CFTypeRef(),
            AX_VALUE_TYPE_CG_RECT,
            &mut rect as *mut _ as _,
        );
        if !get_rect_success {
            return Err("Failed to get CGRect from bounds value".into());
        }

        // validate rectangle bounds
        if rect.size.width <= MIN_VALID_WIDTH
            || rect.size.height <= 0.0
            || rect.size.height >= MAX_VALID_HEIGHT
            || rect.origin.x < 0.0
            || rect.origin.y < 0.0
            || rect.origin.x >= MAX_VALID_COORDINATE
            || rect.origin.y >= MAX_VALID_COORDINATE
        {
            return Err("Invalid bounds coordinates".into());
        }

        // calculate bottom-right corner coordinates
        let bottom_right_x = (rect.origin.x + rect.size.width) as i32;
        let bottom_right_y = (rect.origin.y + rect.size.height) as i32;

        Ok((bottom_right_x, bottom_right_y))
    }
}

/// Check if an element has an editable text role.
fn is_editable_element(element: &CFType) -> bool {
    get_element_attribute(element, "AXRole")
        .ok()
        .and_then(|role| role.downcast::<CFString>())
        .is_some_and(|role| {
            let role = role.to_string();
            EDITABLE_AX_ROLES.iter().any(|r| role.contains(r))
        })
}

/// Capture the editable selection that a paste is about to replace.
pub fn get_paste_anchor() -> Result<PasteAnchor, AppError> {
    let focused_element = get_focused_element()?;
    if !is_editable_element(&focused_element) {
        return Err("Focused element is not editable".into());
    }

    let range = get_selected_range(&focused_element)?;
    Ok(PasteAnchor {
        location: range.location,
        length: range.length,
    })
}

/// Select the pasted text once the focused element reports it.
///
/// Asynchronous editors such as Electron apps can apply a paste after the keys are sent.
/// Moving the selection before that would make the paste replace the wrong range, so the
/// selection is left untouched until the caret has moved past the anchor.
pub fn select_pasted_text(anchor: &PasteAnchor, text: &str) -> Result<PasteProgress, AppError> {
    let focused_element = get_focused_element()?;
    let range = get_selected_range(&focused_element)?;
    let Some(pasted) = pasted_range(anchor, range, text.encode_utf16().count()) else {
        return Ok(PasteProgress::Pending);
    };

    // select the range reported by the target so line ending and Unicode normalization still match
    match set_selected_range(&focused_element, pasted) {
        Ok(()) => Ok(PasteProgress::Selected),
        Err(_) => Ok(PasteProgress::Unselectable),
    }
}

/// Return the inserted range once the selection collapses to a caret after the anchor.
fn pasted_range(anchor: &PasteAnchor, current: CFRange, text_len: usize) -> Option<CFRange> {
    if current.length != 0 || current.location <= anchor.location {
        return None;
    }

    // reject impossible offsets such as NSNotFound; a target may expand line endings at most
    let length = current.location - anchor.location;
    let max_length = isize::try_from(text_len.saturating_mul(2)).unwrap_or(isize::MAX);
    (length <= max_length).then_some(CFRange {
        location: anchor.location,
        length,
    })
}

/// Check if current cursor is I-Beam (text cursor).
pub fn is_ibeam_cursor() -> bool {
    unsafe {
        // get NSCursor class
        let ns_cursor_class = objc_getClass(c"NSCursor".as_ptr());
        if ns_cursor_class.is_null() {
            return false;
        }

        // get currentSystemCursor selector
        let current_cursor_sel = sel_registerName(c"currentSystemCursor".as_ptr());
        if current_cursor_sel.is_null() {
            return false;
        }

        // call [NSCursor currentSystemCursor]
        let current_cursor = objc_call_ptr(ns_cursor_class, current_cursor_sel);
        if current_cursor.is_null() {
            return false;
        }

        // get hotSpot selector
        let hot_spot_sel = sel_registerName(c"hotSpot".as_ptr());
        if hot_spot_sel.is_null() {
            return false;
        }

        // call [cursor hotSpot]
        let hot_spot = objc_call_point(current_cursor, hot_spot_sel);

        // check if hotSpot matches known I-Beam cursor hotSpots
        ns_point_equals(hot_spot, NSPoint { x: 4.0, y: 9.0 })
            || ns_point_equals(hot_spot, NSPoint { x: 16.0, y: 16.0 })
            || ns_point_equals(hot_spot, NSPoint { x: 12.0, y: 11.0 })
    }
}

/// Set the selected text range of an element.
fn set_selected_range(element: &CFType, range: CFRange) -> Result<(), AppError> {
    unsafe {
        // create AXValue object
        let range_ptr = AXValueCreate(AX_VALUE_TYPE_CF_RANGE, &range as *const _ as _);
        if range_ptr.is_null() {
            return Err("Failed to create new range AXValue".into());
        }
        let range_value = CFType::wrap_under_create_rule(range_ptr);

        // set new selection range
        set_element_attribute(element, "AXSelectedTextRange", range_value.as_CFTypeRef())
    }
}

/// Get application identifier from an application path.
pub fn get_app_id(app_path: &Path) -> Result<String, AppError> {
    // construct path to Info.plist
    let info_plist_path = app_path.join("Contents").join("Info.plist");
    if !info_plist_path.exists() {
        return Err("Invalid application bundle path".into());
    }

    // read and parse Info.plist
    let plist_value = Value::from_file(&info_plist_path)
        .map_err(|e| format!("Failed to parse Info.plist: {}", e))?;

    // extract CFBundleIdentifier from plist dictionary
    if let Some(dict) = plist_value.as_dictionary() {
        if let Some(cf_bundle_id) = dict.get("CFBundleIdentifier") {
            if let Some(bundle_id) = cf_bundle_id.as_string() {
                if !bundle_id.is_empty() {
                    return Ok(bundle_id.to_string());
                }
            }
        }
    }

    Err("Failed to get application identifier".into())
}

/// Get the Bundle ID of the frontmost application.
pub fn get_frontmost_app_id() -> Option<String> {
    unsafe {
        let frontmost_app = get_frontmost_application()?;

        // get bundleIdentifier selector
        let bundle_id_sel = sel_registerName(c"bundleIdentifier".as_ptr());
        if bundle_id_sel.is_null() {
            return None;
        }

        // call [frontmostApplication bundleIdentifier]
        let bundle_id = objc_call_ptr(frontmost_app, bundle_id_sel);
        if bundle_id.is_null() {
            return None;
        }

        // convert to string
        Some(CFString::wrap_under_get_rule(bundle_id as _).to_string())
    }
}

// Launch Services includes browsers other than the user's default.
#[link(name = "CoreServices", kind = "framework")]
unsafe extern "C" {
    fn LSCopyAllHandlersForURLScheme(scheme: CFStringRef) -> core_foundation::array::CFArrayRef;
}

fn browser_process(pid: i32) -> Option<bool> {
    unsafe {
        let app = objc_call_ptr_i32(
            objc_getClass(c"NSRunningApplication".as_ptr()),
            sel_registerName(c"runningApplicationWithProcessIdentifier:".as_ptr()),
            pid,
        );
        if app.is_null() {
            return None;
        }
        let id = objc_call_ptr(app, sel_registerName(c"bundleIdentifier".as_ptr()));
        if id.is_null() {
            // An unbundled native application is not a Launch Services browser.
            return Some(false);
        }
        let id = CFString::wrap_under_get_rule(id.cast());
        for scheme in ["https", "http"] {
            let handlers =
                LSCopyAllHandlersForURLScheme(CFString::new(scheme).as_concrete_TypeRef());
            if handlers.is_null() {
                return None;
            }
            let handlers = CFArray::<CFString>::wrap_under_create_rule(handlers);
            if handlers.iter().any(|handler| *handler == id) {
                return Some(true);
            }
        }
        Some(false)
    }
}

/// Only the source window's document or its focused web area's URL identifies a page.
/// Text in form fields and links in the document can refer to a different website.
pub(crate) fn automatic_website(source: super::SelectionWindow) -> super::Website {
    let pid = source.process as i32;
    let app = get_application_element(pid).ok();
    let window = app
        .as_ref()
        .and_then(|app| get_element_attribute(app, "AXFocusedWindow").ok())
        .filter(|window| {
            let mut id = 0;
            unsafe {
                _AXUIElementGetWindow(window.as_CFTypeRef(), &mut id) == 0
                    && id as isize == source.window
            }
        });
    let document = window
        .as_ref()
        .and_then(|window| get_element_attribute(window, "AXDocument").ok())
        .and_then(ax_url);
    let missing_document = document.is_none();
    let page = super::Website::browser_document(document);
    if matches!(page, super::Website::BrowserUrl(_)) {
        return page;
    }

    match browser_process(pid) {
        Some(false) => window
            .and_then(|window| find_url_in_element(&window, 0, 10))
            .into(),
        Some(true) if missing_document => {
            let url = app
                .zip(window)
                .and_then(|(app, window)| focused_web_area_url(&app, &window));
            super::Website::browser_document(url)
        }
        _ => super::Website::UnknownBrowserPage,
    }
}

fn focused_web_area_url(app: &CFType, window: &CFType) -> Option<String> {
    let mut element = get_element_attribute(app, "AXFocusedUIElement").ok()?;
    let mut document = None;
    for _ in 0..64 {
        if &element == window {
            return document;
        }
        let role = get_element_attribute(&element, "AXRole")
            .ok()?
            .downcast::<CFString>()?;
        if role == CFString::from_static_string("AXWebArea") {
            document = get_element_attribute(&element, "AXURL")
                .ok()
                .and_then(ax_url);
        }
        element = get_element_attribute(&element, "AXParent").ok()?;
    }
    None
}

fn ax_url(value: CFType) -> Option<String> {
    value
        .downcast::<CFString>()
        .map(|s| s.to_string())
        .or_else(|| {
            value
                .downcast::<core_foundation::url::CFURL>()
                .map(|url| url.get_string().to_string())
        })
}

/// Get the current website URL from the frontmost browser.
pub fn get_frontmost_url() -> Option<String> {
    unsafe {
        // check accessibility permission
        if !AXIsProcessTrusted() {
            return None;
        }

        // get focused window
        let pid = get_frontmost_app_pid()?;
        let app_ptr = AXUIElementCreateApplication(pid);
        if app_ptr.is_null() {
            return None;
        }
        let app = CFType::wrap_under_create_rule(app_ptr);
        let focused_window = get_element_attribute(&app, "AXFocusedWindow").ok()?;

        // Strategy 1: try to get URL from AXDocument attribute (works for most browsers)
        if let Ok(ax_document) = get_element_attribute(&focused_window, "AXDocument") {
            if let Some(document) = ax_document.downcast::<CFString>() {
                let url = document.to_string();
                // validate URL format
                if !url.is_empty() && (url.starts_with("http://") || url.starts_with("https://")) {
                    return Some(url);
                }
            }
        }

        // Strategy 2: recursively search for text fields containing URLs
        find_url_in_element(&focused_window, 0, 10)
    }
}

/// Recursively search for an element containing a URL within an element tree.
/// This is a generic approach that works across different browsers regardless of their UI structure.
fn find_url_in_element(element: &CFType, depth: usize, max_depth: usize) -> Option<String> {
    if depth > max_depth {
        return None;
    }

    unsafe {
        // try to get URL from AXValue attribute of current element
        if let Ok(ax_value) = get_element_attribute(element, "AXValue") {
            if let Some(value) = ax_value.downcast::<CFString>() {
                let url = value.to_string();
                // validate URL format
                if !url.is_empty() && (url.starts_with("http://") || url.starts_with("https://")) {
                    return Some(url);
                }
            }
        }

        // recursively search children elements
        if let Ok(ax_children) = get_element_attribute(element, "AXChildren") {
            if let Some(children) = ax_children.downcast::<CFArray>() {
                for i in 0..children.len() {
                    if let Some(child_ptr) = children.get(i).map(|item| *item as CFTypeRef) {
                        if !child_ptr.is_null() {
                            let child = CFType::wrap_under_get_rule(child_ptr);
                            if let Some(url) = find_url_in_element(&child, depth + 1, max_depth) {
                                return Some(url);
                            }
                        }
                    }
                }
            }
        }

        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_single_floating_or_modal_window_can_own_a_selection() {
        for layer in [0, 3, 8] {
            assert_eq!(
                unambiguous_window([(25, 7), (layer, 9)].into_iter()),
                Some(9)
            );
        }
        assert_eq!(unambiguous_window([(3, 2), (0, 1)].into_iter()), None);
        assert_eq!(unambiguous_window([(25, 7)].into_iter()), None);
    }

    fn range(location: isize, length: isize) -> CFRange {
        CFRange { location, length }
    }

    fn pasted(
        anchor: (isize, isize),
        current: (isize, isize),
        text_len: usize,
    ) -> Option<(isize, isize)> {
        let anchor = PasteAnchor {
            location: anchor.0,
            length: anchor.1,
        };
        pasted_range(&anchor, range(current.0, current.1), text_len)
            .map(|range| (range.location, range.length))
    }

    #[test]
    fn pending_paste_keeps_selection_untouched() {
        // the replaced selection and an unmoved caret both mean the paste has not landed
        assert_eq!(pasted((10, 5), (10, 5), 8), None);
        assert_eq!(pasted((10, 0), (10, 0), 8), None);
    }

    #[test]
    fn landed_paste_selects_reported_range() {
        assert_eq!(pasted((10, 5), (18, 0), 8), Some((10, 8)));
        assert_eq!(pasted((10, 0), (13, 0), 3), Some((10, 3)));
        // a target that normalizes line endings reports fewer units than were pasted
        assert_eq!(pasted((0, 4), (5, 0), 6), Some((0, 5)));
    }

    #[test]
    fn unrelated_selection_changes_are_not_treated_as_paste() {
        assert_eq!(pasted((10, 5), (12, 3), 8), None);
        assert_eq!(pasted((10, 5), (4, 0), 8), None);
        assert_eq!(pasted((10, 5), (10, 0), 8), None);
        // NSNotFound and other impossible offsets
        assert_eq!(pasted((10, 5), (isize::MAX, 0), 8), None);
        assert_eq!(pasted((10, 5), (27, 0), 8), None);
    }
}
