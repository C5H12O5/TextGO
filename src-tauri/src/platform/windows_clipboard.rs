use crate::error::AppError;
use tauri::Manager;
use windows::core::Owned;
use windows::Win32::Foundation::{
    GetLastError, SetLastError, ERROR_SUCCESS, HANDLE, HGLOBAL, HWND,
};
use windows::Win32::Graphics::Gdi::HGDIOBJ;
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, EnumClipboardFormats, GetClipboardData,
    GetClipboardFormatNameW, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::GMEM_MOVEABLE;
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

pub(crate) struct AutomaticClipboardSnapshot {
    own_window: isize,
    formats: Vec<(u32, CopyHandle)>,
}
// The snapshot exclusively owns unlocked allocations and duplicated GDI objects.
// None is selected into a DC, borrowed from its producer, or used concurrently.
unsafe impl Send for AutomaticClipboardSnapshot {}

impl AutomaticClipboardSnapshot {
    pub(crate) fn capture() -> Option<Self> {
        let app = crate::APP_HANDLE.lock().ok()?.clone()?;
        let own_window = app.get_webview_window("main")?.hwnd().ok()?.0 as isize;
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
                    return None;
                }
                let copy = OleDuplicateData(GetClipboardData(format).ok()?, cf, GMEM_MOVEABLE);
                if copy.is_invalid() {
                    return None;
                }
                let data = if graphic {
                    CopyHandle::Graphic(Owned::new(HGDIOBJ(copy.0)))
                } else {
                    CopyHandle::Memory(Owned::new(HGLOBAL(copy.0)))
                };
                formats.push((format, data));
            }
        }
    }

    pub(crate) fn restore(self, revision: u64) -> Result<(), AppError> {
        let _open = OpenBoard::open(Some(HWND(self.own_window as _))).map_err(|e| e.to_string())?;
        if super::clipboard_revision() == Some(revision) {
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
        }
        Ok(())
    }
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
