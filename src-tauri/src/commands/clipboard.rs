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
    // First mouse press during a sent Copy, before any subsequent clipboard write.
    interrupted_copy: Option<(CopyEpoch, SelectionWindow, u64)>,
    recent_selection: Option<(String, Instant)>,
}

static COPY_STATE: Mutex<CopyState> = Mutex::new(CopyState {
    epoch: CopyEpoch(0),
    setting_version: 0,
    manual_copy_version: 0,
    interrupted_copy: None,
    recent_selection: None,
});

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub(crate) struct CopyEpoch(u32);

impl CopyEpoch {
    pub(crate) fn begin_mouse_selection() -> Option<Self> {
        Self::advance(None)
    }

    pub(crate) fn begin_mouse_press() -> Option<Self> {
        if !COPY_ON_SELECT.load(Ordering::Relaxed) {
            return None;
        }
        let interruption = if super::selection::AUTOMATIC_COPY_KEYS.load(Ordering::Relaxed) {
            let revision = platform::clipboard_revision();
            platform::get_selection_window().zip(revision)
        } else {
            None
        };
        Self::advance(interruption)
    }

    fn advance(interruption: Option<(SelectionWindow, u64)>) -> Option<Self> {
        if !COPY_ON_SELECT.load(Ordering::Relaxed) {
            return None;
        }
        let mut state = COPY_STATE.lock().unwrap_or_else(|e| e.into_inner());
        if !COPY_ON_SELECT.load(Ordering::Relaxed) {
            return None;
        }
        Some(state.advance_gesture(interruption))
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
        source_allows_copy(
            source,
            || {
                let app = crate::APP_HANDLE.lock().ok()?.clone()?;
                super::identifier::blacklist_blocks(&app, Some(source)).ok()
            },
            platform::get_selection_window,
        )
    }

    // An ordinary read still returns its selection after a preference change. Only
    // compensation and cached text belong to the setting version that created them.
    pub(crate) fn can_read(self) -> bool {
        !self.is_automatic() || (self.is_current() && self.source_allowed() && self.is_current())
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
    fn advance_gesture(&mut self, interruption: Option<(SelectionWindow, u64)>) -> CopyEpoch {
        if let Some((window, revision)) = interruption {
            self.interrupted_copy
                .get_or_insert((self.epoch, window, revision));
        }
        self.epoch.0 = self.epoch.0.wrapping_add(1);
        self.epoch
    }

    // Once Copy has changed the board and a click cancels the gesture, rollback
    // can touch only the version present at that click, regardless of its formats.
    fn reply_selection(
        &self,
        guard: CopyGuard,
        baseline: u64,
        revision: u64,
        allowed: bool,
        content: AutomaticContent,
    ) -> Option<String> {
        let CopyGuard::Automatic(epoch, source) = guard else {
            return None;
        };
        let mut restore_non_text = allowed && guard.matches(self);
        if let Some((interrupted, window, at_click)) = self.interrupted_copy {
            if interrupted == epoch {
                if at_click != baseline && at_click != revision {
                    return None;
                }
                restore_non_text |= allowed && source == window && at_click == revision;
            }
        }
        content.selection(restore_non_text)
    }

    fn manual_copy_unchanged(&self, version: u64) -> bool {
        self.manual_copy_version == version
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

/// Automatic capture leaves existing formats available to Paste while the target
/// processes Copy. A revision change also detects copying the same text twice.
pub(super) async fn capture_automatic_clipboard<
    F: std::future::Future<Output = Result<bool, AppError>>,
>(
    guard: CopyGuard,
    timeout: Duration,
    send: impl FnOnce(u64) -> F,
) -> Result<String, AppError> {
    automatic_copy_transaction(
        || {
            run(move || {
                let manual = {
                    let mut state = COPY_STATE.lock().unwrap_or_else(|e| e.into_inner());
                    if !guard.matches(&state) {
                        return Ok(None);
                    }
                    state.interrupted_copy = None;
                    state.manual_copy_version
                };
                let Some(revision) = platform::clipboard_revision() else {
                    return Ok(None);
                };
                let Some(contents) = platform::AutomaticClipboardSnapshot::capture() else {
                    return Ok(None);
                };
                Ok((platform::clipboard_revision() == Some(revision))
                    .then_some((revision, (manual, contents))))
            })
        },
        send,
        |baseline, (manual, contents)| {
            wait_for_automatic_reply(guard, timeout, baseline, manual, contents)
        },
    )
    .await
}

async fn wait_for_automatic_reply(
    guard: CopyGuard,
    timeout: Duration,
    baseline: u64,
    manual: u64,
    contents: platform::AutomaticClipboardSnapshot,
) -> Result<String, AppError> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        tokio::time::sleep(Duration::from_millis(5)).await;
        let expired = tokio::time::Instant::now() >= deadline;
        let reply = run(move || {
            read_changed_text(baseline, platform::clipboard_revision, || {
                let clipboard = CLIPBOARD.lock()?;
                let clipboard = clipboard.as_ref()?;
                read_automatic_content(
                    clipboard.get_text().ok(),
                    expired,
                    || is_line_copy(clipboard),
                    || {
                        Ok((
                            clipboard.available_formats()?.is_empty(),
                            clipboard.has(ContentFormat::Text),
                        ))
                    },
                )
            })
        })?;
        if let Some((revision, content)) = reply {
            return with_copy_state(guard, move |state, _, allowed| {
                let source_current = allowed && guard.matches(state);
                let Some(text) = state.reply_selection(guard, baseline, revision, allowed, content)
                else {
                    return Ok(String::new());
                };
                Ok(
                    match automatic_reply(
                        revision,
                        platform::clipboard_revision(),
                        state.manual_copy_unchanged(manual),
                        source_current,
                        text.is_empty(),
                    ) {
                        CopyReply::Accept => text,
                        CopyReply::Ignore => String::new(),
                        CopyReply::Restore => {
                            contents.restore(revision)?;
                            String::new()
                        }
                    },
                )
            });
        }
        if expired {
            return Ok(String::new());
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum AutomaticContent {
    Text(String),
    Empty,
    NonText,
}

impl AutomaticContent {
    fn selection(self, restore_non_text: bool) -> Option<String> {
        match self {
            Self::Text(text) => Some(text),
            // A different window may have copied an image of its own.
            Self::NonText if !restore_non_text => None,
            Self::NonText | Self::Empty => Some(String::new()),
        }
    }
}

fn read_automatic_content(
    text: Option<String>,
    expired: bool,
    is_line_copy: impl FnOnce() -> bool,
    formats: impl FnOnce() -> Result<(bool, bool), AppError>,
) -> Result<Option<AutomaticContent>, AppError> {
    if let Some(text) = text {
        if !text.is_empty() {
            return Ok(Some(if is_line_copy() {
                AutomaticContent::Empty
            } else {
                AutomaticContent::Text(text)
            }));
        }
        return Ok(expired.then_some(AutomaticContent::Empty));
    }
    // A target can publish an image or clear the board before adding its text.
    if !expired {
        return Ok(None);
    }
    let (empty, has_text) = formats()?;
    Ok(if empty {
        Some(AutomaticContent::Empty)
    } else if has_text {
        None // An unreadable text representation is not a confirmed non-text reply.
    } else {
        Some(AutomaticContent::NonText)
    })
}

// No clipboard write occurs during the snapshot. The platform validates the
// source inside send, after any time spent waiting for the transaction or input lock.
async fn automatic_copy_transaction<B, S, R>(
    snapshot: impl FnOnce() -> Result<Option<(u64, B)>, AppError>,
    send: impl FnOnce(u64) -> S,
    receive: impl FnOnce(u64, B) -> R,
) -> Result<String, AppError>
where
    S: std::future::Future<Output = Result<bool, AppError>>,
    R: std::future::Future<Output = Result<String, AppError>>,
{
    let _transaction = CLIPBOARD_TRANSACTION.lock().await;
    let Some((baseline, backup)) = snapshot()? else {
        return Ok(String::new());
    };
    let _keys = super::selection::AutomaticCopyKeys::start();
    if !send(baseline).await? {
        return Ok(String::new());
    }
    receive(baseline, backup).await
}

#[derive(Debug, PartialEq, Eq)]
enum CopyReply {
    Accept,
    Restore,
    Ignore,
}

fn automatic_reply(
    observed: u64,
    current: Option<u64>,
    same_manual_copy: bool,
    source_allowed: bool,
    empty_selection: bool,
) -> CopyReply {
    if current != Some(observed) || !same_manual_copy {
        CopyReply::Ignore
    } else if source_allowed && !empty_selection {
        CopyReply::Accept
    } else {
        CopyReply::Restore
    }
}

fn read_changed_text<T>(
    baseline: u64,
    revision: impl Fn() -> Option<u64>,
    read: impl FnOnce() -> Result<Option<T>, AppError>,
) -> Result<Option<(u64, T)>, AppError> {
    let Some(current) = revision().filter(|&v| v != baseline) else {
        return Ok(None);
    };
    let text = read()?;
    Ok(text
        .filter(|_| revision() == Some(current))
        .map(|text| (current, text)))
}

fn is_line_copy(clipboard: &ClipboardContext) -> bool {
    // Visual Studio marks a whole-line copy made with a collapsed selection.
    #[cfg(target_os = "windows")]
    if clipboard.has(ContentFormat::Other("MSDEVLineSelect".into()))
        || clipboard.has(ContentFormat::Other(
            "VisualStudioEditorOperationsLineCutCopyClipboardTag".into(),
        ))
    {
        return true;
    }
    // Chromium wraps the editor's custom MIME types in a Pickle on the system clipboard.
    #[cfg(target_os = "macos")]
    let format = "org.chromium.web-custom-data";
    #[cfg(target_os = "windows")]
    let format = "Chromium Web Custom MIME Data Format";
    if !clipboard.has(ContentFormat::Other(format.into())) {
        return false;
    }
    clipboard
        .get_buffer(format)
        .ok()
        .is_some_and(|data| chromium_line_copy(&data) == Some(true))
}

fn chromium_line_copy(mut data: &[u8]) -> Option<bool> {
    // Chromium custom_data_helper.cc writes a count, then padded UTF-16 key/value pairs.
    fn number(data: &mut &[u8]) -> Option<usize> {
        let (head, tail) = data.split_at_checked(4)?;
        *data = tail;
        Some(u32::from_le_bytes(head.try_into().ok()?) as usize)
    }
    fn string16<'a>(data: &mut &'a [u8]) -> Option<&'a [u8]> {
        let bytes = number(data)?.checked_mul(2)?;
        let (field, tail) = data.split_at_checked(bytes.checked_add(3)? & !3)?;
        *data = tail;
        field.get(..bytes)
    }
    let payload_size = number(&mut data)?;
    data = data.get(..payload_size)?;
    for _ in 0..number(&mut data)? {
        let key = string16(&mut data)?;
        let value = string16(&mut data)?;
        if key.iter().copied().eq("vscode-editor-data"
            .encode_utf16()
            .flat_map(u16::to_le_bytes))
        {
            let units: Vec<_> = value
                .as_chunks::<2>()
                .0
                .iter()
                .copied()
                .map(u16::from_le_bytes)
                .collect();
            let json: serde_json::Value =
                serde_json::from_str(&String::from_utf16(&units).ok()?).ok()?;
            return json.get("isFromEmptySelection")?.as_bool();
        }
    }
    Some(false)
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
    with_clipboard_backup(false, operation).await
}

/// Ordinary reads and temporary pastes restore the formats saved before the operation.
pub(super) async fn with_clipboard_backup<F, Fut, T>(
    clear_before: bool,
    operation: F,
) -> Result<T, AppError>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<T, AppError>>,
    T: Default,
{
    let guard = CopyGuard::ordinary();
    clipboard_transaction(
        move || {
            with_copy_state(guard, move |state, clipboard, _| {
                let contents = clipboard.get(&ALL_FORMATS)?;
                if clear_before {
                    clipboard.clear()?;
                }
                Ok(Some((state.manual_copy_version, contents)))
            })
        },
        operation,
        move |(version, contents), result| {
            if result.is_err() {
                return Ok(());
            }
            with_copy_state(guard, move |state, clipboard, _| {
                if state.manual_copy_unchanged(version) {
                    restore_clipboard(clipboard, contents)?;
                }
                Ok(())
            })
        },
    )
    .await
}

fn restore_clipboard(
    clipboard: &ClipboardContext,
    contents: Vec<clipboard_rs::ClipboardContent>,
) -> Result<(), AppError> {
    if contents.is_empty() {
        clipboard.clear()?;
    } else {
        clipboard.set(contents)?;
    }
    Ok(())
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
    fn a_click_after_an_image_reply_only_restores_that_revision() {
        let source = SelectionWindow {
            process: 7,
            window: 1,
        };
        let other = SelectionWindow {
            window: 2,
            ..source
        };
        for (focused_at_click, allowed, reply_revision, manual_copy, expected) in [
            (source, true, 2, false, CopyReply::Restore),
            (source, true, 3, false, CopyReply::Ignore), // newer publication after the click
            (other, true, 2, false, CopyReply::Ignore),  // another window wrote before refocus
            (source, false, 2, false, CopyReply::Ignore), // window changed or site is blocked
            (source, true, 2, true, CopyReply::Ignore),
        ] {
            let mut state = CopyState::default();
            let guard = CopyGuard::Automatic(state.epoch, source);
            let manual = state.manual_copy_version;
            state.advance_gesture(Some((focused_at_click, 2)));
            state.advance_gesture(Some((source, 3))); // a second click must not claim a later image
            if manual_copy {
                state.manual_copy(true, Instant::now());
            }
            assert!(!guard.matches(&state));
            let result = state
                .reply_selection(guard, 1, reply_revision, allowed, AutomaticContent::NonText)
                .map_or(CopyReply::Ignore, |text| {
                    automatic_reply(
                        reply_revision,
                        Some(reply_revision),
                        state.manual_copy_unchanged(manual),
                        guard.matches(&state),
                        text.is_empty(),
                    )
                });
            assert_eq!(result, expected);
        }
    }

    #[test]
    fn cancelled_copy_preserves_newer_text_and_mixed_format_revisions() {
        let source = SelectionWindow {
            process: 7,
            window: 1,
        };
        let mut state = CopyState::default();
        let guard = CopyGuard::Automatic(state.epoch, source);
        state.advance_gesture(Some((source, 2)));
        for content in [
            AutomaticContent::Text("caption".into()),
            AutomaticContent::Empty,
            AutomaticContent::NonText,
        ] {
            assert_eq!(state.reply_selection(guard, 1, 3, true, content), None);
        }
        // A click before the first response still permits cleanup of the late Copy.
        assert_eq!(
            state.reply_selection(guard, 2, 3, true, AutomaticContent::Text("late".into())),
            Some("late".into())
        );
    }

    #[test]
    fn image_only_reply_waits_for_text_before_rolling_back() {
        let image = |expired| {
            read_automatic_content(None, expired, || panic!("no text"), || Ok((false, false)))
                .unwrap()
        };
        assert_eq!(image(false), None);
        assert_eq!(image(true), Some(AutomaticContent::NonText));
        assert_eq!(image(true).unwrap().selection(true), Some(String::new()));
        assert_eq!(image(true).unwrap().selection(false), None);
        assert_eq!(
            read_automatic_content(
                Some("late text".into()),
                false,
                || false,
                || panic!("text is available")
            )
            .unwrap(),
            Some(AutomaticContent::Text("late text".into())),
        );
        assert_eq!(
            read_automatic_content(None, true, || false, || Ok((false, true))).unwrap(),
            None
        );
        assert_eq!(
            read_automatic_content(None, true, || false, || Ok((true, false))).unwrap(),
            Some(AutomaticContent::Empty)
        );
    }

    #[test]
    fn incomplete_automatic_backup_never_sends_copy() {
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let result = automatic_copy_transaction(
                || Ok(None::<(u64, ())>),
                |_| async { panic!("sent Copy despite an unrepresentable clipboard format") },
                |_, _| async { panic!("waited for a copy that was never sent") },
            )
            .await
            .unwrap();
            assert!(result.is_empty());
        });
    }

    #[test]
    fn unanswered_copy_leaves_clipboard_readable_and_identical_text_needs_a_new_revision() {
        let revision = Cell::new(Some(21));
        let read = || Ok(Some(("same text", "<b>same text</b>")));
        assert_eq!(
            read_changed_text::<()>(
                21,
                || revision.get(),
                || panic!("still the original clipboard")
            )
            .unwrap(),
            None
        );
        revision.set(Some(22));
        assert_eq!(
            read_changed_text(21, || revision.get(), read).unwrap(),
            Some((22, ("same text", "<b>same text</b>")))
        );
        assert_eq!(
            read_changed_text(
                21,
                || revision.get(),
                || {
                    revision.set(Some(23));
                    read()
                }
            )
            .unwrap(),
            None
        );
    }

    #[test]
    fn automatic_copy_restores_only_its_own_stale_or_whole_line_reply() {
        assert_eq!(
            automatic_reply(2, Some(2), true, true, false),
            CopyReply::Accept
        );
        assert_eq!(
            automatic_reply(2, Some(2), true, false, false),
            CopyReply::Restore
        );
        assert_eq!(
            automatic_reply(2, Some(2), true, true, true),
            CopyReply::Restore
        );
        for current in [Some(3), None] {
            assert_eq!(
                automatic_reply(2, current, true, false, true),
                CopyReply::Ignore
            );
        }
        assert_eq!(
            automatic_reply(2, Some(2), false, false, false),
            CopyReply::Ignore
        );
    }

    #[test]
    fn only_explicit_editor_line_copy_metadata_rejects_a_fallback_selection() {
        fn pickle(fields: &[(&str, &str)]) -> Vec<u8> {
            let mut payload = (fields.len() as u32).to_le_bytes().to_vec();
            for &(key, value) in fields {
                for field in [key, value] {
                    let units: Vec<_> = field.encode_utf16().collect();
                    payload.extend((units.len() as u32).to_le_bytes());
                    payload.extend(units.into_iter().flat_map(u16::to_le_bytes));
                    payload.resize(payload.len().next_multiple_of(4), 0);
                }
            }
            let mut data = (payload.len() as u32).to_le_bytes().to_vec();
            data.extend(payload);
            data
        }
        let json = r#"{"isFromEmptySelection":true}"#;
        let data = pickle(&[("other", "ignored"), ("vscode-editor-data", json)]);
        assert_eq!(chromium_line_copy(&data), Some(true));
        assert_eq!(chromium_line_copy(&data[..data.len() - 1]), None);
        assert_eq!(chromium_line_copy(&pickle(&[("other", json)])), Some(false));
        assert_eq!(
            chromium_line_copy(&pickle(&[(
                "vscode-editor-data",
                r#"{"isFromEmptySelection":false}"#
            )])),
            Some(false)
        );
        assert_eq!(
            chromium_line_copy(&pickle(&[("vscode-editor-data", "invalid")])),
            None
        );
    }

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
    fn window_and_website_changes_are_checked_at_send_and_reply() {
        use crate::commands::identifier::check_frontmost_context;
        use crate::platform::Website;
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let source = SelectionWindow {
                process: 42,
                window: 1,
            };
            let sibling = SelectionWindow {
                window: 2,
                ..source
            };
            let other_app = SelectionWindow {
                process: 43,
                window: 1,
            };
            let rules = ["https://blocked.example/*".into()];
            let allowed_url = Some("https://allowed.example/");
            for (window, url, allowed) in [
                (Some(source), allowed_url, true),
                (Some(sibling), allowed_url, false),
                (Some(other_app), allowed_url, false),
                (Some(source), Some("https://blocked.example/new-tab"), false),
                (Some(source), None, false),
                (None, allowed_url, false),
            ] {
                for switch_before_send in [true, false] {
                    let focus = Cell::new(Some(source));
                    let page = Cell::new(allowed_url);
                    let valid = || {
                        source_allows_copy(
                            source,
                            || {
                                Some(
                                    check_frontmost_context(
                                        &rules,
                                        || false,
                                        || None,
                                        || Website::browser_document(page.get().map(str::to_owned)),
                                    )
                                    .blocked,
                                )
                            },
                            || focus.get(),
                        )
                    };
                    let (release, wait) = tokio::sync::oneshot::channel();
                    let barrier = Cell::new(Some(wait));
                    let at_barrier = Cell::new(false);
                    let pause = || async {
                        let wait = barrier.take().unwrap();
                        at_barrier.set(true);
                        wait.await.unwrap();
                    };
                    let keys_sent = Cell::new(false);
                    let clipboard = Cell::new("original");
                    let mut copy = std::pin::pin!(automatic_copy_transaction(
                        || Ok(Some((1, clipboard.get()))),
                        |_| async {
                            if switch_before_send {
                                pause().await;
                            }
                            let send = valid();
                            keys_sent.set(send);
                            Ok(send)
                        },
                        |_, backup| async {
                            if !switch_before_send {
                                pause().await;
                            }
                            clipboard.set("late selection");
                            match automatic_reply(2, Some(2), true, valid(), false) {
                                CopyReply::Accept => Ok(clipboard.get().to_owned()),
                                CopyReply::Restore => {
                                    clipboard.set(backup);
                                    Ok(String::new())
                                }
                                CopyReply::Ignore => panic!("no intervening manual copy"),
                            }
                        },
                    ));
                    poll_fn(|cx| {
                        assert!(copy.as_mut().poll(cx).is_pending());
                        if at_barrier.get() {
                            Poll::Ready(())
                        } else {
                            Poll::Pending
                        }
                    })
                    .await;
                    focus.set(window);
                    page.set(url);
                    release.send(()).unwrap();
                    assert_eq!(
                        copy.await.unwrap(),
                        if allowed { "late selection" } else { "" }
                    );
                    assert_eq!(keys_sent.get(), !switch_before_send || allowed);
                    assert_eq!(
                        clipboard.get(),
                        if allowed {
                            "late selection"
                        } else {
                            "original"
                        }
                    );
                }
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
            let revision = Cell::new(1);
            let copied = clipboard_transaction(
                || Ok(Some((state.borrow().manual_copy_version, clipboard.get()))),
                || async {
                    state.borrow_mut().setting_changed();
                    assert_eq!(clipboard.get(), "original");
                    tokio::task::yield_now().await;
                    revision.set(2);
                    clipboard.set("late selection");
                    read_changed_text(1, || Some(revision.get()), || Ok(Some(clipboard.get())))
                },
                |(manual, backup), reply| {
                    let (observed, _) = reply.as_ref().unwrap().unwrap();
                    let state = state.borrow();
                    let action = automatic_reply(
                        observed,
                        Some(revision.get()),
                        state.manual_copy_unchanged(manual),
                        guard.matches(&state),
                        false,
                    );
                    assert_eq!(action, CopyReply::Restore);
                    if action == CopyReply::Restore {
                        clipboard.set(backup);
                    }
                    Ok(())
                },
            )
            .await
            .unwrap();
            assert_eq!(copied, Some((2, "late selection")));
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
                    !state.manual_copy_unchanged(version),
                    "keep the user's copy"
                );
            }
        });
    }

    #[test]
    fn fallback_copy_compensation_is_limited_to_its_setting_and_cache_window() {
        let now = Instant::now();
        let mut state = CopyState {
            recent_selection: Some(("  selected  ".into(), now)),
            ..CopyState::default()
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
