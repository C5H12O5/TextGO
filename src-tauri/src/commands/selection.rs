use crate::commands::clipboard::{
    capture_automatic_clipboard, get_copied_text, with_read_backup, CopyGuard, ReadStart,
};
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

// An empty result from the focused control is authoritative for automatic copies.
fn native_result(text: Option<String>, automatic: bool) -> Option<String> {
    text.filter(|text| automatic || !text.is_empty())
}

/// Get selected text.
#[tauri::command]
pub async fn get_selection(app: AppHandle, mouse: Option<bool>) -> Result<String, AppError> {
    let mouse = mouse.unwrap_or(false);
    // An ordinary read always has its clipboard fallback.
    Ok(read_selection(app, mouse, CopyGuard::ordinary())
        .await?
        .unwrap_or_default())
}

/// Returns `None` when an automatic capture cannot back up the clipboard. Its caller
/// then lets the frontend read the selection as it does with the feature off.
pub(crate) async fn read_selection(
    app: AppHandle,
    mouse: bool,
    guard: CopyGuard,
) -> Result<Option<String>, AppError> {
    // Ordinary reads keep the existing suspension. An automatic read must still see
    // the physical third click while a double-click copy is being processed.
    let _guard = (!guard.is_automatic()).then(ShortcutHandlerGuard::suspend);
    // A manual copy from here on is of the selection being read, and a fallback keeps it.
    // Automatic reads track manual copies in their own capture.
    let start = (!guard.is_automatic()).then(ReadStart::now);
    if !guard.can_read() {
        return Ok(Some(String::new()));
    }

    // try using platform native API to get selected text first
    let automatic = guard.is_automatic();
    if let Some(text) = native_result(platform::get_selection(automatic).ok().flatten(), automatic)
    {
        guard.forget_selection();
        if should_copy_selection(automatic, &text) {
            let selected = text.clone();
            match guard
                .update_clipboard(move |clipboard| Ok(clipboard.set_text(selected)?))
                .await
            {
                Ok(false) => return Ok(Some(String::new())),
                Err(e) => warn!("Failed to copy selected text to clipboard: {e}"),
                Ok(true) => (),
            }
        }

        return Ok(Some(text));
    }

    // if force get selection is disabled, skip clipboard fallback
    if !FORCE_GET_SELECTION.load(Ordering::Relaxed) {
        return Err("Native API failed and clipboard fallback is disabled".into());
    }

    // if native API fails, fall back to clipboard method
    warn!("Failed to get selection natively, fallback to clipboard method");
    let Some(text) = get_selection_fallback(app, mouse, guard, start).await? else {
        return Ok(None);
    };
    Ok(Some(confirmed_fallback(text, || guard.can_read())))
}

fn confirmed_fallback(text: String, source_allowed: impl FnOnce() -> bool) -> String {
    if text.is_empty() || source_allowed() {
        text
    } else {
        String::new()
    }
}

/// Get selected text through clipboard.
async fn get_selection_fallback(
    app: AppHandle,
    mouse: bool,
    guard: CopyGuard,
    start: Option<ReadStart>,
) -> Result<Option<String>, AppError> {
    guard.forget_selection();
    if let CopyGuard::Automatic(_, source) = guard {
        // A normal Shift+click often releases Shift just after mouse-up. Give it
        // time before using WM_COPY for controls whose modifiers remain held.
        #[cfg(target_os = "windows")]
        for _ in 0..20 {
            if !platform::copy_modifier_down() || !guard.is_current() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        return capture_automatic_clipboard(
            guard,
            Duration::from_millis(COPY_TIMEOUT_MS),
            move |allowed| async move {
                let (sender, receiver) = tokio::sync::oneshot::channel();
                app.run_on_main_thread(move || {
                    let _ = sender.send(platform::send_automatic_copy(source, allowed));
                })?;
                receiver.await.map_err(|error| error.to_string())?
            },
        )
        .await;
    }

    let start = start.unwrap_or_else(ReadStart::now);
    with_read_backup(guard, start, |baseline| async move {
        let _ = app.run_on_main_thread(move || {
            let _ = send_copy_keys(Some(false), Some(!mouse));
        });
        let max_wait_ms = MAX_WAIT_TIME.load(Ordering::Relaxed);
        let selected_text = wait_for_copied_text(
            max_wait_ms,
            || get_copied_text(baseline),
            || guard.can_read(),
        )
        .await;

        if selected_text.is_empty() {
            warn!(
                "Clipboard did not change within {} ms, possibly no text selected",
                max_wait_ms
            );
        } else {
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
    })
    .await
    .map(Some)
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

pub(super) struct AutomaticCopyKeys;

impl AutomaticCopyKeys {
    pub(super) fn start() -> Self {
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

#[cfg(test)]
#[test]
fn only_nonempty_fallbacks_recheck_the_source_before_dispatch() {
    assert!(confirmed_fallback(String::new(), || panic!("no result to dispatch")).is_empty());
    assert_eq!(confirmed_fallback(" text ".into(), || true), " text ");
    assert!(confirmed_fallback(" text ".into(), || false).is_empty());
}

#[cfg(test)]
#[test]
fn only_automatic_reads_treat_a_confirmed_empty_selection_as_final() {
    for automatic in [true, false] {
        assert_eq!(native_result(None, automatic), None);
        assert_eq!(
            native_result(Some(" ".into()), automatic).as_deref(),
            Some(" ")
        );
        assert_eq!(
            native_result(Some(String::new()), automatic).as_deref(),
            automatic.then_some("")
        );
    }
}
