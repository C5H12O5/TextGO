use crate::commands::clipboard::{
    get_clipboard_text, with_clipboard_backup_unless, CopyEpoch, CopyGuard,
};
use crate::commands::keyboard::send_copy_keys;
use crate::commands::shortcut::ShortcutHandlerGuard;
use crate::error::AppError;
use crate::platform;
use crate::FORCE_GET_SELECTION;
use clipboard_rs::Clipboard;
use log::warn;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tauri::AppHandle;

// maximum wait time in milliseconds for clipboard to update
static MAX_WAIT_TIME: AtomicU64 = AtomicU64::new(1000);

fn should_copy_selection(enabled: bool, text: &str) -> bool {
    enabled && !text.is_empty()
}

/// Get selected text.
#[tauri::command]
pub async fn get_selection(
    app: AppHandle,
    mouse: Option<bool>,
    copy_epoch: Option<CopyEpoch>,
) -> Result<String, AppError> {
    // suspend shortcut handling to avoid interference
    let _guard = ShortcutHandlerGuard::suspend();

    // copy on select applies to mouse-triggered selections only
    let mouse = mouse.unwrap_or(false);
    let guard = CopyGuard::for_selection(copy_epoch);
    let copy_on_select = mouse && matches!(guard, CopyGuard::UntilManualCopy(_));
    if !guard.is_current() {
        return Ok(String::new());
    }

    // try using platform native API to get selected text first
    if let Ok(text) = platform::get_selection() {
        if !text.is_empty() {
            guard.cache_selection(None);
            if should_copy_selection(copy_on_select, &text) {
                let selected = text.clone();
                match guard.update_clipboard(move |clipboard| Ok(clipboard.set_text(selected)?)) {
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
    get_selection_fallback(app, mouse, copy_on_select, guard).await
}

/// Get selected text through clipboard.
async fn get_selection_fallback(
    app: AppHandle,
    mouse: bool,
    copy_on_select: bool,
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
            let copy = move || {
                if guard.is_current() {
                    send_copy_keys(Some(false), Some(!mouse))
                } else {
                    Ok(())
                }
            };
            match guard {
                CopyGuard::UntilSettingChange(_) => {
                    let _ = app.run_on_main_thread(move || {
                        let _ = copy();
                    });
                }
                CopyGuard::UntilManualCopy(_) => {
                    let (sender, receiver) = tokio::sync::oneshot::channel();
                    app.run_on_main_thread(move || {
                        let _ = sender.send(copy());
                    })?;
                    receiver.await.map_err(|error| error.to_string())??;
                }
            }

            // wait for clipboard content to change in a loop
            let max_wait_time = Duration::from_millis(MAX_WAIT_TIME.load(Ordering::Relaxed));
            let check_interval = Duration::from_millis(5); // check interval 5ms
            let max_attempts = max_wait_time.as_millis() / check_interval.as_millis();

            let mut selected_text = String::new();

            for _attempt in 0..max_attempts {
                tokio::time::sleep(check_interval).await;
                let current_text = get_clipboard_text();
                if !guard.is_current() {
                    return Ok(String::new());
                }

                if let Ok(current_text) = current_text {
                    if !current_text.is_empty() {
                        // if clipboard content changed, copy operation completed
                        selected_text = current_text;
                        break;
                    }
                }
            }

            if selected_text.is_empty() {
                warn!(
                    "Clipboard did not change within {} ms, possibly no text selected",
                    max_wait_time.as_millis()
                );
            } else {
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
        |text| should_copy_selection(copy_on_select, text),
    )
    .await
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
