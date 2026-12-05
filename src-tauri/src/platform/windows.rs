use super::PasteProgress;
use crate::error::AppError;
use std::fs;
use std::path::Path;
use windows::core::{Interface, Owned, PWSTR};
use windows::Win32::Foundation::{HWND, MAX_PATH};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationLegacyIAccessiblePattern,
    IUIAutomationTextPattern, IUIAutomationTextRange, IUIAutomationValuePattern,
    TextPatternRangeEndpoint_End, TextPatternRangeEndpoint_Start, TextUnit_Character,
    TreeScope_Descendants, UIA_ControlTypePropertyId, UIA_DocumentControlTypeId,
    UIA_EditControlTypeId, UIA_LegacyIAccessiblePatternId, UIA_TextPatternId, UIA_ValuePatternId,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorInfo, GetForegroundWindow, GetGUIThreadInfo, GetWindowThreadProcessId, LoadCursorW,
    SetForegroundWindow, CURSORINFO, CURSOR_SHOWING, GUITHREADINFO, IDC_IBEAM,
};
use windows::UI::ViewManagement::UISettings;

/// Native identifier for the window that owned focus before the popup opened.
pub type FocusTarget = isize;

/// Selection state of the focused text element captured immediately before a paste.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PasteAnchor {
    collapsed: bool,
}

/// Get the Windows accessibility text scale applied by WebView2.
pub fn get_text_scale_factor() -> f64 {
    UISettings::new()
        .and_then(|settings| settings.TextScaleFactor())
        .ok()
        .filter(|scale| scale.is_finite() && *scale > 0.0)
        .unwrap_or(1.0)
}

// bounds validation constants
const MIN_VALID_WIDTH: f64 = 1.0;
const MAX_VALID_HEIGHT: f64 = 100.0;
const MAX_VALID_COORDINATE: f64 = 10000.0;

// editable legacy control roles
const ROLE_SYSTEM_TEXT: u32 = 42;
const ROLE_SYSTEM_COMBOBOX: u32 = 46;

// import SafeArray functions from oleaut32.dll
#[link(name = "oleaut32")]
unsafe extern "system" {
    unsafe fn SafeArrayAccessData(
        psa: *mut std::ffi::c_void,
        ppv_data: *mut *mut std::ffi::c_void,
    ) -> i32;

    unsafe fn SafeArrayUnaccessData(psa: *mut std::ffi::c_void) -> i32;

    unsafe fn SafeArrayGetLBound(
        psa: *mut std::ffi::c_void,
        n_dim: u32,
        pl_lbound: *mut i32,
    ) -> i32;

    unsafe fn SafeArrayGetUBound(
        psa: *mut std::ffi::c_void,
        n_dim: u32,
        pl_ubound: *mut i32,
    ) -> i32;
}

/// COM resource guard.
struct ComGuard {
    initialized: bool,
}

/// Capture the window that currently owns focus.
pub fn get_focus_target() -> Option<FocusTarget> {
    unsafe {
        let window = GetForegroundWindow();
        (!window.is_invalid()).then_some(window.0 as isize)
    }
}

/// Check whether a focus target is one of TextGO's own windows.
pub fn is_own_focus_target(target: FocusTarget) -> bool {
    let mut process_id = 0u32;
    unsafe {
        GetWindowThreadProcessId(HWND(target as *mut _), Some(&mut process_id));
    }
    process_id == std::process::id()
}

pub(crate) struct PressedWindow(isize);

impl PressedWindow {
    pub(crate) fn id(self) -> Option<isize> {
        Some(self.0)
    }
}

pub(crate) fn mouse_press_window() -> Option<PressedWindow> {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetAncestor, GetCursorPos, WindowFromPoint, GA_ROOT,
    };

    unsafe {
        let mut pos = POINT::default();
        GetCursorPos(&mut pos).ok()?;
        let window = GetAncestor(WindowFromPoint(pos), GA_ROOT);
        (!window.is_invalid()).then_some(PressedWindow(window.0 as isize))
    }
}

pub(crate) fn get_selection_window() -> Option<super::SelectionWindow> {
    let window = get_focus_target()?;
    let mut process = 0;
    let thread = unsafe { GetWindowThreadProcessId(HWND(window as *mut _), Some(&mut process)) };
    (thread != 0).then_some(super::SelectionWindow { process, window })
}

#[link(name = "user32")]
unsafe extern "system" {
    fn GetClipboardSequenceNumber() -> u32;
}

pub(crate) fn clipboard_revision() -> Option<u64> {
    let revision = unsafe { GetClipboardSequenceNumber() };
    (revision != 0).then_some(u64::from(revision))
}

pub(crate) fn copy_modifiers() -> tauri_plugin_global_shortcut::Modifiers {
    use tauri_plugin_global_shortcut::Modifiers;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, VIRTUAL_KEY, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
    };

    let down = |key: VIRTUAL_KEY| unsafe { GetAsyncKeyState(i32::from(key.0)) < 0 };
    let mut modifiers = Modifiers::empty();
    modifiers.set(Modifiers::CONTROL, down(VK_CONTROL));
    modifiers.set(Modifiers::SHIFT, down(VK_SHIFT));
    modifiers.set(Modifiers::ALT, down(VK_MENU));
    modifiers.set(Modifiers::SUPER, down(VK_LWIN) || down(VK_RWIN));
    modifiers
}

pub(crate) fn copy_modifier_down() -> bool {
    !copy_modifiers().is_empty()
}

fn window_class(source: super::SelectionWindow) -> String {
    use windows::Win32::UI::WindowsAndMessaging::GetClassNameW;
    let mut class = [0u16; 128];
    let size = unsafe { GetClassNameW(HWND(source.window as *mut _), &mut class) };
    String::from_utf16_lossy(&class[..size as usize])
}

pub(crate) fn windows_terminal_focused() -> bool {
    get_selection_window()
        .is_some_and(|window| window_class(window) == "CASCADIA_HOSTING_WINDOW_CLASS")
}

fn is_terminal_window(source: super::SelectionWindow) -> bool {
    matches!(
        window_class(source).as_str(),
        "ConsoleWindowClass" | "CASCADIA_HOSTING_WINDOW_CLASS" | "VirtualConsoleClass" | "mintty"
    )
}

pub(crate) fn send_automatic_copy(
    source: super::SelectionWindow,
    allowed: impl FnOnce() -> bool,
) -> Result<bool, AppError> {
    use crate::commands::{available_windows_copy_chord, send_copy_chord, windows_copy_key};
    use tauri_plugin_global_shortcut::{Code, Modifiers, Shortcut};
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_COPY};

    let terminal = is_terminal_window(source);
    let chord = {
        let registered = crate::REGISTERED_SHORTCUTS.lock()?;
        available_windows_copy_chord(
            crate::USE_CTRL_C.load(std::sync::atomic::Ordering::Relaxed),
            copy_modifier_down(),
            |ctrl_c| {
                if ctrl_c && terminal {
                    return true;
                }
                let key = if ctrl_c { Code::KeyC } else { Code::Insert };
                registered.contains_key(&Shortcut::new(Some(Modifiers::CONTROL), key).id)
            },
        )
    };
    if let Some(ctrl_c) = chord {
        return send_copy_chord(windows_copy_key(ctrl_c), false, || {
            allowed() && !copy_modifier_down()
        });
    }
    // A held modifier or a registered chord can redirect a key event. WM_COPY targets only the control.
    unsafe {
        let window = HWND(source.window as *mut _);
        let thread = GetWindowThreadProcessId(window, None);
        let mut info = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        if thread == 0
            || GetGUIThreadInfo(thread, &mut info).is_err()
            || info.hwndActive != window
            || info.hwndFocus.is_invalid()
            || !allowed()
        {
            return Ok(false);
        }
        PostMessageW(Some(info.hwndFocus), WM_COPY, WPARAM(0), LPARAM(0))
            .map_err(|error| error.to_string())?;
    }
    Ok(true)
}

/// Activate the window that owned focus before the popup opened.
pub fn activate_focus_target(target: FocusTarget) -> Result<(), AppError> {
    unsafe {
        let window = HWND(target as *mut _);
        if window.is_invalid() || !SetForegroundWindow(window).as_bool() {
            return Err("Failed to activate popup source window".into());
        }
        Ok(())
    }
}

/// Check whether the popup source window currently owns focus.
pub fn is_focus_target_active(target: FocusTarget) -> bool {
    unsafe { GetForegroundWindow().0 as isize == target }
}

/// Check whether the popup source window's thread has processed its activation.
///
/// The foreground window changes before the target thread handles activation and restores
/// keyboard focus, so keyboard input sent immediately after activation may be dropped.
pub fn is_focus_target_ready(target: FocusTarget) -> bool {
    unsafe {
        let window = HWND(target as *mut _);
        let thread_id = GetWindowThreadProcessId(window, None);
        if thread_id == 0 {
            return false;
        }

        let mut info = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        GetGUIThreadInfo(thread_id, &mut info).is_ok()
            && info.hwndActive == window
            && !info.hwndFocus.is_invalid()
    }
}

impl ComGuard {
    /// Initialize COM environment.
    fn new() -> Result<Self, AppError> {
        unsafe {
            let result = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            if result.is_ok() {
                // successfully initialized, need to release on drop
                Ok(ComGuard { initialized: true })
            } else if result == windows::Win32::Foundation::RPC_E_CHANGED_MODE {
                // COM already initialized by other code, no need to release
                Ok(ComGuard { initialized: false })
            } else {
                // other errors
                Err("Failed to initialize COM".into())
            }
        }
    }
}

impl Drop for ComGuard {
    /// Release COM resources.
    fn drop(&mut self) {
        if self.initialized {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

/// Get currently focused UI element.
fn get_focused_element() -> Result<IUIAutomationElement, AppError> {
    unsafe {
        // create UI Automation instance
        let automation: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_ALL)
            .map_err(|e| format!("Failed to create UI Automation instance: {}", e))?;

        // get focused element
        automation
            .GetFocusedElement()
            .map_err(|e| format!("Failed to get focused element: {}", e).into())
    }
}

/// Get first selected text range from given element.
fn first_selection(
    element: &IUIAutomationElement,
) -> Result<Option<IUIAutomationTextRange>, AppError> {
    unsafe {
        // get text pattern from element
        let text_pattern: IUIAutomationTextPattern = element
            .GetCurrentPattern(UIA_TextPatternId)
            .and_then(|p| p.cast())
            .map_err(|_| "Failed to get text pattern")?;

        // get currently selected text ranges
        let text_ranges = text_pattern
            .GetSelection()
            .map_err(|_| "Failed to get text selection")?;

        if text_ranges
            .Length()
            .map_err(|_| "Cannot read selection range count")?
            == 0
        {
            use windows::Win32::UI::Accessibility::SupportedTextSelection_None;
            if text_pattern
                .SupportedTextSelection()
                .map_err(|_| "Cannot determine selection support")?
                == SupportedTextSelection_None
            {
                return Err("Control does not support selection".into());
            }
            return Ok(None);
        }

        // get first selection range
        text_ranges
            .GetElement(0)
            .map(Some)
            .map_err(|_| "Failed to get first selection range".into())
    }
}

fn get_selected_range(element: &IUIAutomationElement) -> Result<IUIAutomationTextRange, AppError> {
    first_selection(element)?.ok_or_else(|| "No text selection found".into())
}

/// Get selected text in currently focused element.
pub fn get_selection(_automatic: bool) -> Result<Option<String>, AppError> {
    unsafe {
        // initialize COM
        let _com = ComGuard::new()?;

        // get focused element
        let focused_element = get_focused_element()?;

        // get first selected text range
        let Some(text_range) = first_selection(&focused_element)? else {
            return Ok(Some(String::new()));
        };

        // extract text from range
        let text = text_range
            .GetText(-1)
            .map_err(|_| "Failed to get text from selection")?;

        Ok(Some(text.to_string()))
    }
}

/// Get the coordinates of the bottom-right corner of the selected text.
pub fn get_cursor_location() -> Result<(i32, i32), AppError> {
    unsafe {
        // initialize COM
        let _com = ComGuard::new()?;

        // get focused element
        let focused_element = get_focused_element()?;

        // get first selected text range
        let text_range = get_selected_range(&focused_element)?;

        // get bounding rectangles for the text range
        let rect_array = text_range
            .GetBoundingRectangles()
            .map_err(|_| "Failed to get bounding rectangles")?;

        // access the SafeArray data
        let mut rect_ptr: *mut f64 = std::ptr::null_mut();
        let hr = SafeArrayAccessData(rect_array as *mut _, &mut rect_ptr as *mut _ as *mut _);
        if hr != 0 {
            return Err("Failed to access SafeArray data".into());
        }

        // get array bounds
        let mut lower_bound: i32 = 0;
        let mut upper_bound: i32 = 0;
        let hr = SafeArrayGetLBound(rect_array as *mut _, 1, &mut lower_bound);
        if hr != 0 {
            SafeArrayUnaccessData(rect_array as *mut _);
            return Err("Failed to get lower bound".into());
        }
        let hr = SafeArrayGetUBound(rect_array as *mut _, 1, &mut upper_bound);
        if hr != 0 {
            SafeArrayUnaccessData(rect_array as *mut _);
            return Err("Failed to get upper bound".into());
        }

        let rect_count = ((upper_bound - lower_bound + 1) / 4) as usize;
        if rect_count == 0 {
            SafeArrayUnaccessData(rect_array as *mut _);
            return Err("No bounding rectangles found".into());
        }

        // find last valid rectangle and calculate coordinates
        let mut result = Err("No valid rectangle found".into());
        for i in (0..rect_count).rev() {
            let rect_index = i * 4;
            let left = *rect_ptr.add(rect_index);
            let top = *rect_ptr.add(rect_index + 1);
            let width = *rect_ptr.add(rect_index + 2);
            let height = *rect_ptr.add(rect_index + 3);

            // validate rectangle bounds
            if width > MIN_VALID_WIDTH
                && height > 0.0
                && height < MAX_VALID_HEIGHT
                && left >= 0.0
                && top >= 0.0
                && left < MAX_VALID_COORDINATE
                && top < MAX_VALID_COORDINATE
            {
                // calculate bottom-right corner coordinates
                let bottom_right_x = (left + width) as i32;
                let bottom_right_y = (top + height) as i32;
                result = Ok((bottom_right_x, bottom_right_y));
                break;
            }
        }

        // unaccess the SafeArray data
        SafeArrayUnaccessData(rect_array as *mut _);

        result
    }
}

/// Check if an element is an editable text control.
fn is_editable_element(element: &IUIAutomationElement) -> bool {
    unsafe {
        // Strategy 1: check if control type is editable
        if let Ok(control_type) = element.CurrentControlType() {
            let is_edit_control = control_type.0 == UIA_EditControlTypeId.0;
            let is_document_control = control_type.0 == UIA_DocumentControlTypeId.0;
            if is_edit_control || is_document_control {
                return true;
            }
        }

        // Strategy 2: check if value pattern is not read-only
        if let Ok(is_readonly) = element
            .GetCurrentPattern(UIA_ValuePatternId)
            .and_then(|p| p.cast::<IUIAutomationValuePattern>())
            .and_then(|vp| vp.CurrentIsReadOnly())
        {
            if !is_readonly.as_bool() {
                return true;
            }
        }

        // Strategy 3: check if legacy control role is editable
        if let Ok(role) = element
            .GetCurrentPattern(UIA_LegacyIAccessiblePatternId)
            .and_then(|p| p.cast::<IUIAutomationLegacyIAccessiblePattern>())
            .and_then(|lp| lp.CurrentRole())
        {
            if role == ROLE_SYSTEM_TEXT || role == ROLE_SYSTEM_COMBOBOX {
                return true;
            }
        }

        false
    }
}

/// Check whether a text range is a caret without selected text.
fn is_degenerate_range(range: &IUIAutomationTextRange) -> Result<bool, AppError> {
    unsafe {
        let distance = range
            .CompareEndpoints(
                TextPatternRangeEndpoint_Start,
                range,
                TextPatternRangeEndpoint_End,
            )
            .map_err(|_| "Failed to compare text range endpoints")?;
        Ok(distance == 0)
    }
}

/// Normalize line endings before comparing pasted text with the target's contents.
fn normalize_line_endings(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// Capture the editable selection that a paste is about to replace.
pub fn get_paste_anchor() -> Result<PasteAnchor, AppError> {
    // initialize COM
    let _com = ComGuard::new()?;

    // get focused element
    let focused_element = get_focused_element()?;
    if !is_editable_element(&focused_element) {
        return Err("Focused element is not editable".into());
    }

    // get first selected text range
    let text_range = get_selected_range(&focused_element)?;
    Ok(PasteAnchor {
        collapsed: is_degenerate_range(&text_range)?,
    })
}

/// Select the pasted text once the focused element reports it.
///
/// Moving the selection before the target applies the paste would make the paste replace the
/// wrong range, so the selection is left untouched until the paste has been confirmed.
pub fn select_pasted_text(anchor: &PasteAnchor, text: &str) -> Result<PasteProgress, AppError> {
    unsafe {
        // initialize COM
        let _com = ComGuard::new()?;

        // get focused element
        let focused_element = get_focused_element()?;

        // the paste replaces any selection with a caret after the inserted text
        let caret = get_selected_range(&focused_element)?;
        if !is_degenerate_range(&caret)? {
            return Ok(PasteProgress::Pending);
        }

        // extend the caret backward over the inserted text
        let chars = i32::try_from(text.chars().count()).unwrap_or(i32::MAX);
        let inserted = caret.Clone().map_err(|_| "Failed to clone text range")?;
        if inserted
            .MoveEndpointByUnit(TextPatternRangeEndpoint_Start, TextUnit_Character, -chars)
            .is_err()
        {
            return Ok(if anchor.collapsed {
                PasteProgress::Pending
            } else {
                PasteProgress::Unselectable
            });
        }

        // a caret insertion leaves the caret collapsed, so confirm it by the text before the caret
        if anchor.collapsed {
            let Ok(before_caret) = inserted.GetText(-1) else {
                return Ok(PasteProgress::Pending);
            };
            if normalize_line_endings(&before_caret.to_string()) != normalize_line_endings(text) {
                return Ok(PasteProgress::Pending);
            }
        }

        // select new range
        if inserted.Select().is_err() {
            return Ok(PasteProgress::Unselectable);
        }
        Ok(PasteProgress::Selected)
    }
}

/// Check if current cursor is I-Beam (text cursor).
pub fn is_ibeam_cursor() -> bool {
    unsafe {
        let mut cursor_info = CURSORINFO {
            cbSize: std::mem::size_of::<CURSORINFO>() as u32,
            flags: Default::default(),
            hCursor: Default::default(),
            ptScreenPos: Default::default(),
        };

        // get current cursor information
        if GetCursorInfo(&mut cursor_info).is_err() {
            return false;
        }

        // check if cursor is showing
        if cursor_info.flags != CURSOR_SHOWING {
            return false;
        }

        // load the system I-Beam cursor to get its handle
        let Ok(ibeam_cursor) = LoadCursorW(None, IDC_IBEAM) else {
            return false;
        };

        // compare cursor handles
        cursor_info.hCursor == ibeam_cursor
    }
}

/// Get application identifier from an application path.
pub fn get_app_id(app_path: &Path) -> Result<String, AppError> {
    // canonicalize the application path
    if let Ok(canonical_path) = fs::canonicalize(app_path) {
        if let Some(normalized_path) = canonical_path.to_str() {
            // remove the "\\?\" prefix that Windows adds for long paths
            return Ok(normalized_path.trim_start_matches(r"\\?\").to_string());
        }
    }

    Err("Failed to get application identifier".into())
}

/// Get the executable path of the frontmost application.
pub fn get_frontmost_app_id() -> Option<String> {
    unsafe {
        // get foreground window
        let hwnd = GetForegroundWindow();
        if hwnd.is_invalid() {
            return None;
        }

        // get process ID
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 {
            return None;
        }

        process_path(pid)
    }
}

fn process_path(pid: u32) -> Option<String> {
    unsafe {
        // open process with query information permission
        let process_handle =
            Owned::new(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?);

        // get process executable path
        let mut buffer = vec![0u16; MAX_PATH as usize];
        let mut size = buffer.len() as u32;
        let result = QueryFullProcessImageNameW(
            *process_handle,
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut size,
        );
        if result.is_err() || size == 0 {
            return None;
        }

        // convert to string
        String::from_utf16(&buffer[..size as usize]).ok()
    }
}

/// Registered Internet clients can use arbitrary executable names. Also recognize
/// common portable browser executables, which may have no registry entries.
fn browser_executable(path: &str) -> Option<bool> {
    use winreg::{
        enums::{
            HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY, KEY_WOW64_64KEY,
        },
        RegKey,
    };
    let name = Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    if [
        "chrome.exe",
        "chromium.exe",
        "msedge.exe",
        "firefox.exe",
        "brave.exe",
        "vivaldi.exe",
        "opera.exe",
        "arc.exe",
        "zen.exe",
        "librewolf.exe",
        "waterfox.exe",
        "iexplore.exe",
    ]
    .iter()
    .any(|browser| name.eq_ignore_ascii_case(browser))
    {
        return Some(true);
    }
    for hive in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        for view in [KEY_WOW64_64KEY, KEY_WOW64_32KEY] {
            let clients = match RegKey::predef(hive)
                .open_subkey_with_flags(r"SOFTWARE\Clients\StartMenuInternet", KEY_READ | view)
            {
                Ok(clients) => clients,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(_) => return None,
            };
            for client in clients.enum_keys() {
                let client = client.ok()?;
                let command = clients
                    .open_subkey(format!(r"{client}\shell\open\command"))
                    .and_then(|key| key.get_value::<String, _>(""));
                match command {
                    Ok(command) if launches_executable(&command, path) => return Some(true),
                    Ok(_) => (),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
                    Err(_) => return None,
                }
            }
        }
    }
    Some(false)
}

fn launches_executable(command: &str, path: &str) -> bool {
    let command = command.trim_start();
    if let Some(quoted) = command.strip_prefix('"') {
        return quoted
            .split_once('"')
            .is_some_and(|(exe, _)| exe.eq_ignore_ascii_case(path));
    }
    command
        .get(..path.len())
        .is_some_and(|exe| exe.eq_ignore_ascii_case(path))
        && command
            .get(path.len()..)
            .is_some_and(|args| args.is_empty() || args.starts_with(char::is_whitespace))
}

pub(crate) fn automatic_website(source: super::SelectionWindow) -> super::Website {
    let Some(path) = process_path(source.process) else {
        return super::Website::UnknownBrowserPage;
    };
    match browser_executable(&path) {
        Some(true) => (),
        Some(false) => return get_frontmost_url().into(),
        None => return super::Website::UnknownBrowserPage,
    }

    let document = || -> Option<String> {
        let _com = ComGuard::new().ok()?;
        unsafe {
            let automation: IUIAutomation =
                CoCreateInstance(&CUIAutomation, None, CLSCTX_ALL).ok()?;
            let root = automation
                .ElementFromHandle(HWND(source.window as *mut _))
                .ok()?;
            let walker = automation.ControlViewWalker().ok()?;
            let mut element = automation.GetFocusedElement().ok()?;
            let mut url = None;
            for _ in 0..64 {
                if element.CurrentControlType().ok()? == UIA_DocumentControlTypeId {
                    // Pick the outer page document, even when focus is in an iframe.
                    url = element
                        .GetCurrentPattern(UIA_ValuePatternId)
                        .ok()
                        .and_then(|p| p.cast::<IUIAutomationValuePattern>().ok())
                        .and_then(|p| p.CurrentValue().ok())
                        .map(|v| v.to_string());
                }
                if automation.CompareElements(&element, &root).ok()?.as_bool() {
                    return url;
                }
                element = walker.GetParentElement(&element).ok()?;
            }
        }
        None
    };
    super::Website::browser_document(document())
}

/// Get the current website URL from the frontmost browser.
pub fn get_frontmost_url() -> Option<String> {
    unsafe {
        // initialize COM
        let _com = ComGuard::new().ok()?;

        // get foreground window
        let hwnd = GetForegroundWindow();
        if hwnd.is_invalid() {
            return None;
        }

        // create UI Automation instance
        let automation: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_ALL).ok()?;

        // get root UI element from window handle
        let element = automation.ElementFromHandle(hwnd).ok()?;

        // Strategy 1: try to find first edit control
        if let Some(url) = find_url_in_element(&element, &automation, UIA_EditControlTypeId.0) {
            return Some(url);
        }

        // Strategy 2: try to find first document control
        if let Some(url) = find_url_in_element(&element, &automation, UIA_DocumentControlTypeId.0) {
            return Some(url);
        }

        None
    }
}

/// Try to extract URL from element with specified control type.
unsafe fn find_url_in_element(
    root_element: &IUIAutomationElement,
    automation: &IUIAutomation,
    control_type_id: i32,
) -> Option<String> {
    // create property condition for specified control type
    let condition = automation
        .CreatePropertyCondition(UIA_ControlTypePropertyId, &control_type_id.into())
        .ok()?;

    // find element with specified control type
    let element = root_element
        .FindFirst(TreeScope_Descendants, &condition)
        .ok()?;

    // get value pattern from element
    let value_pattern = element
        .GetCurrentPattern(UIA_ValuePatternId)
        .and_then(|p| p.cast::<IUIAutomationValuePattern>())
        .ok()?;

    // extract value
    let value = value_pattern.CurrentValue().ok()?;

    // validate URL format
    let url = value.to_string();
    if !url.is_empty() && (url.starts_with("http://") || url.starts_with("https://")) {
        Some(url)
    } else {
        None
    }
}
