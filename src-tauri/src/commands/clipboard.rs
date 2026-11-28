use crate::error::AppError;
use crate::{CLIPBOARD, COPY_ON_SELECT};
use clipboard_rs::{Clipboard, ClipboardContext, ContentFormat};
use serde::{Deserialize, Serialize};
use std::sync::atomic::Ordering;
use std::sync::Mutex;
use std::time::{Duration, Instant};

struct CopyState {
    epoch: CopyEpoch,
    setting_version: u32,
    clipboard_version: u64,
    recent_selection: Option<(String, Instant)>,
}

static COPY_STATE: Mutex<CopyState> = Mutex::new(CopyState {
    epoch: CopyEpoch(0),
    setting_version: 0,
    clipboard_version: 0,
    recent_selection: None,
});

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CopyEpoch(u32);

impl CopyEpoch {
    pub(crate) fn current() -> Self {
        COPY_STATE.lock().unwrap_or_else(|e| e.into_inner()).epoch
    }
}

/// Automatic copies yield to manual copy. Ordinary selection reads only stop on a settings change.
#[derive(Clone, Copy)]
pub(crate) enum CopyGuard {
    UntilManualCopy(CopyEpoch),
    UntilSettingChange(u32),
}

impl CopyGuard {
    pub(crate) fn for_selection(epoch: Option<CopyEpoch>) -> Self {
        let state = COPY_STATE.lock().unwrap_or_else(|e| e.into_inner());
        if COPY_ON_SELECT.load(Ordering::Relaxed) {
            Self::UntilManualCopy(epoch.unwrap_or(state.epoch))
        } else {
            Self::UntilSettingChange(state.setting_version)
        }
    }

    fn matches(self, state: &CopyState) -> bool {
        match self {
            Self::UntilManualCopy(epoch) => epoch == state.epoch,
            Self::UntilSettingChange(version) => version == state.setting_version,
        }
    }

    pub(crate) fn is_current(self) -> bool {
        self.matches(&COPY_STATE.lock().unwrap_or_else(|e| e.into_inner()))
    }

    pub(crate) fn cache_selection(self, text: Option<&str>) {
        if let Self::UntilSettingChange(_) = self {
            let mut state = COPY_STATE.lock().unwrap_or_else(|e| e.into_inner());
            if self.matches(&state) {
                state.recent_selection = text.map(|text| (text.to_owned(), Instant::now()));
            }
        }
    }

    pub(crate) fn update_clipboard(
        self,
        update: impl FnOnce(&ClipboardContext) -> Result<(), AppError> + Send + 'static,
    ) -> Result<bool, AppError> {
        with_copy_state(move |state, clipboard| {
            if !self.matches(state) {
                return Ok(false);
            }
            state.clipboard_changed();
            update(clipboard)?;
            Ok(true)
        })
    }
}

pub(crate) fn change_copy_on_select(enabled: bool) -> bool {
    let mut state = COPY_STATE.lock().unwrap_or_else(|e| e.into_inner());
    if COPY_ON_SELECT.swap(enabled, Ordering::Relaxed) == enabled {
        return false;
    }
    state.setting_changed();
    true
}

impl CopyState {
    fn clipboard_changed(&mut self) -> u64 {
        self.clipboard_version = self.clipboard_version.wrapping_add(1);
        self.clipboard_version
    }

    fn setting_changed(&mut self) {
        self.setting_version = self.setting_version.wrapping_add(1);
        self.epoch.0 = self.epoch.0.wrapping_add(1);
        self.recent_selection = None;
    }

    fn manual_copy(&mut self, copy_on_select: bool, now: Instant) -> Option<(CopyGuard, String)> {
        self.epoch.0 = self.epoch.0.wrapping_add(1);
        self.clipboard_changed();
        if copy_on_select {
            return None;
        }
        let (text, cached_at) = self.recent_selection.as_ref()?;
        (now.duration_since(*cached_at) < Duration::from_secs(1)).then(|| {
            (
                CopyGuard::UntilSettingChange(self.setting_version),
                text.clone(),
            )
        })
    }
}

pub(crate) fn handle_manual_copy() {
    let pending = COPY_STATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .manual_copy(COPY_ON_SELECT.load(Ordering::Relaxed), Instant::now());
    if let Some((guard, text)) = pending {
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let _ = guard.update_clipboard(move |clipboard| {
                if clipboard.get_text().unwrap_or_default().trim() != text.trim() {
                    clipboard.set_text(text)?;
                }
                Ok(())
            });
        });
    }
}

// all supported clipboard content formats
const ALL_FORMATS: [ContentFormat; 5] = [
    ContentFormat::Text,
    ContentFormat::Rtf,
    ContentFormat::Html,
    ContentFormat::Image,
    ContentFormat::Files,
];

/// Get clipboard text content.
#[tauri::command]
pub fn get_clipboard_text() -> Result<String, AppError> {
    run(|| match CLIPBOARD.lock()?.as_ref()?.get_text() {
        Ok(text) => Ok(text),
        Err(_) => Ok(String::new()),
    })
}

/// Set clipboard text content.
#[tauri::command]
pub fn set_clipboard_text(text: String) -> Result<(), AppError> {
    run(|| Ok(CLIPBOARD.lock()?.as_ref()?.set_text(text)?))
}

/// Clear clipboard contents.
#[tauri::command]
pub fn clear_clipboard() -> Result<(), AppError> {
    run(|| Ok(CLIPBOARD.lock()?.as_ref()?.clear()?))
}

/// Backup clipboard contents, execute operation, then restore clipboard contents.
pub async fn with_clipboard_backup<F, Fut, T>(operation: F) -> Result<T, AppError>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<T, AppError>>,
    T: Default,
{
    with_clipboard_backup_unless(CopyGuard::for_selection(None), false, operation, |_| false).await
}

/// Backup clipboard contents, execute operation, then restore clipboard contents
/// unless `keep` decides the clipboard contents produced by the operation should stay.
pub(crate) async fn with_clipboard_backup_unless<F, Fut, T, K>(
    guard: CopyGuard,
    clear_before: bool,
    operation: F,
    keep: K,
) -> Result<T, AppError>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<T, AppError>>,
    T: Default,
    K: FnOnce(&T) -> bool,
{
    // Take ownership of the temporary clipboard write before starting the operation.
    let backup = with_copy_state(move |state, clipboard| {
        if !guard.matches(state) {
            return Ok(None);
        }
        let contents = clipboard.get(&ALL_FORMATS)?;
        if clear_before {
            clipboard.clear()?;
        }
        Ok(Some((state.clipboard_changed(), contents)))
    })?;
    let Some((version, contents)) = backup else {
        return Ok(T::default());
    };

    let result = operation().await;
    if matches!(guard, CopyGuard::UntilSettingChange(_)) && result.is_err() {
        return result;
    }
    if !result.as_ref().is_ok_and(keep) || !guard.is_current() {
        with_copy_state(move |state, clipboard| {
            // A switch cancels delayed compensation, but should not strand a temporarily empty
            // clipboard. Restore only while no newer copy or backup has taken ownership.
            if state.clipboard_version == version {
                if contents.is_empty() {
                    clipboard.clear()?;
                } else {
                    clipboard.set(contents)?;
                }
            }
            Ok(())
        })?;
    }
    result
}

fn with_copy_state<T: Send + 'static>(
    operation: impl FnOnce(&mut CopyState, &ClipboardContext) -> Result<T, AppError> + Send + 'static,
) -> Result<T, AppError> {
    run(move || {
        let clipboard = CLIPBOARD.lock()?;
        let mut state = COPY_STATE.lock().unwrap_or_else(|e| e.into_inner());
        operation(&mut state, clipboard.as_ref()?)
    })
}

/// Run function on main thread if on macOS, otherwise run directly.
fn run<F, T>(func: F) -> Result<T, AppError>
where
    F: FnOnce() -> Result<T, AppError> + Send + 'static,
    T: Send + 'static,
{
    #[cfg(target_os = "macos")]
    {
        use crate::APP_HANDLE;

        let (tx, rx) = std::sync::mpsc::channel();
        if let Some(app) = APP_HANDLE.lock()?.clone() {
            app.run_on_main_thread(move || {
                let _ = tx.send(func());
            })?;
        }
        rx.recv()?
    }

    #[cfg(not(target_os = "macos"))]
    {
        func()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_copy_compensation_is_limited_to_its_setting_and_cache_window() {
        let now = Instant::now();
        let mut state = CopyState {
            epoch: CopyEpoch(0),
            setting_version: 0,
            clipboard_version: 0,
            recent_selection: Some(("  selected  ".into(), now)),
        };
        let ordinary = CopyGuard::UntilSettingChange(state.setting_version);
        let (pending, text) = state
            .manual_copy(false, now + Duration::from_millis(999))
            .unwrap();
        assert_eq!(text, "  selected  ");
        assert!(pending.matches(&state));
        assert!(
            ordinary.matches(&state),
            "manual copy must not cancel ordinary rule matching"
        );
        assert!(state
            .manual_copy(false, now + Duration::from_secs(1))
            .is_none());

        state.setting_changed(); // enable before the delayed clipboard write
        assert!(!pending.matches(&state));
        assert!(state.recent_selection.is_none());
        let automatic = CopyGuard::UntilManualCopy(state.epoch);
        assert!(state.manual_copy(true, now).is_none());
        assert!(!automatic.matches(&state), "new manual copy must win");
        state.setting_changed(); // disable again before the same delayed write
        assert!(!pending.matches(&state));
        assert!(state.manual_copy(false, now).is_none());
    }
}
