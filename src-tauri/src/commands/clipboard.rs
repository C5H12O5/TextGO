use crate::error::AppError;
use crate::platform::{self, SelectionWindow};
use crate::{CLIPBOARD, COPY_ON_SELECT};
use clipboard_rs::{Clipboard, ClipboardContext, ContentFormat};
use serde::Serialize;
use std::sync::atomic::Ordering;
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Default)]
struct CopyState {
    epoch: CopyEpoch,
    setting_version: u32,
    manual_copy_version: u64,
    recent_selection: Option<(String, Instant)>,
}

static COPY_STATE: Mutex<CopyState> = Mutex::new(CopyState {
    epoch: CopyEpoch(0),
    setting_version: 0,
    manual_copy_version: 0,
    recent_selection: None,
});

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub(crate) struct CopyEpoch(u32);

impl CopyEpoch {
    pub(crate) fn begin_mouse_selection() -> Option<Self> {
        if !COPY_ON_SELECT.load(Ordering::Relaxed) {
            return None;
        }
        let mut state = COPY_STATE.lock().unwrap_or_else(|e| e.into_inner());
        if !COPY_ON_SELECT.load(Ordering::Relaxed) {
            return None;
        }
        state.epoch.0 = state.epoch.0.wrapping_add(1);
        Some(state.epoch)
    }

    #[cfg(test)]
    pub(crate) fn current() -> Self {
        COPY_STATE.lock().unwrap_or_else(|e| e.into_inner()).epoch
    }
}

/// Only automatic mouse copies are cancelled by a newer selection or manual copy.
#[derive(Clone, Copy)]
pub(crate) enum CopyGuard {
    Automatic(CopyEpoch, SelectionWindow),
    Ordinary(u32),
}

impl CopyGuard {
    pub(crate) fn ordinary() -> Self {
        let state = COPY_STATE.lock().unwrap_or_else(|e| e.into_inner());
        Self::Ordinary(state.setting_version)
    }

    pub(crate) fn is_automatic(self) -> bool {
        matches!(self, Self::Automatic(..))
    }

    // Recheck the blacklist as well as the native window. Browser tabs can change
    // without changing the foreground window handle.
    fn source_allowed(self) -> bool {
        let Self::Automatic(_, source) = self else {
            return true;
        };
        if !self.is_current() {
            return false;
        }
        source_allows_copy(
            source,
            || {
                let app = crate::APP_HANDLE.lock().ok()?.clone()?;
                super::identifier::is_blocked(app).ok()
            },
            platform::get_selection_window,
        )
    }

    // An ordinary read still returns its selection after a preference change. Only
    // compensation and cached text belong to the setting version that created them.
    pub(crate) fn can_read(self) -> bool {
        !self.is_automatic() || (self.source_allowed() && self.is_current())
    }

    fn matches(self, state: &CopyState) -> bool {
        match self {
            Self::Automatic(epoch, _) => epoch == state.epoch,
            Self::Ordinary(version) => version == state.setting_version,
        }
    }

    pub(crate) fn is_current(self) -> bool {
        self.matches(&COPY_STATE.lock().unwrap_or_else(|e| e.into_inner()))
    }

    pub(crate) fn cache_selection(self, text: Option<&str>) {
        if let Self::Ordinary(_) = self {
            let mut state = COPY_STATE.lock().unwrap_or_else(|e| e.into_inner());
            if self.matches(&state) {
                state.recent_selection = text.map(|text| (text.to_owned(), Instant::now()));
            }
        }
    }

    pub(crate) async fn update_clipboard(
        self,
        update: impl FnOnce(&ClipboardContext) -> Result<(), AppError> + Send + 'static,
    ) -> Result<bool, AppError> {
        let _transaction = CLIPBOARD_TRANSACTION.lock().await;
        with_copy_state(self, move |state, clipboard, source_allowed| {
            if !source_allowed || !self.matches(state) {
                return Ok(false);
            }
            update(clipboard)?;
            Ok(true)
        })
    }
}

fn source_allows_copy(
    source: SelectionWindow,
    blocked: impl FnOnce() -> Option<bool>,
    focused: impl FnOnce() -> Option<SelectionWindow>,
) -> bool {
    blocked() == Some(false) && focused() == Some(source)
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
    fn should_restore(&self, version: u64, guard: CopyGuard, keep: bool) -> bool {
        self.manual_copy_version == version && !(keep && guard.matches(self))
    }

    fn setting_changed(&mut self) {
        self.setting_version = self.setting_version.wrapping_add(1);
        self.epoch.0 = self.epoch.0.wrapping_add(1);
        self.recent_selection = None;
    }

    fn manual_copy(&mut self, copy_on_select: bool, now: Instant) -> Option<(CopyGuard, String)> {
        self.epoch.0 = self.epoch.0.wrapping_add(1);
        self.manual_copy_version = self.manual_copy_version.wrapping_add(1);
        if copy_on_select {
            return None;
        }
        let (text, cached_at) = self.recent_selection.as_ref()?;
        (now.duration_since(*cached_at) < Duration::from_secs(1))
            .then(|| (CopyGuard::Ordinary(self.setting_version), text.clone()))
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
            let _ = guard
                .update_clipboard(move |clipboard| {
                    if clipboard.get_text().unwrap_or_default().trim() != text.trim() {
                        clipboard.set_text(text)?;
                    }
                    Ok(())
                })
                .await;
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
pub async fn set_clipboard_text(text: String) -> Result<(), AppError> {
    let _transaction = CLIPBOARD_TRANSACTION.lock().await;
    write_paste_text(text)
}

// enter_text already owns the transaction through the target application's paste.
pub(super) fn write_paste_text(text: String) -> Result<(), AppError> {
    run(|| Ok(CLIPBOARD.lock()?.as_ref()?.set_text(text)?))
}

/// Clear clipboard contents.
#[tauri::command]
pub async fn clear_clipboard() -> Result<(), AppError> {
    let _transaction = CLIPBOARD_TRANSACTION.lock().await;
    run(|| Ok(CLIPBOARD.lock()?.as_ref()?.clear()?))
}

/// Backup clipboard contents, execute operation, then restore clipboard contents.
pub(super) async fn with_paste_clipboard<F, Fut, T>(keep: bool, operation: F) -> Result<T, AppError>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<T, AppError>>,
    T: Default,
{
    if keep {
        let _transaction = CLIPBOARD_TRANSACTION.lock().await;
        return operation().await;
    }
    with_clipboard_backup_unless(CopyGuard::ordinary(), false, operation, |_| false).await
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
    clipboard_transaction(
        move || {
            with_copy_state(guard, move |state, clipboard, source_allowed| {
                if !source_allowed || (guard.is_automatic() && !guard.matches(state)) {
                    return Ok(None);
                }
                let contents = clipboard.get(&ALL_FORMATS)?;
                if clear_before {
                    clipboard.clear()?;
                }
                Ok(Some((state.manual_copy_version, contents)))
            })
        },
        operation,
        move |(version, contents), result| {
            if !guard.is_automatic() && result.is_err() {
                return Ok(()); // Preserve the ordinary paste error path.
            }
            let keep = result.as_ref().is_ok_and(keep);
            with_copy_state(guard, move |state, clipboard, source_allowed| {
                if state.should_restore(version, guard, keep && source_allowed) {
                    if contents.is_empty() {
                        clipboard.clear()?;
                    } else {
                        clipboard.set(contents)?;
                    }
                }
                Ok(())
            })
        },
    )
    .await
}

static CLIPBOARD_TRANSACTION: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Hold the transaction across the target application's asynchronous copy or paste.
/// Native clipboard access still runs on the platform thread in each callback.
async fn clipboard_transaction<
    B,
    T: Default,
    Fut: std::future::Future<Output = Result<T, AppError>>,
>(
    backup: impl FnOnce() -> Result<Option<B>, AppError>,
    operation: impl FnOnce() -> Fut,
    finish: impl FnOnce(B, &Result<T, AppError>) -> Result<(), AppError>,
) -> Result<T, AppError> {
    let _transaction = CLIPBOARD_TRANSACTION.lock().await;
    let Some(contents) = backup()? else {
        return Ok(T::default());
    };
    let result = operation().await;
    finish(contents, &result)?;
    result
}

fn with_copy_state<T: Send + 'static>(
    guard: CopyGuard,
    operation: impl FnOnce(&mut CopyState, &ClipboardContext, bool) -> Result<T, AppError>
        + Send
        + 'static,
) -> Result<T, AppError> {
    run(move || {
        let source_allowed = guard.source_allowed();
        let clipboard = CLIPBOARD.lock()?;
        let mut state = COPY_STATE.lock().unwrap_or_else(|e| e.into_inner());
        operation(&mut state, clipboard.as_ref()?, source_allowed)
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
        let app = APP_HANDLE
            .lock()?
            .clone()
            .ok_or("Missing application handle")?;
        app.run_on_main_thread(move || {
            let _ = tx.send(func());
        })?;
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

    use crate::commands::selection::wait_for_copied_text;
    use std::cell::{Cell, RefCell};
    use std::future::{poll_fn, Future};
    use std::task::Poll;

    #[test]
    fn overlapping_temporary_writes_restore_the_original_clipboard() {
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            // Include two formats so a text-only restore also fails this test.
            let original = vec!["plain", "<b>rich</b>"];
            let clipboard = RefCell::new(original.clone());
            let (release, wait) = tokio::sync::oneshot::channel();
            let mut first = std::pin::pin!(clipboard_transaction(
                || Ok(Some(clipboard.borrow().clone())),
                || async {
                    clipboard.replace(vec!["temporary paste"]);
                    wait.await.unwrap();
                    Ok(())
                },
                |backup, _| {
                    clipboard.replace(backup);
                    Ok(())
                },
            ));
            // Start the second transaction while the target still needs the paste.
            poll_fn(|cx| {
                assert!(first.as_mut().poll(cx).is_pending());
                if *clipboard.borrow() == ["temporary paste"] {
                    Poll::Ready(())
                } else {
                    Poll::Pending
                }
            })
            .await;
            let mut second = std::pin::pin!(clipboard_transaction(
                || Ok(Some(clipboard.replace(vec![]))),
                || async {
                    clipboard.replace(vec!["second selection"]);
                    Ok(())
                },
                |backup, _| {
                    clipboard.replace(backup);
                    Ok(())
                },
            ));
            poll_fn(|cx| {
                assert!(second.as_mut().poll(cx).is_pending());
                Poll::Ready(())
            })
            .await;
            assert_eq!(*clipboard.borrow(), ["temporary paste"]);
            release.send(()).unwrap();
            first.await.unwrap();
            second.await.unwrap();
            assert_eq!(*clipboard.borrow(), original);
        });
    }

    #[test]
    fn queued_auto_copy_rechecks_the_window_and_blacklist_before_clearing() {
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let source = SelectionWindow {
                process: 42,
                window: 1,
            };
            let sibling = SelectionWindow {
                process: 42,
                window: 2,
            };
            let other_app = SelectionWindow {
                process: 43,
                window: 1,
            };
            for (window, blocked, expected) in [
                (Some(source), Some(false), true),
                (Some(sibling), Some(false), false),
                (Some(other_app), Some(false), false),
                (Some(source), Some(true), false), // blacklisted tab in the same window
                (Some(source), None, false),
                (None, Some(false), false),
            ] {
                let focused = Cell::new(Some(source));
                let blacklist = Cell::new(Some(false));
                let clipboard = Cell::new("original");
                let held = CLIPBOARD_TRANSACTION.lock().await;
                let mut copy = std::pin::pin!(clipboard_transaction(
                    || Ok(
                        source_allows_copy(source, || blacklist.get(), || focused.get())
                            .then(|| clipboard.replace(""))
                    ),
                    || async {
                        clipboard.set("selected");
                        Ok(true)
                    },
                    |_, _| Ok(()),
                ));
                poll_fn(|cx| {
                    assert!(copy.as_mut().poll(cx).is_pending());
                    Poll::Ready(())
                })
                .await;
                focused.set(window);
                blacklist.set(blocked);
                drop(held);
                assert_eq!(copy.await.unwrap(), expected);
                assert_eq!(
                    clipboard.get(),
                    if expected { "selected" } else { "original" }
                );
            }
        });
    }

    #[test]
    fn disabling_after_copy_was_sent_drains_the_reply_before_restoring() {
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let state = RefCell::new(CopyState::default());
            let guard = CopyGuard::Automatic(
                state.borrow().epoch,
                SelectionWindow {
                    process: 42,
                    window: 1,
                },
            );
            let clipboard = Cell::new("original");
            let mut polls = 0;
            let result = clipboard_transaction(
                || {
                    Ok(Some((
                        state.borrow().manual_copy_version,
                        clipboard.replace(""),
                    )))
                },
                || async {
                    // Switch off after sending the shortcut but before the source handles it.
                    state.borrow_mut().setting_changed();
                    let text = wait_for_copied_text(
                        100,
                        || {
                            polls += 1;
                            if polls == 3 {
                                clipboard.set("late selection");
                            }
                            Ok(clipboard.get().to_owned())
                        },
                        || guard.matches(&state.borrow()),
                    )
                    .await;
                    Ok(text)
                },
                |(version, backup), result| {
                    assert_eq!(clipboard.get(), "late selection");
                    if state.borrow().should_restore(
                        version,
                        guard,
                        result.as_ref().is_ok_and(|s| !s.is_empty()),
                    ) {
                        clipboard.set(backup);
                    }
                    Ok(())
                },
            )
            .await
            .unwrap();
            assert!(result.is_empty());
            assert_eq!(clipboard.get(), "original");
        });
    }

    #[test]
    fn manual_copy_keeps_keyboard_selection_with_either_setting() {
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            for enabled in [false, true] {
                let mut state = CopyState::default();
                let guard = CopyGuard::Ordinary(state.setting_version);
                assert!(!guard.is_automatic());
                let version = state.manual_copy_version;
                state.manual_copy(enabled, Instant::now());
                let text = wait_for_copied_text(
                    100,
                    || Ok("keyboard selection".into()),
                    || guard.matches(&state),
                )
                .await;
                assert_eq!(text, "keyboard selection");
                assert!(
                    !state.should_restore(version, guard, false),
                    "keep the user's copy"
                );
            }
        });
    }

    #[test]
    fn fallback_copy_compensation_is_limited_to_its_setting_and_cache_window() {
        let now = Instant::now();
        let mut state = CopyState {
            epoch: CopyEpoch(0),
            setting_version: 0,
            manual_copy_version: 0,
            recent_selection: Some(("  selected  ".into(), now)),
        };
        let ordinary = CopyGuard::Ordinary(state.setting_version);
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
        let automatic = CopyGuard::Automatic(
            state.epoch,
            SelectionWindow {
                process: 42,
                window: 1,
            },
        );
        assert!(state.manual_copy(true, now).is_none());
        assert!(!automatic.matches(&state), "new manual copy must win");
        state.setting_changed(); // disable again before the same delayed write
        assert!(!pending.matches(&state));
        assert!(state.manual_copy(false, now).is_none());
    }
}
