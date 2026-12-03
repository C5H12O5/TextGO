use crate::error::AppError;
#[cfg(target_os = "macos")]
use core_foundation::{
    base::TCFType,
    boolean::CFBoolean,
    dictionary::{CFDictionary, CFDictionaryRef},
    string::{CFString, CFStringRef},
};

#[cfg(target_os = "macos")]
#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    unsafe fn AXIsProcessTrusted() -> bool;
    unsafe fn AXIsProcessTrustedWithOptions(options: CFDictionaryRef) -> bool;
    static kAXTrustedCheckOptionPrompt: CFStringRef;
}

#[cfg(target_os = "macos")]
#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    unsafe fn CGPreflightScreenCaptureAccess() -> bool;
    unsafe fn CGRequestScreenCaptureAccess() -> bool;
}

/// Open a page of the Privacy & Security settings.
#[cfg(target_os = "macos")]
fn open_privacy_settings(anchor: &str) -> Result<(), AppError> {
    std::process::Command::new("open")
        .arg(format!(
            "x-apple.systempreferences:com.apple.preference.security?{}",
            anchor
        ))
        .spawn()
        .map_err(|e| format!("Failed to open privacy settings: {}", e))?;
    Ok(())
}

/// Request accessibility permission using the native macOS system prompt.
#[cfg(target_os = "macos")]
pub fn request_accessibility_prompt() -> bool {
    unsafe {
        let key = CFString::wrap_under_get_rule(kAXTrustedCheckOptionPrompt);
        let value = CFBoolean::true_value();
        let options = CFDictionary::from_CFType_pairs(&[(key, value)]);
        AXIsProcessTrustedWithOptions(options.as_concrete_TypeRef())
    }
}

/// Check if the application has accessibility permissions.
#[tauri::command]
pub fn check_accessibility() -> bool {
    #[cfg(target_os = "macos")]
    {
        unsafe { AXIsProcessTrusted() }
    }

    #[cfg(not(target_os = "macos"))]
    {
        // always return true on non-macOS platforms
        true
    }
}

/// Open accessibility settings page.
#[tauri::command]
pub fn open_accessibility() -> Result<(), AppError> {
    #[cfg(target_os = "macos")]
    {
        open_privacy_settings("Privacy_Accessibility")
    }

    #[cfg(not(target_os = "macos"))]
    {
        Err("Accessibility settings are only available on macOS".into())
    }
}

/// Check whether TextGO may capture other applications' windows.
///
/// macOS keeps the answer for the life of the process, so access granted in System Settings
/// only takes effect after TextGO restarts.
#[cfg(target_os = "macos")]
pub fn has_screen_recording_access() -> bool {
    unsafe { CGPreflightScreenCaptureAccess() }
}

/// Show the system screen recording prompt, which also lists TextGO in System Settings.
///
/// macOS shows the prompt only once; later calls return without asking.
#[cfg(target_os = "macos")]
pub fn request_screen_recording_access() {
    unsafe {
        CGRequestScreenCaptureAccess();
    }
}

/// Check if the application may capture the screen for screenshot OCR.
#[tauri::command]
pub fn check_screen_recording() -> bool {
    #[cfg(target_os = "macos")]
    {
        has_screen_recording_access()
    }

    #[cfg(not(target_os = "macos"))]
    {
        // screen capture needs no permission on other platforms
        true
    }
}

/// Ask for screen recording permission and open its settings page.
#[tauri::command]
pub fn open_screen_recording() -> Result<(), AppError> {
    #[cfg(target_os = "macos")]
    {
        // make sure TextGO is listed on the page, where the user turns access on
        request_screen_recording_access();
        open_privacy_settings("Privacy_ScreenCapture")
    }

    #[cfg(not(target_os = "macos"))]
    {
        Err("Screen recording settings are only available on macOS".into())
    }
}
