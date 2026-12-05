#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
mod macos_pasteboard;
#[cfg(target_os = "macos")]
pub(crate) use macos_pasteboard::{write_clipboard_text_if, ClipboardSnapshot};
#[cfg(target_os = "windows")]
mod windows;
#[cfg(target_os = "windows")]
mod windows_clipboard;
#[cfg(target_os = "windows")]
pub(crate) use windows_clipboard::{
    init_clipboard_window, write_clipboard_text_if, ClipboardSnapshot,
};

#[cfg(target_os = "macos")]
pub use macos::{
    activate_focus_target, get_app_id, get_cursor_location, get_focus_target, get_frontmost_app_id,
    get_frontmost_url, get_paste_anchor, get_selection, is_focus_target_active,
    is_focus_target_ready, is_ibeam_cursor, is_own_focus_target, select_pasted_text, FocusTarget,
    PasteAnchor,
};
#[cfg(target_os = "windows")]
pub use windows::{
    activate_focus_target, get_app_id, get_cursor_location, get_focus_target, get_frontmost_app_id,
    get_frontmost_url, get_paste_anchor, get_selection, get_text_scale_factor,
    is_focus_target_active, is_focus_target_ready, is_ibeam_cursor, is_own_focus_target,
    select_pasted_text, FocusTarget, PasteAnchor,
};

#[cfg(target_os = "macos")]
pub(crate) use macos::{
    automatic_website, clipboard_revision, copy_modifiers, get_selection_window,
    mouse_press_window, send_automatic_copy, PressedWindow,
};
#[cfg(target_os = "windows")]
pub(crate) use windows::{
    automatic_website, clipboard_revision, copy_modifier_down, copy_modifiers,
    get_selection_window, mouse_press_window, send_automatic_copy, windows_terminal_focused,
    PressedWindow,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SelectionWindow {
    pub process: u32,
    pub window: isize,
}

/// Only an identified browser needs to reject a selection when its active URL is unavailable.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Website {
    BrowserUrl(String),
    UnknownBrowserPage,
    Other(Option<String>),
}

impl Website {
    pub(crate) fn browser_document(url: Option<String>) -> Self {
        url.and_then(|value| tauri::Url::parse(&value).ok())
            .filter(|url| matches!(url.scheme(), "http" | "https") && url.has_host())
            .map_or(Self::UnknownBrowserPage, |url| Self::BrowserUrl(url.into()))
    }
}

impl From<Option<String>> for Website {
    fn from(url: Option<String>) -> Self {
        Self::Other(url)
    }
}

/// Progress of a paste into the focused text element.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PasteProgress {
    /// The element still reports the selection captured before the paste.
    Pending,
    /// The pasted text has been selected.
    Selected,
    /// The paste has landed, but the element rejected the new selection.
    Unselectable,
}
