use crate::error::AppError;
use crate::platform::{self, SelectionWindow};
use crate::{CLIPBOARD, COPY_ON_SELECT};
use clipboard_rs::{Clipboard, ClipboardContext, ContentFormat};
use serde::Serialize;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Default)]
struct CopyState {
    epoch: CopyEpoch,
    setting_version: u32,
    manual_copy_version: u64,
    // First mouse press during a sent Copy, before any subsequent clipboard write.
    interrupted_copy: Option<(CopyEpoch, SelectionWindow, u64)>,
    recent_selection: Option<RecentSelection>,
}

/// Text a fallback read copied before restoring the board it had backed up.
struct RecentSelection {
    text: String,
    cached_at: Instant,
    /// Ownership acquired by our restore. Pending or unverified writes cannot
    /// authorize a delayed copy.
    revision: Option<u64>,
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
        self.can_read_on(&SystemBoard)
    }

    fn can_read_on(self, board: &impl AutomaticBoard) -> bool {
        !self.is_automatic()
            || (self.is_current() && board.source_allowed(self) && self.is_current())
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

    pub(crate) fn forget_selection(self) {
        if let Self::Ordinary(_) = self {
            let mut state = COPY_STATE.lock().unwrap_or_else(|e| e.into_inner());
            if self.matches(&state) {
                state.recent_selection = None;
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
        let interrupted = self.interrupted_copy.filter(|&(at, ..)| at == epoch);
        // Without a click, only a preference change or a manual copy (which is never
        // rolled back) cancels the gesture. A non-text reply from the still-focused
        // source is then the answer to our Copy, just like text.
        let mut restore_non_text = allowed && (guard.matches(self) || interrupted.is_none());
        if let Some((_, window, at_click)) = interrupted {
            if at_click != baseline && at_click != revision {
                return None;
            }
            restore_non_text |= allowed && source == window && at_click == revision;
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

    /// Returns the fallback read that finished just before this copy, if any.
    fn manual_copy(&mut self, copy_on_select: bool, now: Instant) -> Option<(CopyGuard, Instant)> {
        self.epoch.0 = self.epoch.0.wrapping_add(1);
        self.manual_copy_version = self.manual_copy_version.wrapping_add(1);
        if copy_on_select {
            return None;
        }
        let cached_at = self.recent_selection.as_ref()?.cached_at;
        (now.duration_since(cached_at) < Duration::from_secs(1))
            .then_some((CopyGuard::Ordinary(self.setting_version), cached_at))
    }

    /// The listener may see a copy only after the target has answered it, so a read's
    /// restore can land on top of the user's copy. The read's selection is written again
    /// only while that restore is still the latest write. A newer revision is another
    /// write, such as the user's copy of a selection extended with the keyboard.
    fn overwritten_selection(
        &self,
        guard: CopyGuard,
        cached_at: Instant,
        current: Option<u64>,
    ) -> Option<&str> {
        let recent = self
            .recent_selection
            .as_ref()
            .filter(|recent| recent.cached_at == cached_at)?;
        (guard.matches(self) && recent.revision.is_some() && recent.revision == current)
            .then_some(recent.text.as_str())
    }
}

pub(crate) fn handle_manual_copy() {
    let pending = COPY_STATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .manual_copy(COPY_ON_SELECT.load(Ordering::Relaxed), Instant::now());
    if let Some((guard, cached_at)) = pending {
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            // Wait for a read still in progress to finish its restore.
            let _transaction = CLIPBOARD_TRANSACTION.lock().await;
            let _ = run(move || {
                let clipboard = CLIPBOARD.lock()?;
                let revision = platform::clipboard_revision();
                // The listener locks the copy state on every copy key, so it is held
                // only to decide, never across clipboard access.
                let text = COPY_STATE
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .overwritten_selection(guard, cached_at, revision)
                    .map(str::to_owned);
                let Some(text) = text else {
                    return Ok(());
                };
                let clipboard = clipboard.as_ref()?;
                if clipboard.get_text().ok().as_deref() != Some(text.as_str()) {
                    platform::write_clipboard_text_if(&text, || {
                        guard.is_current() && platform::clipboard_revision() == revision
                    })?;
                }
                Ok(())
            });
        });
    }
}

/// Number of manual copies observed so far.
pub(super) fn manual_copy_version() -> u64 {
    COPY_STATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .manual_copy_version
}

/// Get clipboard text content.
#[tauri::command]
pub async fn get_clipboard_text() -> Result<String, AppError> {
    run(|| match CLIPBOARD.lock()?.as_ref()?.get_text() {
        Ok(text) => Ok(text),
        Err(_) => Ok(String::new()),
    })
}

/// Set clipboard text content.
#[tauri::command]
pub async fn set_clipboard_text(text: String) -> Result<(), AppError> {
    let _transaction = CLIPBOARD_TRANSACTION.lock().await;
    run(move || Ok(CLIPBOARD.lock()?.as_ref()?.set_text(text)?))
}

/// Set clipboard image content from PNG bytes sent as the raw request body.
#[tauri::command]
pub async fn set_clipboard_image(request: tauri::ipc::Request<'_>) -> Result<(), AppError> {
    let tauri::ipc::InvokeBody::Raw(png) = request.body() else {
        return Err("Expected PNG bytes".into());
    };
    let png = png.clone();
    let _transaction = CLIPBOARD_TRANSACTION.lock().await;
    // the pasteboard keeps PNG data as it is, so it is not decoded and encoded again
    #[cfg(target_os = "macos")]
    {
        let content = clipboard_rs::ClipboardContent::Other("public.png".into(), png);
        run(move || Ok(CLIPBOARD.lock()?.as_ref()?.set(vec![content])?))
    }
    // Windows also needs a bitmap, which clipboard-rs builds from the decoded image
    #[cfg(not(target_os = "macos"))]
    {
        use clipboard_rs::common::RustImage;
        let image = clipboard_rs::RustImageData::from_bytes(&png)?;
        run(move || Ok(CLIPBOARD.lock()?.as_ref()?.set_image(image)?))
    }
}

/// Clear clipboard contents.
#[tauri::command]
pub async fn clear_clipboard() -> Result<(), AppError> {
    let _transaction = CLIPBOARD_TRANSACTION.lock().await;
    run(|| Ok(CLIPBOARD.lock()?.as_ref()?.clear()?))
}

/// Clipboard and focus access for an automatic copy. Production uses the system
/// board; tests drive the same transaction with a board whose writers they control.
trait AutomaticBoard: Clone + Send + 'static {
    /// Handle available while the board is held.
    type Board;
    type Snapshot: Send + 'static;

    /// Run native clipboard work where the platform requires it.
    fn run<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> Result<T, AppError> + Send + 'static,
    ) -> Result<T, AppError>;
    /// Hold the board for one step. Callers lock it before `COPY_STATE`.
    fn hold<T>(
        &self,
        work: impl FnOnce(&Self::Board) -> Result<T, AppError>,
    ) -> Result<T, AppError>;
    fn revision(&self) -> Option<u64>;
    fn snapshot(&self) -> Option<Self::Snapshot>;
    fn observe(board: &Self::Board, expired: bool) -> Result<Observed, AppError>;
    fn restore(snapshot: Self::Snapshot, revision: u64) -> Result<(), AppError>;
    fn source_allowed(&self, guard: CopyGuard) -> bool;
}

#[derive(Clone, Copy)]
struct SystemBoard;

impl AutomaticBoard for SystemBoard {
    type Board = ClipboardContext;
    type Snapshot = platform::ClipboardSnapshot;

    fn run<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> Result<T, AppError> + Send + 'static,
    ) -> Result<T, AppError> {
        run(work)
    }

    fn hold<T>(
        &self,
        work: impl FnOnce(&ClipboardContext) -> Result<T, AppError>,
    ) -> Result<T, AppError> {
        let clipboard = CLIPBOARD.lock()?;
        work(clipboard.as_ref()?)
    }

    fn revision(&self) -> Option<u64> {
        platform::clipboard_revision()
    }

    fn snapshot(&self) -> Option<Self::Snapshot> {
        platform::ClipboardSnapshot::capture()
    }

    fn observe(clipboard: &ClipboardContext, expired: bool) -> Result<Observed, AppError> {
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
    }

    fn restore(snapshot: Self::Snapshot, revision: u64) -> Result<(), AppError> {
        snapshot
            .restore_if(|| platform::clipboard_revision() == Some(revision))
            .map(|_| ())
    }

    fn source_allowed(&self, guard: CopyGuard) -> bool {
        guard.source_allowed()
    }
}

/// Automatic capture leaves existing formats available to Paste while the target
/// processes Copy. A revision change also detects copying the same text twice.
///
/// Returns `None` when the clipboard cannot be backed up. No Copy is sent then, and
/// the caller lets the frontend read the selection as it does with the feature off.
pub(super) async fn capture_automatic_clipboard<F>(
    guard: CopyGuard,
    timeout: Duration,
    send: impl FnOnce(Box<dyn FnOnce() -> bool + Send>) -> F,
) -> Result<Option<String>, AppError>
where
    F: std::future::Future<Output = Result<bool, AppError>>,
{
    automatic_capture(SystemBoard, guard, timeout, send).await
}

enum Backup<S> {
    Cancelled,
    Unavailable,
    Ready {
        baseline: u64,
        manual: u64,
        contents: S,
    },
}

// No clipboard write occurs during the snapshot. `send` receives the final source
// check, which the platform runs after any wait for the input lock.
async fn automatic_capture<B: AutomaticBoard, F>(
    board: B,
    guard: CopyGuard,
    timeout: Duration,
    send: impl FnOnce(Box<dyn FnOnce() -> bool + Send>) -> F,
) -> Result<Option<String>, AppError>
where
    F: std::future::Future<Output = Result<bool, AppError>>,
{
    let _transaction = CLIPBOARD_TRANSACTION.lock().await;
    let reader = board.clone();
    let backup = board.run(move || {
        let manual = {
            let mut state = COPY_STATE.lock().unwrap_or_else(|e| e.into_inner());
            if !guard.matches(&state) {
                return Ok(Backup::Cancelled);
            }
            state.interrupted_copy = None;
            state.manual_copy_version
        };
        let Some(baseline) = reader.revision() else {
            return Ok(Backup::Unavailable);
        };
        let Some(contents) = reader.snapshot() else {
            return Ok(Backup::Unavailable);
        };
        // Another writer changed the board while it was being copied.
        if reader.revision() != Some(baseline) {
            return Ok(Backup::Unavailable);
        }
        Ok(Backup::Ready {
            baseline,
            manual,
            contents,
        })
    })?;
    let (baseline, manual, contents) = match backup {
        Backup::Cancelled => return Ok(Some(String::new())),
        Backup::Unavailable => return Ok(None),
        Backup::Ready {
            baseline,
            manual,
            contents,
        } => (baseline, manual, contents),
    };
    let _keys = super::selection::AutomaticCopyKeys::start();
    let source = board.clone();
    let allowed =
        Box::new(move || guard.can_read_on(&source) && source.revision() == Some(baseline));
    if !send(allowed).await? {
        return Ok(Some(String::new()));
    }
    wait_for_automatic_reply(board, guard, timeout, baseline, manual, contents)
        .await
        .map(Some)
}

async fn wait_for_automatic_reply<B: AutomaticBoard>(
    board: B,
    guard: CopyGuard,
    timeout: Duration,
    baseline: u64,
    manual: u64,
    contents: B::Snapshot,
) -> Result<String, AppError> {
    let deadline = tokio::time::Instant::now() + timeout;
    // The first revision that held a complete reply without text. Text may still
    // arrive. After a cancellation, a later revision belongs to another writer and is
    // never rolled back.
    let mut partial = None;
    loop {
        tokio::time::sleep(Duration::from_millis(5)).await;
        let expired = tokio::time::Instant::now() >= deadline;
        let reader = board.clone();
        let reply = board.run(move || {
            reader.hold(|clipboard| {
                read_changed_text(
                    baseline,
                    expired && cfg!(target_os = "windows"),
                    || reader.revision(),
                    || B::observe(clipboard, expired).map(Some),
                )
            })
        })?;
        match reply {
            Some((revision, Observed::Partial)) => {
                partial.get_or_insert(revision);
            }
            Some((revision, Observed::Final(content))) => {
                let superseded = partial.is_some_and(|first| first != revision);
                let decider = board.clone();
                return board.run(move || {
                    let allowed = decider.source_allowed(guard);
                    decider.hold(|_| {
                        let state = COPY_STATE.lock().unwrap_or_else(|e| e.into_inner());
                        let source_current = allowed && guard.matches(&state);
                        let Some(text) =
                            state.reply_selection(guard, baseline, revision, allowed, content)
                        else {
                            return Ok(String::new());
                        };
                        Ok(
                            match automatic_reply(
                                revision,
                                decider.revision(),
                                state.manual_copy_unchanged(manual),
                                source_current,
                                text.is_empty(),
                                superseded,
                            ) {
                                CopyReply::Accept => text,
                                CopyReply::Ignore => String::new(),
                                CopyReply::Restore => {
                                    B::restore(contents, revision)?;
                                    String::new()
                                }
                            },
                        )
                    })
                });
            }
            Some((_, Observed::Waiting)) | None => (),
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

/// A changed board as seen by one consistent read.
#[derive(Debug, PartialEq, Eq)]
enum Observed {
    /// An empty board before the timeout, or text that cannot be read.
    Waiting,
    /// A written reply without text. Text may still follow before the timeout.
    Partial,
    Final(AutomaticContent),
}

fn read_automatic_content(
    text: Option<String>,
    expired: bool,
    is_line_copy: impl FnOnce() -> bool,
    formats: impl FnOnce() -> Result<(bool, bool), AppError>,
) -> Result<Observed, AppError> {
    if let Some(text) = text {
        if !text.is_empty() {
            return Ok(Observed::Final(if is_line_copy() {
                AutomaticContent::Empty
            } else {
                AutomaticContent::Text(text)
            }));
        }
        return Ok(if expired {
            Observed::Final(AutomaticContent::Empty)
        } else {
            Observed::Waiting
        });
    }
    // A target can publish an image or clear the board before adding its text.
    let (empty, has_text) = match formats() {
        Ok(formats) => formats,
        // Another process may still hold the board open while it writes.
        Err(_) if !expired => return Ok(Observed::Waiting),
        Err(error) => return Err(error),
    };
    Ok(if has_text {
        Observed::Waiting // An unreadable text representation is not a confirmed non-text reply.
    } else if empty && expired {
        Observed::Final(AutomaticContent::Empty)
    } else if empty {
        Observed::Waiting
    } else if expired {
        Observed::Final(AutomaticContent::NonText)
    } else {
        Observed::Partial
    })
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
    superseded: bool,
) -> CopyReply {
    if current != Some(observed) || !same_manual_copy {
        CopyReply::Ignore
    } else if source_allowed && !empty_selection {
        CopyReply::Accept
    } else if superseded && !source_allowed {
        // Once the gesture is cancelled, only the reply already seen can be our Copy's.
        // A current source may still publish its reply again.
        CopyReply::Ignore
    } else {
        CopyReply::Restore
    }
}

fn read_changed_text<T>(
    baseline: u64,
    request_delayed: bool,
    revision: impl Fn() -> Option<u64>,
    mut read: impl FnMut() -> Result<Option<T>, AppError>,
) -> Result<Option<(u64, T)>, AppError> {
    if request_delayed && revision() == Some(baseline) {
        // A final request can cause the Windows owner to render its reply. Only
        // accept data read under a confirmed new sequence below.
        let _ = read();
    }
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

/// A delayed format or manual copy can change the board during capture. AppKit
/// also allows the same owner to change its text without changing the revision.
fn stable_snapshot<T>(
    stamp: impl Fn() -> ReadStart,
    read_text: Option<impl Fn() -> Result<String, AppError>>,
    capture: impl Fn() -> Result<T, AppError>,
) -> Result<(T, ReadStart, Option<Arc<str>>), AppError> {
    for _ in 0..3 {
        let before = stamp();
        let text = read_text.as_ref().map(|read| read()).transpose()?;
        let snapshot = capture();
        if stamp() != before {
            continue;
        }
        if let (Some(read), Some(original)) = (&read_text, &text) {
            if read()? != *original || stamp() != before {
                continue;
            }
        }
        return Ok((snapshot?, before, text.map(Into::into)));
    }
    Err("Clipboard kept changing during backup".into())
}

fn backup(
    clipboard: &ClipboardContext,
) -> Result<(platform::ClipboardSnapshot, ReadStart, Option<Arc<str>>), AppError> {
    stable_snapshot(
        ReadStart::sample,
        cfg!(target_os = "macos").then_some(|| match clipboard.get_text() {
            Ok(text) => Ok(text),
            Err(error) if clipboard.has(ContentFormat::Text) => Err(error.into()),
            Err(_) => Ok(String::new()),
        }),
        platform::ClipboardSnapshot::capture_available,
    )
}

/// Capture the paste anchor while holding the transaction, then publish the
/// temporary text and restore only while that write still owns the board.
pub(super) async fn with_paste_clipboard<A, F, Fut>(
    text: String,
    keep: bool,
    anchor: impl FnOnce() -> A,
    paste: F,
) -> Result<(), AppError>
where
    F: FnOnce(A, Option<u64>) -> Fut,
    Fut: std::future::Future<Output = Result<(), AppError>>,
{
    let _transaction = CLIPBOARD_TRANSACTION.lock().await;
    let anchor = anchor();
    let (saved, pasted) = run(move || {
        if keep {
            return Ok((None, platform::write_clipboard_text_if(&text, || true)?));
        }
        let clipboard = CLIPBOARD.lock()?;
        let clipboard = clipboard.as_ref()?;
        let (snapshot, stamp, old_text) = backup(clipboard)?;
        let mut allowed = false;
        let pasted = platform::write_clipboard_text_if(&text, || {
            allowed =
                same_owner_text(clipboard, old_text.as_deref()) && stamp == ReadStart::sample();
            allowed
        })?;
        if !allowed {
            return Err("Clipboard changed before paste".into());
        }
        Ok((Some((snapshot, stamp.manual, text)), pasted))
    })?;
    let result = paste(anchor, pasted).await;
    if let Some((snapshot, manual, temporary_text)) = saved {
        run(move || {
            let clipboard = CLIPBOARD.lock()?;
            let clipboard = clipboard.as_ref()?;
            snapshot.restore_if(|| {
                same_owner_text(clipboard, Some(&temporary_text))
                    && paste_restores_backup(
                        manual_copy_version() != manual,
                        pasted,
                        platform::clipboard_revision(),
                    )
            })?;
            Ok(())
        })?;
    }
    result
}

fn paste_restores_backup(manual_copy: bool, pasted: Option<u64>, current: Option<u64>) -> bool {
    pasted == current && (pasted.is_some() || !manual_copy)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct ReadStart {
    manual: u64,
    revision: Option<u64>,
}

impl ReadStart {
    fn sample() -> Self {
        Self {
            revision: platform::clipboard_revision(),
            manual: manual_copy_version(),
        }
    }

    pub(super) fn now() -> Self {
        // Count keys immediately, including while waiting for the macOS main thread.
        let manual = manual_copy_version();
        let revision = run(|| Ok(platform::clipboard_revision())).unwrap_or(None);
        Self { manual, revision }
    }

    fn manual_copies_since(self, baseline: Option<u64>, at_backup: u64) -> u64 {
        if baseline.is_some() && baseline == self.revision {
            self.manual
        } else {
            at_backup
        }
    }
}

// Win32 guards the sequence number with OpenClipboard. AppKit owners can also
// change text in place without incrementing changeCount.
fn same_owner_text(_clipboard: &ClipboardContext, _expected: Option<&str>) -> bool {
    #[cfg(target_os = "macos")]
    {
        _expected.is_none_or(|expected| match _clipboard.get_text() {
            Ok(text) => text == expected,
            Err(_) => expected.is_empty() && !_clipboard.has(ContentFormat::Text),
        })
    }
    #[cfg(target_os = "windows")]
    {
        true
    }
}

pub(super) async fn read_clipboard_selection(
    guard: CopyGuard,
    start: ReadStart,
    timeout_ms: u64,
    send: impl FnOnce(),
) -> Result<String, AppError> {
    clipboard_transaction(async move {
        let (snapshot, baseline, old_text) = run(|| {
            let clipboard = CLIPBOARD.lock()?;
            let clipboard = clipboard.as_ref()?;
            let (snapshot, baseline, old_text) = backup(clipboard)?;
            if baseline.revision.is_none() {
                clipboard.clear()?;
            }
            Ok((snapshot, baseline, old_text))
        })?;
        let manual = start.manual_copies_since(baseline.revision, baseline.manual);
        send();
        let mut observed = None;
        let text = super::selection::wait_for_copied_text(
            timeout_ms,
            old_text.is_some(),
            |probe_unchanged| {
                let (text, revision) =
                    get_copied_text(baseline.revision, old_text.clone(), probe_unchanged)?;
                observed = revision;
                Ok(text)
            },
            || guard.can_read(),
        )
        .await;
        run(move || {
            let clipboard = CLIPBOARD.lock()?;
            let clipboard = clipboard.as_ref()?;
            let current = platform::clipboard_revision();
            let kept_board = baseline.revision.is_some();
            let written = !text.is_empty()
                || if kept_board {
                    current.is_some_and(|r| Some(r) != baseline.revision)
                        || !same_owner_text(clipboard, old_text.as_deref())
                } else {
                    clipboard
                        .available_formats()
                        .map_or(true, |formats| !formats.is_empty())
                };
            let expected = if text.is_empty() { current } else { observed };
            finish_read(
                &COPY_STATE,
                guard,
                manual,
                kept_board,
                written,
                &text,
                || {
                    // Check again after the native backup has prepared its data for writing.
                    snapshot.restore_if(|| {
                        (text.is_empty() || same_owner_text(clipboard, Some(&text)))
                            && restores_backup(kept_board, written, manual_copy_version() != manual)
                            && expected == platform::clipboard_revision()
                    })
                },
            )?;
            Ok(text)
        })
    })
    .await
}

fn get_copied_text(
    baseline: Option<u64>,
    old_text: Option<Arc<str>>,
    probe_unchanged: bool,
) -> Result<(String, Option<u64>), AppError> {
    run(move || {
        read_copy_reply(
            baseline,
            old_text.as_deref(),
            probe_unchanged,
            platform::clipboard_revision,
            || Ok(CLIPBOARD.lock()?.as_ref()?.get_text().unwrap_or_default()),
        )
    })
}

fn read_copy_reply(
    baseline: Option<u64>,
    original: Option<&str>,
    probe_unchanged: bool,
    revision: impl Fn() -> Option<u64>,
    read_text: impl Fn() -> Result<String, AppError>,
) -> Result<(String, Option<u64>), AppError> {
    let mut before = revision();
    if !probe_unchanged && baseline.is_some() && before == baseline {
        return Ok((String::new(), None));
    }
    // GetClipboardData can itself render delayed text and advance the Windows
    // sequence. Read again under the new revision, including on the last poll.
    for _ in 0..2 {
        let text = read_text()?;
        let after = revision();
        if before == after {
            if reply_written(baseline, after, original, &text) {
                return Ok((text, after));
            }
            break;
        }
        before = after;
    }
    Ok((String::new(), None))
}

fn finish_read(
    state: &Mutex<CopyState>,
    guard: CopyGuard,
    manual: u64,
    kept_board: bool,
    written: bool,
    text: &str,
    restore: impl FnOnce() -> Result<Option<u64>, AppError>,
) -> Result<(), AppError> {
    let cached_at = Instant::now();
    {
        let mut state = state.lock().unwrap_or_else(|e| e.into_inner());
        if !restores_backup(kept_board, written, !state.manual_copy_unchanged(manual)) {
            return Ok(());
        }
        if !text.is_empty() && guard.matches(&state) {
            state.recent_selection = Some(RecentSelection {
                text: text.to_owned(),
                cached_at,
                revision: None,
            });
        }
    }
    let restored = restore();
    let mut state = state.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(mut recent) = state
        .recent_selection
        .take_if(|recent| recent.cached_at == cached_at)
    {
        if let Ok(Some(revision)) = restored {
            recent.revision = Some(revision);
            state.recent_selection = Some(recent);
        }
    }
    restored.map(|_| ())
}

fn reply_written(
    baseline: Option<u64>,
    current: Option<u64>,
    original: Option<&str>,
    text: &str,
) -> bool {
    baseline.is_none()
        || current.is_some_and(|r| Some(r) != baseline)
        || original.is_some_and(|old| text != old)
}

fn restores_backup(kept_board: bool, written: bool, manual_copy: bool) -> bool {
    if written {
        !manual_copy
    } else {
        !kept_board
    }
}

static CLIPBOARD_TRANSACTION: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Hold the transaction across the target application's asynchronous copy or paste.
/// Native clipboard access still runs on the platform thread in each callback.
async fn clipboard_transaction<T>(operation: impl std::future::Future<Output = T>) -> T {
    let _transaction = CLIPBOARD_TRANSACTION.lock().await;
    operation.await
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

/// Serializes tests that change the process-wide copy state or setting.
#[cfg(test)]
pub(crate) static COPY_STATE_TEST: Mutex<()> = Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;

    use crate::commands::selection::wait_for_copied_text;
    use std::cell::{Cell, RefCell};
    use std::future::{poll_fn, Future};
    use std::sync::Arc;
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
                        false,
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
        assert_eq!(image(false), Observed::Partial);
        assert_eq!(image(true), Observed::Final(AutomaticContent::NonText));
        assert_eq!(
            AutomaticContent::NonText.selection(true),
            Some(String::new())
        );
        assert_eq!(AutomaticContent::NonText.selection(false), None);
        assert_eq!(
            read_automatic_content(
                Some("late text".into()),
                false,
                || false,
                || panic!("text is available")
            )
            .unwrap(),
            Observed::Final(AutomaticContent::Text("late text".into())),
        );
        assert_eq!(
            read_automatic_content(None, true, || false, || Ok((false, true))).unwrap(),
            Observed::Waiting
        );
        assert_eq!(
            read_automatic_content(None, true, || false, || Ok((true, false))).unwrap(),
            Observed::Final(AutomaticContent::Empty)
        );
        // A writer that still holds the board open is not an error until the timeout.
        let busy = |expired| {
            read_automatic_content(None, expired, || false, || Err("board is open".into()))
        };
        assert_eq!(busy(false).unwrap(), Observed::Waiting);
        assert!(busy(true).is_err());
    }

    #[test]
    fn a_superseded_gesture_never_backs_up_or_sends_copy() {
        let _state = lock_copy_state();
        let source = window(1);
        let board = FakeBoard::new(ORIGINAL, || true);
        let stale = gesture(source);
        let _newer = gesture(source);
        let result = block_on(automatic_capture(
            board.clone(),
            stale,
            TIMEOUT,
            |_| async { panic!("sent Copy for a superseded gesture") },
        ));
        assert_eq!(result.unwrap().as_deref(), Some(""));
        assert_eq!(board.items(), ORIGINAL);
    }

    #[test]
    fn a_board_that_cannot_be_backed_up_never_sends_copy_and_reports_the_capture_unavailable() {
        let _state = lock_copy_state();
        let source = window(1);
        for failure in [BackupMode::Refused, BackupMode::ChangedDuringCopy] {
            let board = FakeBoard::new(ORIGINAL, || true).with_backup(failure);
            let guard = gesture(source);
            let result = block_on(automatic_capture(
                board.clone(),
                guard,
                TIMEOUT,
                |_| async { panic!("sent Copy without a complete backup") },
            ));
            assert_eq!(result.unwrap(), None);
            assert_eq!(board.items(), board.expected_after_backup());
        }
    }

    #[test]
    fn unanswered_copy_leaves_clipboard_readable_and_identical_text_needs_a_new_revision() {
        let revision = Cell::new(Some(21));
        let read = || Ok(Some(("same text", "<b>same text</b>")));
        assert_eq!(
            read_changed_text::<()>(
                21,
                false,
                || revision.get(),
                || panic!("still the original clipboard")
            )
            .unwrap(),
            None
        );
        revision.set(Some(22));
        assert_eq!(
            read_changed_text(21, false, || revision.get(), read).unwrap(),
            Some((22, ("same text", "<b>same text</b>")))
        );
        assert_eq!(
            read_changed_text(
                21,
                false,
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
    fn final_automatic_probe_only_accepts_a_rendered_new_revision() {
        let revision = Cell::new(Some(4));
        let reads = Cell::new(0);
        let result = read_changed_text(
            4,
            true,
            || revision.get(),
            || {
                reads.set(reads.get() + 1);
                if revision.replace(Some(5)) == Some(4) {
                    return Ok(Some("unconfirmed"));
                }
                Ok(Some("selection"))
            },
        )
        .unwrap();
        assert_eq!(result, Some((5, "selection")));
        assert_eq!(reads.get(), 2);
        assert_eq!(
            read_changed_text(5, true, || revision.get(), || Ok(Some("old text"))).unwrap(),
            None
        );
    }

    #[test]
    fn automatic_copy_restores_only_its_own_stale_or_whole_line_reply() {
        assert_eq!(
            automatic_reply(2, Some(2), true, true, false, false),
            CopyReply::Accept
        );
        assert_eq!(
            automatic_reply(2, Some(2), true, false, false, false),
            CopyReply::Restore
        );
        assert_eq!(
            automatic_reply(2, Some(2), true, true, true, false),
            CopyReply::Restore
        );
        for current in [Some(3), None] {
            assert_eq!(
                automatic_reply(2, current, true, false, true, false),
                CopyReply::Ignore
            );
        }
        assert_eq!(
            automatic_reply(2, Some(2), false, false, false, false),
            CopyReply::Ignore
        );
        // After a cancellation, a revision after an already seen reply is never
        // rolled back, but the source's own text may still complete an image reply.
        assert_eq!(
            automatic_reply(3, Some(3), true, false, false, true),
            CopyReply::Ignore
        );
        assert_eq!(
            automatic_reply(3, Some(3), true, true, false, true),
            CopyReply::Accept
        );
        // A current source that publishes its reply again is still rolled back.
        assert_eq!(
            automatic_reply(3, Some(3), true, true, true, true),
            CopyReply::Restore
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
            let mut first = std::pin::pin!(clipboard_transaction(async {
                let backup = clipboard.replace(vec!["temporary paste"]);
                wait.await.unwrap();
                clipboard.replace(backup);
            }));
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
            let mut second = std::pin::pin!(clipboard_transaction(async {
                let backup = clipboard.replace(vec!["second selection"]);
                clipboard.replace(backup);
            }));
            poll_fn(|cx| {
                assert!(second.as_mut().poll(cx).is_pending());
                Poll::Ready(())
            })
            .await;
            assert_eq!(*clipboard.borrow(), ["temporary paste"]);
            release.send(()).unwrap();
            first.await;
            second.await;
            assert_eq!(*clipboard.borrow(), original);
        });
    }

    #[test]
    fn window_and_website_changes_are_checked_at_send_and_reply() {
        use crate::commands::identifier::check_frontmost_context;
        use crate::platform::Website;
        let _state = lock_copy_state();
        let source = window(1);
        let sibling = window(2);
        let other_app = SelectionWindow {
            process: 43,
            window: 1,
        };
        for (switch_to, url, allowed) in [
            (Some(source), ALLOWED_PAGE, true),
            (Some(sibling), ALLOWED_PAGE, false),
            (Some(other_app), ALLOWED_PAGE, false),
            (Some(source), Some("https://blocked.example/new-tab"), false),
            (Some(source), None, false),
            (None, ALLOWED_PAGE, false),
        ] {
            for switch_before_send in [true, false] {
                let focus = Arc::new(Mutex::new(Some(source)));
                let page = Arc::new(Mutex::new(ALLOWED_PAGE));
                let board = FakeBoard::new(ORIGINAL, {
                    let (focus, page) = (focus.clone(), page.clone());
                    move || {
                        source_allows_copy(
                            source,
                            || {
                                let page = page.lock().unwrap().map(str::to_owned);
                                let rules = ["https://blocked.example/*".to_owned()];
                                let context = check_frontmost_context(
                                    &rules,
                                    || false,
                                    || None,
                                    || Website::browser_document(page),
                                );
                                Some(context.blocked)
                            },
                            || *focus.lock().unwrap(),
                        )
                    }
                });
                let switch = || {
                    *focus.lock().unwrap() = switch_to;
                    *page.lock().unwrap() = url;
                };
                let guard = gesture(source);
                let keys_sent = Cell::new(false);
                let (sent, copy_sent) = tokio::sync::oneshot::channel();
                let result = block_on(async {
                    let capture = automatic_capture(board.clone(), guard, TIMEOUT, |allowed| {
                        if switch_before_send {
                            switch();
                        }
                        let send = allowed();
                        keys_sent.set(send);
                        let _ = sent.send(send);
                        async move { Ok(send) }
                    });
                    let source_app = async {
                        if copy_sent.await.unwrap() {
                            if !switch_before_send {
                                switch();
                            }
                            board.write(&[("text", "late selection")]);
                        }
                    };
                    tokio::join!(capture, source_app).0
                });
                assert_eq!(
                    result.unwrap().as_deref(),
                    Some(if allowed { "late selection" } else { "" })
                );
                assert_eq!(keys_sent.get(), !switch_before_send || allowed);
                assert_eq!(
                    board.items(),
                    if allowed {
                        vec![("text", "late selection")]
                    } else {
                        ORIGINAL.to_vec()
                    }
                );
            }
        }
    }

    #[test]
    fn disabling_after_copy_was_sent_rolls_back_text_and_image_replies() {
        let _state = lock_copy_state();
        let source = window(1);
        for reply in [&[("text", "late selection")][..], IMAGE] {
            let board = FakeBoard::new(ORIGINAL, || true);
            let guard = gesture(source);
            let result = run_capture(&board, guard, async {
                // The real settings command, as the preference toggle invokes it.
                crate::commands::set_copy_on_select(false).unwrap();
                board.write(reply);
            });
            crate::commands::set_copy_on_select(true).unwrap();
            assert_eq!(result.unwrap().as_deref(), Some(""));
            assert_eq!(
                board.items(),
                ORIGINAL,
                "reply {reply:?} was left on the board"
            );
        }
    }

    #[test]
    fn a_cancelled_capture_never_rolls_back_a_write_after_its_reply() {
        let _state = lock_copy_state();
        let source = window(1);
        // The click comes before the source answers with an image only. TextGO sees
        // that reply; a later image with text and private data belongs to another app.
        let board = FakeBoard::new(ORIGINAL, || true);
        let guard = gesture(source);
        let result = run_capture(&board, guard, async {
            click(&board, source);
            let reply = board.write(IMAGE);
            board.observed(reply).await;
            board.write(MIXED);
        });
        assert_eq!(result.unwrap().as_deref(), Some(""));
        assert_eq!(board.items(), MIXED);

        // The reply can land and be replaced between two polls. The click recorded
        // the reply's revision, so the newer item is still not TextGO's to roll back.
        let board = FakeBoard::new(ORIGINAL, || true);
        let guard = gesture(source);
        let result = run_capture(&board, guard, async {
            board.write(IMAGE);
            click(&board, source);
            board.write(MIXED);
        });
        assert_eq!(result.unwrap().as_deref(), Some(""));
        assert_eq!(board.items(), MIXED);

        // A click after the image reply still rolls back exactly that reply.
        let board = FakeBoard::new(ORIGINAL, || true);
        let guard = gesture(source);
        let result = run_capture(&board, guard, async {
            let reply = board.write(IMAGE);
            board.observed(reply).await;
            click(&board, source);
        });
        assert_eq!(result.unwrap().as_deref(), Some(""));
        assert_eq!(board.items(), ORIGINAL);
    }

    #[test]
    fn a_current_source_that_publishes_its_image_reply_twice_is_still_rolled_back() {
        let _state = lock_copy_state();
        let board = FakeBoard::new(ORIGINAL, || true);
        let guard = gesture(window(1));
        let result = run_capture(&board, guard, async {
            let reply = board.write(IMAGE);
            board.observed(reply).await;
            board.write(IMAGE); // the same reply under a new revision
        });
        assert_eq!(result.unwrap().as_deref(), Some(""));
        assert_eq!(board.items(), ORIGINAL);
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
                    false,
                    |_| Ok("keyboard selection".into()),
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

    fn restored_selection(text: &str, cached_at: Instant, revision: Option<u64>) -> CopyState {
        CopyState {
            recent_selection: Some(RecentSelection {
                text: text.into(),
                cached_at,
                revision,
            }),
            ..CopyState::default()
        }
    }

    #[test]
    fn fallback_copy_compensation_is_limited_to_its_setting_and_cache_window() {
        let now = Instant::now();
        let mut state = restored_selection("  selected  ", now, Some(4));
        let ordinary = CopyGuard::Ordinary(state.setting_version);
        let (pending, cached_at) = state
            .manual_copy(false, now + Duration::from_millis(999))
            .unwrap();
        assert_eq!(
            state.overwritten_selection(pending, cached_at, Some(4)),
            Some("  selected  ")
        );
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
        assert_eq!(
            state.overwritten_selection(pending, cached_at, Some(4)),
            None
        );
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

    #[test]
    fn compensation_never_overwrites_a_newer_copy() {
        let now = Instant::now();
        // The read restored revision 4. A late-observed copy was answered before the
        // restore, so the restore is still the latest write and the selection returns.
        let state = restored_selection("word", now, Some(4));
        let guard = CopyGuard::Ordinary(state.setting_version);
        assert_eq!(
            state.overwritten_selection(guard, now, Some(4)),
            Some("word")
        );
        // The user extended the selection with the keyboard and copied it, or another
        // read ran: the board moved on and keeps that newer copy.
        assert_eq!(state.overwritten_selection(guard, now, Some(5)), None);
        assert_eq!(state.overwritten_selection(guard, now, None), None);
        // A copy observed before a newer read finished belongs to an older restore.
        let later = now + Duration::from_millis(1);
        assert_eq!(state.overwritten_selection(guard, later, Some(4)), None);
        // Without proof of our own write there is nothing safe to compensate.
        let state = restored_selection("word", now, None);
        assert_eq!(state.overwritten_selection(guard, now, Some(9)), None);
    }

    #[test]
    fn fallback_accepts_new_revisions_and_in_place_text_but_ignores_the_original() {
        assert!(
            !reply_written(Some(3), Some(3), Some("old"), "old"),
            "the backed-up board itself"
        );
        assert!(
            !reply_written(Some(3), None, Some("old"), "old"),
            "an unknown revision is not a reply"
        );
        assert!(reply_written(Some(3), Some(4), None, "old"));
        assert!(reply_written(Some(3), Some(3), Some("old"), "selected"));
        assert!(
            reply_written(None, None, None, "selected"),
            "only the reply can add text to a cleared board"
        );
    }

    #[test]
    fn windows_waits_for_a_revision_and_requests_delayed_text_at_timeout() {
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            // An eager copy publishes on poll 3. A delayed copy publishes on the
            // first GetClipboardData. An unanswered copy leaves the old board intact.
            for (eager, delayed, expected_polls, expected_reads) in [
                (true, false, 3, 1),
                (false, true, 10, 2),
                (false, false, 10, 1),
            ] {
                let sequence = Cell::new(7);
                let mut polls = 0;
                let reads = Cell::new(0);
                let text = wait_for_copied_text(
                    50,
                    false,
                    |probe| {
                        polls += 1;
                        if eager && polls == 3 {
                            sequence.set(8);
                        }
                        let (text, observed) = read_copy_reply(
                            Some(7),
                            None,
                            probe,
                            || Some(sequence.get()),
                            || {
                                reads.set(reads.get() + 1);
                                if sequence.get() == 8 {
                                    return Ok("selection".into());
                                }
                                assert_eq!(
                                    polls, 10,
                                    "opened an unchanged Windows clipboard too early"
                                );
                                if delayed {
                                    sequence.set(8);
                                }
                                Ok("original".into())
                            },
                        )?;
                        if !text.is_empty() {
                            assert_eq!(observed, Some(8));
                        }
                        Ok(text)
                    },
                    || true,
                )
                .await;
                assert_eq!(text, if eager || delayed { "selection" } else { "" });
                assert_eq!((polls, reads.get()), (expected_polls, expected_reads));
            }
        });
    }

    #[test]
    fn fallback_restore_keeps_a_manual_copy_but_never_an_unanswered_cleared_board() {
        for kept_board in [true, false] {
            // The target or the user wrote: restore unless the user copied meanwhile.
            assert!(restores_backup(kept_board, true, false));
            assert!(!restores_backup(kept_board, true, true));
        }
        for manual_copy in [true, false] {
            // An untouched board still holds every original format, including those
            // the backup cannot hold. A cleared one must get the backup back even
            // after a copy that wrote nothing.
            assert!(!restores_backup(true, false, manual_copy));
            assert!(restores_backup(false, false, manual_copy));
        }
    }

    #[test]
    fn copies_count_from_the_read_start_until_the_board_changes_before_the_backup() {
        let start = ReadStart {
            manual: 3,
            revision: Some(10),
        };
        // A copy seen before the backup but not yet written still keeps the board.
        assert_eq!(start.manual_copies_since(Some(10), 4), 3);
        // A write before the backup is part of it, so the restore must bring it back.
        assert_eq!(start.manual_copies_since(Some(11), 4), 4);
        assert_eq!(start.manual_copies_since(None, 4), 4);
        let unknown = ReadStart {
            manual: 3,
            revision: None,
        };
        assert_eq!(unknown.manual_copies_since(None, 4), 4);
    }

    #[test]
    fn a_write_during_backup_retries_the_text_formats_and_revision_together() {
        for (changed_revision, changed_manual, changed_text) in [
            (true, false, false),
            (false, true, false),
            (false, false, true),
        ] {
            let copied = Cell::new(false);
            let stamp = || ReadStart {
                revision: Some(u64::from(copied.get() && changed_revision)),
                manual: u64::from(copied.get() && changed_manual),
            };
            let text = || {
                if copied.get() && changed_text {
                    "new"
                } else {
                    "old"
                }
            };
            let (formats, saved, plain) =
                stable_snapshot(stamp, Some(|| Ok(text().into())), || {
                    let old = !copied.replace(true);
                    Ok(if old { "old formats" } else { "new formats" })
                })
                .unwrap();
            assert_eq!(formats, "new formats");
            assert!(saved == stamp());
            assert_eq!(plain.as_deref(), Some(text()));
        }
    }

    #[test]
    fn a_copy_landing_during_restore_does_not_authorize_compensation() {
        let state = Mutex::new(CopyState::default());
        let guard = CopyGuard::Ordinary(0);
        let current = Cell::new(2);
        let mut pending = None;
        finish_read(&state, guard, 0, true, true, "short", || {
            current.set(3); // The restore took ownership.
            let owned = current.get();
            pending = state.lock().unwrap().manual_copy(false, Instant::now());
            current.set(4); // The target finished copying the extended selection.
            Ok(Some(owned))
        })
        .unwrap();
        let (pending, at) = pending.unwrap();
        assert_eq!(
            state
                .lock()
                .unwrap()
                .overwritten_selection(pending, at, Some(current.get())),
            None
        );
    }

    #[test]
    fn a_finished_read_records_its_restore_for_compensation() {
        let finish = |state: &Mutex<CopyState>, manual, written, text: &str, restore| {
            let guard = CopyGuard::Ordinary(0);
            let restored = Cell::new(false);
            let result = finish_read(state, guard, manual, true, written, text, || {
                restored.set(true);
                restore
            });
            (result.is_ok(), restored.get())
        };
        let recent = |state: &Mutex<CopyState>| {
            let state = state.lock().unwrap();
            state
                .recent_selection
                .as_ref()
                .map(|recent| (recent.text.clone(), recent.revision))
        };

        let state = Mutex::new(CopyState::default());
        assert_eq!(finish(&state, 0, true, "word", Ok(Some(5))), (true, true));
        assert_eq!(recent(&state), Some(("word".into(), Some(5))));

        // A failed restore left the reply on the board.
        let state = Mutex::new(CopyState::default());
        assert_eq!(
            finish(&state, 0, true, "word", Err("busy".into())),
            (false, true)
        );
        assert_eq!(recent(&state), None);

        // The user copied during the read: the board is theirs, nothing to compensate.
        let state = Mutex::new(CopyState {
            manual_copy_version: 1,
            ..CopyState::default()
        });
        assert_eq!(finish(&state, 0, true, "word", Ok(Some(5))), (true, false));
        assert_eq!(recent(&state), None);

        // Nothing written: the kept board is left alone.
        let state = Mutex::new(CopyState::default());
        assert_eq!(finish(&state, 0, false, "", Ok(Some(5))), (true, false));

        // A preference change during the read still restores but caches nothing.
        let state = Mutex::new(CopyState {
            setting_version: 1,
            ..CopyState::default()
        });
        assert_eq!(finish(&state, 0, true, "word", Ok(Some(5))), (true, true));
        assert_eq!(recent(&state), None);
    }

    #[test]
    fn paste_restore_yields_only_to_a_copy_that_replaced_the_pasted_text() {
        assert!(paste_restores_backup(false, Some(7), Some(7)));
        assert!(paste_restores_backup(false, None, None));
        assert!(!paste_restores_backup(false, Some(7), Some(8)));
        assert!(!paste_restores_backup(false, None, Some(8)));
        // The user's copy wrote nothing, or has not written yet: the board still holds
        // only the pasted text.
        assert!(paste_restores_backup(true, Some(7), Some(7)));
        // The user's copy replaced the pasted text.
        assert!(!paste_restores_backup(true, Some(7), Some(8)));
        // Without revisions, a manual copy keeps the board as before.
        assert!(!paste_restores_backup(true, Some(7), None));
        assert!(!paste_restores_backup(true, None, Some(7)));
    }

    const TIMEOUT: Duration = Duration::from_millis(250);
    const ALLOWED_PAGE: Option<&str> = Some("https://allowed.example/");
    type Items = Vec<(&'static str, &'static str)>;
    const ORIGINAL: &[(&str, &str)] = &[
        ("text", "original"),
        ("rtf", "{\\rtf1 original}"),
        ("private", "editor data"),
    ];
    const IMAGE: &[(&str, &str)] = &[("png", "selected picture")];
    const MIXED: &[(&str, &str)] = &[
        ("png", "newer picture"),
        ("text", "new caption"),
        ("private", "newer data"),
    ];

    fn window(window: isize) -> SelectionWindow {
        SelectionWindow { process: 7, window }
    }

    /// Enable copy on select for one test. The setting is reset before the lock is released.
    fn lock_copy_state() -> (Enabled, std::sync::MutexGuard<'static, ()>) {
        let lock = COPY_STATE_TEST.lock().unwrap_or_else(|e| e.into_inner());
        crate::commands::set_copy_on_select(true).unwrap();
        (Enabled, lock)
    }

    /// Leaves the process-wide setting off for the other tests.
    struct Enabled;
    impl Drop for Enabled {
        fn drop(&mut self) {
            let _ = crate::commands::set_copy_on_select(false);
        }
    }

    /// The gesture a mouse release starts.
    fn gesture(source: SelectionWindow) -> CopyGuard {
        CopyGuard::Automatic(CopyEpoch::begin_mouse_selection().unwrap(), source)
    }

    /// What a mouse press records while Copy is in flight (`begin_mouse_press`
    /// reads the focused window and revision from the platform).
    fn click(board: &FakeBoard, focused: SelectionWindow) {
        COPY_STATE
            .lock()
            .unwrap()
            .advance_gesture(Some((focused, board.revision().unwrap())));
    }

    fn block_on<T>(future: impl Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap()
            .block_on(future)
    }

    /// Run a capture whose Copy the source receives; `after_copy` plays the source
    /// and other applications once the keys were sent.
    fn run_capture(
        board: &FakeBoard,
        guard: CopyGuard,
        after_copy: impl Future<Output = ()>,
    ) -> Result<Option<String>, AppError> {
        let (sent, copy_sent) = tokio::sync::oneshot::channel();
        block_on(async {
            let capture = automatic_capture(board.clone(), guard, TIMEOUT, |allowed| {
                let send = allowed();
                let _ = sent.send(send);
                async move { Ok(send) }
            });
            let others = async {
                assert!(copy_sent.await.unwrap(), "Copy was not sent");
                after_copy.await;
            };
            tokio::join!(capture, others).0
        })
    }

    #[derive(Clone, Copy)]
    enum BackupMode {
        Complete,
        Refused,
        ChangedDuringCopy,
    }

    /// A board whose writers the test plays. Each write is one revision.
    #[derive(Clone)]
    struct FakeBoard(Arc<Fake>);

    struct Fake {
        board: Mutex<(u64, Items)>,
        observed: tokio::sync::watch::Sender<u64>,
        source: Box<dyn Fn() -> bool + Send + Sync>,
        backup: Mutex<BackupMode>,
    }

    impl FakeBoard {
        fn new(
            items: &[(&'static str, &'static str)],
            source: impl Fn() -> bool + Send + Sync + 'static,
        ) -> Self {
            Self(Arc::new(Fake {
                board: Mutex::new((1, items.to_vec())),
                observed: tokio::sync::watch::channel(0).0,
                source: Box::new(source),
                backup: Mutex::new(BackupMode::Complete),
            }))
        }

        fn with_backup(self, backup: BackupMode) -> Self {
            *self.0.backup.lock().unwrap() = backup;
            self
        }

        fn write(&self, items: &[(&'static str, &'static str)]) -> u64 {
            let mut board = self.0.board.lock().unwrap();
            board.0 += 1;
            board.1 = items.to_vec();
            board.0
        }

        fn items(&self) -> Items {
            self.0.board.lock().unwrap().1.clone()
        }

        fn expected_after_backup(&self) -> Items {
            match *self.0.backup.lock().unwrap() {
                BackupMode::ChangedDuringCopy => vec![("text", "written during backup")],
                _ => ORIGINAL.to_vec(),
            }
        }

        /// Wait until TextGO has read the board at this revision.
        async fn observed(&self, revision: u64) {
            let mut seen = self.0.observed.subscribe();
            seen.wait_for(|&seen| seen >= revision).await.unwrap();
        }
    }

    impl AutomaticBoard for FakeBoard {
        type Board = FakeBoard;
        type Snapshot = (FakeBoard, Items);

        fn run<T: Send + 'static>(
            &self,
            work: impl FnOnce() -> Result<T, AppError> + Send + 'static,
        ) -> Result<T, AppError> {
            work()
        }

        fn hold<T>(
            &self,
            work: impl FnOnce(&FakeBoard) -> Result<T, AppError>,
        ) -> Result<T, AppError> {
            work(self)
        }

        fn revision(&self) -> Option<u64> {
            Some(self.0.board.lock().unwrap().0)
        }

        fn snapshot(&self) -> Option<Self::Snapshot> {
            let backup = *self.0.backup.lock().unwrap();
            let items = self.items();
            match backup {
                BackupMode::Complete => Some((self.clone(), items)),
                BackupMode::Refused => None,
                BackupMode::ChangedDuringCopy => {
                    self.write(&[("text", "written during backup")]);
                    Some((self.clone(), items))
                }
            }
        }

        fn observe(board: &FakeBoard, expired: bool) -> Result<Observed, AppError> {
            let (revision, items) = board.0.board.lock().unwrap().clone();
            let has = |format| items.iter().any(|&(kind, _)| kind == format);
            let text = items
                .iter()
                .find(|&&(kind, _)| kind == "text")
                .map(|&(_, data)| data.to_owned());
            let observed = read_automatic_content(
                text,
                expired,
                || has("line"),
                || Ok((items.is_empty(), has("text"))),
            );
            board.0.observed.send_replace(revision);
            observed
        }

        fn restore((board, items): Self::Snapshot, revision: u64) -> Result<(), AppError> {
            let mut current = board.0.board.lock().unwrap();
            if current.0 == revision {
                *current = (revision + 1, items);
            }
            Ok(())
        }

        fn source_allowed(&self, _guard: CopyGuard) -> bool {
            (self.0.source)()
        }
    }
}
