use crate::commands::clipboard::{get_clipboard_text, with_clipboard_backup_unless, CopyGuard};
use crate::commands::keyboard::send_copy_keys;
use crate::commands::shortcut::ShortcutHandlerGuard;
use crate::error::AppError;
use crate::platform;
use crate::FORCE_GET_SELECTION;
use clipboard_rs::Clipboard;
use log::warn;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;
use tauri::AppHandle;

// maximum wait time in milliseconds for clipboard to update
const COPY_TIMEOUT_MS: u64 = 1000;
static MAX_WAIT_TIME: AtomicU64 = AtomicU64::new(COPY_TIMEOUT_MS);

fn should_copy_selection(enabled: bool, text: &str) -> bool {
    enabled && !text.is_empty()
}

/// Get selected text.
#[tauri::command]
pub async fn get_selection(app: AppHandle, mouse: Option<bool>) -> Result<String, AppError> {
    let mouse = mouse.unwrap_or(false);
    read_selection(app, mouse, CopyGuard::ordinary()).await
}

pub(crate) async fn read_selection(
    app: AppHandle,
    mouse: bool,
    guard: CopyGuard,
) -> Result<String, AppError> {
    // Ordinary reads keep the existing suspension. An automatic read must still see
    // the physical third click while a double-click copy is being processed.
    let _guard = (!guard.is_automatic()).then(ShortcutHandlerGuard::suspend);
    if !guard.can_read() {
        return Ok(String::new());
    }

    // try using platform native API to get selected text first
    if let Ok(text) = platform::get_selection() {
        if !text.is_empty() {
            guard.cache_selection(None);
            if should_copy_selection(guard.is_automatic(), &text) {
                let selected = text.clone();
                match guard
                    .update_clipboard(move |clipboard| Ok(clipboard.set_text(selected)?))
                    .await
                {
                    Ok(false) => return Ok(String::new()),
                    Err(e) => warn!("Failed to copy selected text to clipboard: {e}"),
                    Ok(true) => (),
                }
            }

            return Ok(text);
        }
    }

    // if force get selection is disabled, skip clipboard fallback
    if !FORCE_GET_SELECTION.load(Ordering::Relaxed) {
        return Err("Native API failed and clipboard fallback is disabled".into());
    }

    // if native API fails, fall back to clipboard method
    warn!("Failed to get selection natively, fallback to clipboard method");
    let text = get_selection_fallback(app, mouse, guard).await?;
    Ok(if guard.can_read() {
        text
    } else {
        String::new()
    })
}

/// Get selected text through clipboard.
async fn get_selection_fallback(
    app: AppHandle,
    mouse: bool,
    guard: CopyGuard,
) -> Result<String, AppError> {
    guard.cache_selection(None);
    // use backup-operation-restore mode; copy on select keeps the copied selection instead
    with_clipboard_backup_unless(
        guard,
        true,
        || async move {
            // send copy shortcut
            // https://github.com/enigo-rs/enigo/issues/153
            let _copy_keys = guard.is_automatic().then(AutomaticCopyKeys::start);
            if let CopyGuard::Automatic(_, source) = guard {
                let (sender, receiver) = tokio::sync::oneshot::channel();
                app.run_on_main_thread(move || {
                    let sent = platform::send_automatic_copy(source, || guard.can_read());
                    let _ = sender.send(sent);
                })?;
                if !receiver.await.map_err(|error| error.to_string())?? {
                    return Ok(String::new());
                }
            } else {
                let _ = app.run_on_main_thread(move || {
                    let _ = send_copy_keys(Some(false), Some(!mouse));
                });
            }

            let max_wait_ms = if guard.is_automatic() {
                COPY_TIMEOUT_MS
            } else {
                MAX_WAIT_TIME.load(Ordering::Relaxed)
            };
            let selected_text =
                wait_for_copied_text(max_wait_ms, get_clipboard_text, || guard.can_read()).await;

            if selected_text.is_empty() {
                warn!(
                    "Clipboard did not change within {} ms, possibly no text selected",
                    max_wait_ms
                );
            } else if !guard.is_automatic() {
                guard.cache_selection(Some(&selected_text));
                // adjust max wait time for next time
                MAX_WAIT_TIME
                    .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
                        if current > 200 {
                            Some((current - 100).max(200))
                        } else {
                            Some(current)
                        }
                    })
                    .ok();
            }

            Ok(selected_text)
        },
        |text| should_copy_selection(guard.is_automatic(), text),
    )
    .await
}

// A sent system shortcut cannot be recalled. Keep the backup until the target
// publishes its text or the normal copy timeout expires, even if the switch changes.
pub(super) async fn wait_for_copied_text(
    max_wait_ms: u64,
    mut read: impl FnMut() -> Result<String, AppError>,
    accept: impl FnOnce() -> bool,
) -> String {
    const INTERVAL_MS: u64 = 5;
    for _ in 0..max_wait_ms / INTERVAL_MS {
        tokio::time::sleep(Duration::from_millis(INTERVAL_MS)).await;
        if let Ok(text) = read() {
            if !text.is_empty() {
                return if accept() { text } else { String::new() };
            }
        }
    }
    String::new()
}

// Automatic fallbacks are serialized by the clipboard transaction.
pub(crate) static AUTOMATIC_COPY_KEYS: AtomicBool = AtomicBool::new(false);

struct AutomaticCopyKeys;

impl AutomaticCopyKeys {
    fn start() -> Self {
        AUTOMATIC_COPY_KEYS.store(true, Ordering::Relaxed);
        Self
    }
}

impl Drop for AutomaticCopyKeys {
    fn drop(&mut self) {
        AUTOMATIC_COPY_KEYS.store(false, Ordering::Relaxed);
    }
}

#[cfg(test)]
#[test]
fn auto_copy_preserves_whitespace_and_ignores_empty_selections() {
    for selection in [" ", "\t", "\r\n", "  word\n"] {
        assert!(should_copy_selection(true, selection));
        assert!(!should_copy_selection(false, selection));
    }
    assert!(!should_copy_selection(true, ""));
}
