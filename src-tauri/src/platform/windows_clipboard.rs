use crate::error::AppError;
use std::sync::OnceLock;
use tauri::Manager;
use windows::core::Owned;
use windows::Win32::Foundation::{
    GetLastError, SetLastError, ERROR_SUCCESS, HANDLE, HGLOBAL, HWND,
};
use windows::Win32::Graphics::Gdi::HGDIOBJ;
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, EnumClipboardFormats, GetClipboardData,
    GetClipboardFormatNameW, GetClipboardOwner, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::{
    OleDuplicateData, CF_BITMAP, CF_DIB, CF_DIBV5, CF_HDROP, CF_LOCALE, CF_OEMTEXT, CF_PALETTE,
    CF_TEXT, CF_UNICODETEXT, CLIPBOARD_FORMAT,
};

struct OpenBoard;
impl OpenBoard {
    fn open(owner: Option<HWND>) -> windows::core::Result<Self> {
        for _ in 0..5 {
            if unsafe { OpenClipboard(owner) }.is_ok() {
                return Ok(Self);
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        unsafe {
            OpenClipboard(owner)?;
        }
        Ok(Self)
    }
}
impl Drop for OpenBoard {
    fn drop(&mut self) {
        let _ = unsafe { CloseClipboard() };
    }
}

enum CopyHandle {
    Memory(Owned<HGLOBAL>),
    Graphic(Owned<HGDIOBJ>),
}

impl CopyHandle {
    fn handle(&self) -> HANDLE {
        match self {
            Self::Memory(memory) => HANDLE(memory.0),
            Self::Graphic(graphic) => HANDLE(graphic.0),
        }
    }
}

pub(crate) struct ClipboardSnapshot {
    own_window: isize,
    formats: Vec<(u32, CopyHandle)>,
}
// The snapshot exclusively owns unlocked allocations and duplicated GDI objects.
// None is selected into a DC, borrowed from its producer, or used concurrently.
unsafe impl Send for ClipboardSnapshot {}

// The main window is hidden on close and lives until exit. Resolve its handle on
// the UI thread before starting the listener, never while holding the clipboard.
static CLIPBOARD_WINDOW: OnceLock<isize> = OnceLock::new();

pub(crate) fn init_clipboard_window(app: &tauri::AppHandle) -> Result<(), AppError> {
    let window = app
        .get_webview_window("main")
        .ok_or("Missing main window")?;
    CLIPBOARD_WINDOW
        .set(window.hwnd()?.0 as isize)
        .map_err(|_| "Clipboard window already initialized".into())
}

fn clipboard_window() -> Result<isize, AppError> {
    CLIPBOARD_WINDOW
        .get()
        .copied()
        .ok_or_else(|| "Clipboard window not initialized".into())
}

impl ClipboardSnapshot {
    pub(crate) fn capture() -> Option<Self> {
        Self::capture_formats(true)
    }

    pub(crate) fn capture_available() -> Result<Self, AppError> {
        Self::capture_formats(false).ok_or_else(|| "Cannot back up clipboard formats".into())
    }

    fn capture_formats(require_all: bool) -> Option<Self> {
        let own_window = clipboard_window().ok()?;
        let _open = OpenBoard::open(None).ok()?;
        let mut formats = Vec::new();
        let mut format = 0;
        unsafe {
            loop {
                SetLastError(ERROR_SUCCESS);
                format = EnumClipboardFormats(format);
                if format == 0 {
                    return (GetLastError() == ERROR_SUCCESS).then_some(Self {
                        own_window,
                        formats,
                    });
                }
                let cf = CLIPBOARD_FORMAT(u16::try_from(format).ok()?);
                let graphic = matches!(cf, CF_BITMAP | CF_PALETTE);
                if !graphic
                    && !supports_memory_format(cf, || {
                        let mut name = [0; 256];
                        let len = GetClipboardFormatNameW(format, &mut name);
                        String::from_utf16_lossy(&name[..len as usize])
                    })
                {
                    if require_all {
                        return None;
                    }
                    continue;
                }
                let copy = GetClipboardData(format)
                    .ok()
                    .map(|data| OleDuplicateData(data, cf, GMEM_MOVEABLE))
                    .filter(|copy| !copy.is_invalid());
                let Some(copy) = copy else {
                    if require_all {
                        return None;
                    }
                    continue;
                };
                let data = if graphic {
                    CopyHandle::Graphic(Owned::new(HGDIOBJ(copy.0)))
                } else {
                    CopyHandle::Memory(Owned::new(HGLOBAL(copy.0)))
                };
                formats.push((format, data));
            }
        }
    }

    pub(crate) fn restore_if(
        self,
        allowed: impl FnOnce() -> bool,
    ) -> Result<Option<u64>, AppError> {
        let owner = HWND(self.own_window as _);
        let open = OpenBoard::open(Some(owner)).map_err(|e| e.to_string())?;
        if !allowed() {
            return Ok(None);
        }
        unsafe {
            EmptyClipboard().map_err(|e| e.to_string())?;
            let mut failure = None;
            for (format, memory) in self.formats {
                match SetClipboardData(format, Some(memory.handle())) {
                    Ok(_) => std::mem::forget(memory), // Ownership passed to the system.
                    Err(error) => {
                        failure.get_or_insert(error);
                    }
                }
            }
            if let Some(error) = failure {
                return Err(error.to_string().into());
            }
        }
        // Closing can synthesize additional text formats. Only take the resulting
        // sequence number if this window still owns the clipboard after that point.
        drop(open);
        let revision = super::clipboard_revision();
        Ok(revision.filter(|_| unsafe { GetClipboardOwner() } == Ok(owner)))
    }
}

pub(crate) fn write_clipboard_text_if(
    text: &str,
    allowed: impl FnOnce() -> bool,
) -> Result<Option<u64>, AppError> {
    let units: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let memory = unsafe {
        let memory = Owned::new(
            GlobalAlloc(GMEM_MOVEABLE, std::mem::size_of_val(&units[..]))
                .map_err(|e| e.to_string())?,
        );
        let data = GlobalLock(*memory).cast::<u16>();
        if data.is_null() {
            return Err("Cannot lock clipboard text".into());
        }
        std::ptr::copy_nonoverlapping(units.as_ptr(), data, units.len());
        let _ = GlobalUnlock(*memory);
        memory
    };
    ClipboardSnapshot {
        own_window: clipboard_window()?,
        formats: vec![(u32::from(CF_UNICODETEXT.0), CopyHandle::Memory(memory))],
    }
    .restore_if(allowed)
}

// A private handle or an owner-display object cannot be restored as a byte buffer.
fn supports_memory_format(
    format: CLIPBOARD_FORMAT,
    registered_name: impl FnOnce() -> String,
) -> bool {
    matches!(
        format,
        CF_TEXT | CF_OEMTEXT | CF_UNICODETEXT | CF_LOCALE | CF_HDROP | CF_DIB | CF_DIBV5
    ) || (format.0 >= 0xc000
        && matches!(
            registered_name().as_str(),
            "HTML Format"
                | "Rich Text Format"
                | "PNG"
                | "Chromium Web Custom MIME Data Format"
                | "MSDEVLineSelect"
                | "VisualStudioEditorOperationsLineCutCopyClipboardTag"
        ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Ole::{CF_OWNERDISPLAY, CF_PRIVATEFIRST};

    #[test]
    fn only_self_contained_formats_are_duplicated_as_memory() {
        assert!(supports_memory_format(CF_UNICODETEXT, || unreachable!()));
        for format in [CF_OWNERDISPLAY, CF_PRIVATEFIRST, CF_BITMAP] {
            assert!(!supports_memory_format(format, || unreachable!()));
        }
        let registered = CLIPBOARD_FORMAT(0xc017);
        assert!(supports_memory_format(registered, || {
            "Chromium Web Custom MIME Data Format".into()
        }));
        assert!(!supports_memory_format(registered, || {
            "unknown application object".into()
        }));
    }
}
