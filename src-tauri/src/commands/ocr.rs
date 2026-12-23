use super::capture::{captured_image, take_capture_recognition, CaptureTimeline, CapturedImage};
use super::tray::localized_message;
use crate::error::AppError;
use crate::SETTINGS_STORE;
use image::RgbaImage;
use log::{debug, warn};
use serde::Serialize;
use std::borrow::Cow;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use tauri::AppHandle;
use tauri_plugin_store::StoreExt;
use tokio::sync::watch;

mod layout;

use layout::LineEnd;

// small image of text; recognizing it once makes an engine load its models
const WARM_UP_IMAGE: &[u8] = include_bytes!("../../models/ocr-warm-up.png");

// engines that have already been warmed up in this process; Apple Vision loads its models again
// for other languages, so the system engine keeps the options it was warmed up with
static SYSTEM_WARMED: Mutex<Option<OcrOptions>> = Mutex::new(None);
static BUILTIN_WARMED: AtomicBool = AtomicBool::new(false);

// no installed language has Windows OCR support; shown to the user in the interface language
const WINDOWS_OCR_UNAVAILABLE: &str =
    "Windows OCR is unavailable. Install an OCR-capable language in Windows Settings > Time & language.";

/// A language the system OCR engine can recognize.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct OcrLanguage {
    /// BCP-47 tag, such as `zh-Hans-CN`
    pub tag: String,
    /// name in the Windows display language; Apple Vision languages are named by their tags
    pub name: String,
}

/// How a capture is read: the engine, the language it reads first and Apple Vision's options.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct OcrOptions {
    /// `system` (Apple Vision / Windows.Media.Ocr) or `paddle_builtin` (bundled PP-OCRv6 models)
    pub engine: String,
    /// BCP-47 tag of the language to read: Windows OCR reads only it, and Apple Vision reads it
    /// before English instead of detecting the language. Without one, Windows OCR uses the
    /// user's profile languages and Apple Vision detects the language.
    pub language: Option<String>,
    /// Whether Apple Vision uses its fast recognition level, which reads Latin-script languages only
    pub fast: bool,
}

impl Default for OcrOptions {
    fn default() -> Self {
        Self {
            engine: "system".into(),
            language: None,
            fast: false,
        }
    }
}

/// OCR options saved in settings, as the main window passes the engine and language to
/// `recognize_captured_image`: `system` unless the built-in engine is chosen, and no language
/// for the user's profile languages or automatic detection.
pub(crate) fn saved_ocr_options(app: &AppHandle) -> OcrOptions {
    let store = app.store(SETTINGS_STORE).ok();
    let setting = |key: &str| store.as_ref()?.get(key);
    let text = |key: &str| setting(key)?.as_str().map(str::to_string);
    let engine = match text("ocrEngine").as_deref() {
        Some("paddle_builtin") => "paddle_builtin",
        _ => "system",
    };
    OcrOptions {
        engine: engine.to_string(),
        language: text("ocrLanguage").filter(|language| !language.is_empty()),
        fast: text("ocrRecognitionLevel").as_deref() == Some("fast"),
    }
}

/// A recognized text line and where it appears in the captured image.
///
/// The box is given in image pixels before rotation; `angle` rotates it clockwise
/// in degrees around its center, so axis-aligned lines have an angle of zero.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct OcrLine {
    pub text: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub angle: f64,
    /// What follows the line in the recognized text: a space or nothing between fragments of
    /// a row, tabs between table cells, a line break at the end of a row, with tabs for empty
    /// cells at the start of the next one, and nothing after the last line
    pub separator: String,
    /// How the line ends in the layout, which decides its separator in each way of writing
    /// the text
    #[serde(skip)]
    end: LineEnd,
    /// Tabs written before the line: table columns it lies to the right of the cell before it,
    /// or of the first column at the start of a row
    #[serde(skip)]
    tabs: usize,
}

impl OcrLine {
    /// Create a line from an axis-aligned rectangle.
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    fn from_rect(text: String, x: f64, y: f64, width: f64, height: f64) -> Self {
        Self {
            text,
            x,
            y,
            width,
            height,
            angle: 0.0,
            separator: String::new(),
            end: LineEnd::default(),
            tabs: 0,
        }
    }

    /// Create a line from its corners in top-left, top-right, bottom-right, bottom-left order.
    fn from_quad(text: String, [tl, tr, br, bl]: [(f64, f64); 4]) -> Self {
        let distance = |a: (f64, f64), b: (f64, f64)| (a.0 - b.0).hypot(a.1 - b.1);
        let width = (distance(tl, tr) + distance(bl, br)) / 2.0;
        let height = (distance(tl, bl) + distance(tr, br)) / 2.0;
        let center_x = (tl.0 + tr.0 + br.0 + bl.0) / 4.0;
        let center_y = (tl.1 + tr.1 + br.1 + bl.1) / 4.0;
        let angle = (tr.1 - tl.1).atan2(tr.0 - tl.0).to_degrees();
        Self {
            text,
            x: center_x - width / 2.0,
            y: center_y - height / 2.0,
            width,
            height,
            // ignore the jitter of nearly horizontal detection boxes
            angle: if angle.abs() < 1.0 { 0.0 } else { angle },
            separator: String::new(),
            end: LineEnd::default(),
            tabs: 0,
        }
    }
}

/// Recognized text and the positioned lines it was built from.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct OcrResult {
    pub text: String,
    pub lines: Vec<OcrLine>,
    /// Whether the built-in engine read the capture because the system engine is unavailable.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub fallback: bool,
}

/// Whether a character belongs to a script written without spaces between words.
///
/// Korean separates words with spaces, so Hangul is not included.
fn is_cjk(c: char) -> bool {
    matches!(c,
        '\u{2E80}'..='\u{312F}'   // CJK radicals, punctuation, kana, Bopomofo
        | '\u{3190}'..='\u{9FFF}' // kanbun, strokes, kana extensions, unified ideographs
        | '\u{F900}'..='\u{FAFF}' // CJK compatibility ideographs
        | '\u{FF00}'..='\u{FF9F}' // full-width forms and half-width kana
        | '\u{FFE0}'..='\u{FFEF}' // full-width symbols
    )
}

/// How long each step of one recognition took, in order, for the capture timeline log.
#[derive(Default)]
pub(crate) struct Stages(Vec<(&'static str, Duration)>);

impl Stages {
    /// Run a step and record how long it took.
    fn time<T>(&mut self, name: &'static str, step: impl FnOnce() -> T) -> T {
        let started = Instant::now();
        let output = step();
        self.push(name, started.elapsed());
        output
    }

    fn push(&mut self, name: &'static str, duration: Duration) {
        self.0.push((name, duration));
    }
}

impl fmt::Display for Stages {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.0.is_empty() {
            return f.write_str("-");
        }
        for (index, (name, duration)) in self.0.iter().enumerate() {
            let separator = if index > 0 { ", " } else { "" };
            write!(f, "{separator}{name} {}", ms(*duration))?;
        }
        Ok(())
    }
}

/// Whole milliseconds, which is precise enough for a capture's stages.
fn ms(duration: Duration) -> String {
    format!("{}ms", duration.as_millis())
}

/// One log line following a capture from its shortcut to its recognized text.
///
/// Stages before the release are timed from the shortcut, later ones from the release, so the
/// line shows both how fast the overlay appeared and how long the user waited for text. Without
/// a timeline, the capture was closed or not yet pinned when recognition ended.
fn describe_capture(
    capture_id: u64,
    timeline: Option<&CaptureTimeline>,
    (started, finished): (Instant, Instant),
    engine: &str,
    stages: &Stages,
    result: &Result<OcrResult, AppError>,
) -> String {
    let outcome = match result {
        Ok(result) if result.fallback => {
            format!("{} lines (built-in fallback)", result.lines.len())
        }
        Ok(result) => format!("{} lines", result.lines.len()),
        Err(_) => "failed".to_string(),
    };
    let Some(timeline) = timeline else {
        let took = ms(finished.saturating_duration_since(started));
        return format!(
            "Capture {capture_id} (not pinned): {engine} in {took}: {stages} -> {outcome}"
        );
    };
    let (width, height) = timeline.size;
    let since_release = |instant: Instant| ms(instant.saturating_duration_since(timeline.released));
    // recognition started on release often ends before the pin has painted
    let painted = timeline.painted.map_or_else(|| "pending".to_string(), ms);
    format!(
        "Capture {capture_id} ({width}x{height}): grab {}, overlay {} | after release: PNG {}, \
         pin {painted}, OCR started {}, done {} | {engine}: {stages} -> {outcome}",
        ms(timeline.grabbed),
        ms(timeline.overlay),
        ms(timeline.encoded),
        since_release(started),
        since_release(finished),
    )
}

/// What an engine reads: the captured pixels, or the PNG made of them for the pin.
pub(crate) enum OcrInput {
    Pixels(Arc<RgbaImage>),
    Png(Arc<Vec<u8>>),
}

impl OcrInput {
    /// Whether the engine reads PNG data: Apple Vision does, the others read pixels.
    pub fn needs_png(engine: &str) -> bool {
        cfg!(target_os = "macos") && engine == "system"
    }

    /// The input the engine reads, taken from a pinned capture.
    fn of(captured: &CapturedImage, engine: &str) -> Self {
        if Self::needs_png(engine) {
            Self::Png(captured.png.clone())
        } else {
            Self::Pixels(captured.pixels.clone())
        }
    }

    /// The pixels, decoded from the PNG if that is all there is.
    fn pixels(&self, stages: &mut Stages) -> Result<Cow<'_, RgbaImage>, AppError> {
        match self {
            Self::Pixels(pixels) => Ok(Cow::Borrowed(pixels)),
            Self::Png(png) => stages.time("decode", || decode_png(png)).map(Cow::Owned),
        }
    }

    /// The PNG data, encoded from the pixels if there is none.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    fn png(&self, stages: &mut Stages) -> Result<Cow<'_, [u8]>, AppError> {
        match self {
            Self::Png(png) => Ok(Cow::Borrowed(png)),
            Self::Pixels(pixels) => {
                let (width, height) = pixels.dimensions();
                let encode = || super::capture::encode_png(width, height, pixels.as_raw(), None);
                stages.time("encode", encode).map(Cow::Owned)
            }
        }
    }
}

/// Decode PNG data as opaque RGBA pixels.
fn decode_png(png: &[u8]) -> Result<RgbaImage, AppError> {
    image::load_from_memory(png)
        .map(image::DynamicImage::into_rgba8)
        .map_err(|e| format!("Failed to read the captured image: {}", e).into())
}

/// Recognition of a pinned capture running in the background, which any number of requests
/// can wait for.
#[derive(Clone)]
pub(crate) struct Recognition {
    options: OcrOptions,
    result: watch::Receiver<Option<Result<OcrResult, AppError>>>,
}

impl Recognition {
    /// Whether this recognition reads the capture the way the given request would.
    pub fn reads_with(&self, options: &OcrOptions) -> bool {
        self.options == *options
    }

    /// Whether the recognition has ended.
    fn is_done(&self) -> bool {
        self.result.borrow().is_some()
    }

    /// Wait for the recognized text.
    async fn finish(mut self) -> Result<OcrResult, AppError> {
        let result = self
            .result
            .wait_for(Option::is_some)
            .await
            .map(|result| result.clone());
        match result {
            Ok(Some(result)) => result,
            // the engine panicked before it could report
            _ => Err("Text recognition stopped unexpectedly".into()),
        }
    }
}

/// Start recognizing a capture in the background and log its timeline when it ends.
pub(crate) fn start_recognition(
    capture_id: u64,
    options: &OcrOptions,
    input: OcrInput,
) -> Recognition {
    let (sender, result) = watch::channel(None);
    let recognition = Recognition {
        options: options.clone(),
        result,
    };
    let options = options.clone();
    let started = Instant::now();
    tauri::async_runtime::spawn_blocking(move || {
        let mut stages = Stages::default();
        let result = recognize(&options, &input, &mut stages);
        let times = (started, Instant::now());
        let timeline = captured_image(capture_id)
            .ok()
            .map(|captured| captured.timeline);
        debug!(
            "{}",
            describe_capture(
                capture_id,
                timeline.as_ref(),
                times,
                &options.engine,
                &stages,
                &result
            )
        );
        // nobody waits for a capture that was closed or replaced
        let _ = sender.send(Some(result));
    });
    recognition
}

/// Recognize text with an engine, recording its steps in `stages`.
///
/// The system engine is replaced by the built-in one where it is unavailable, and the result
/// says so.
fn recognize(
    options: &OcrOptions,
    input: &OcrInput,
    stages: &mut Stages,
) -> Result<OcrResult, AppError> {
    match options.engine.as_str() {
        "system" if !system_available() => {
            debug!("The system OCR engine is unavailable, using the built-in one");
            let pixels = input.pixels(stages)?;
            let mut result = builtin::recognize_pixels(&pixels, stages)?;
            result.fallback = true;
            Ok(result)
        }
        "system" => recognize_system(input, options, stages),
        "paddle_builtin" => {
            let pixels = input.pixels(stages)?;
            builtin::recognize_pixels(&pixels, stages)
        }
        other => Err(format!("Unsupported OCR engine: {}", other).into()),
    }
}

/// Whether the operating system can recognize text: Windows only with an OCR language installed.
fn system_available() -> bool {
    #[cfg(target_os = "windows")]
    {
        winrt::available()
    }
    #[cfg(not(target_os = "windows"))]
    {
        true
    }
}

/// Recognize text in a pinned capture.
///
/// `engine` is `system` (Apple Vision / Windows.Media.Ocr) or `paddle_builtin` (bundled PP-OCRv6 models).
/// `language` is the BCP-47 tag the system engine reads first; without one, or when it can no
/// longer be read, Windows uses the user's profile languages and Apple Vision detects the
/// language. Apple Vision's other options come from settings. With `merge_lines`, the lines of
/// each paragraph are written on one line of text.
/// Fails if `capture_id` is no longer pinned, so results never belong to another screenshot.
///
/// The first request that reads the capture the way it started being recognized when its
/// selection was released gets that result; others recognize the capture anew.
#[tauri::command]
pub async fn recognize_captured_image(
    app: AppHandle,
    engine: String,
    capture_id: u64,
    language: Option<String>,
    merge_lines: Option<bool>,
) -> Result<OcrResult, AppError> {
    let options = OcrOptions {
        engine,
        language: language.filter(|language| !language.is_empty()),
        ..saved_ocr_options(&app)
    };
    let (captured, started) = take_capture_recognition(capture_id, &options)?;
    let recognition = match started {
        Some(recognition) => {
            let requested = ms(captured.timeline.released.elapsed());
            let state = if recognition.is_done() {
                "done"
            } else {
                "running"
            };
            debug!("Capture {capture_id}: {requested} after release, the recognition started then was {state}");
            recognition
        }
        None => {
            let input = OcrInput::of(&captured, &options.engine);
            start_recognition(capture_id, &options, input)
        }
    };
    let mut result = recognition
        .finish()
        .await
        .map_err(|error| localize_error(&app, error))?;
    if merge_lines.unwrap_or(false) {
        result.merge_paragraphs();
    }
    Ok(result)
}

/// Show a failure the user can fix in the interface language; others keep their English details.
fn localize_error(app: &AppHandle, error: AppError) -> AppError {
    let key = match error.to_string().as_str() {
        WINDOWS_OCR_UNAVAILABLE => "ocr_windows_unavailable",
        _ => return error,
    };
    localized_message(app, key).map_or(error, AppError::from)
}

/// List the languages the system OCR engine can recognize: those installed for Windows OCR, or
/// those Apple Vision reads at the accurate or, with `fast`, the fast recognition level, named
/// by their tags.
#[tauri::command]
pub async fn get_ocr_languages(fast: Option<bool>) -> Result<Vec<OcrLanguage>, AppError> {
    #[cfg(target_os = "windows")]
    {
        let _ = fast;
        tauri::async_runtime::spawn_blocking(winrt::languages)
            .await
            .map_err(|e| e.to_string())?
    }
    #[cfg(target_os = "macos")]
    {
        let fast = fast.unwrap_or(false);
        tauri::async_runtime::spawn_blocking(move || vision::languages(fast))
            .await
            .map_err(|e| e.to_string())?
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        let _ = fast;
        Ok(Vec::new())
    }
}

/// Recognize a sample image once so the engine's models are loaded before the first capture.
///
/// Apple Vision needs 10-20 seconds for this on Intel Macs, and 8-10 seconds again whenever
/// its languages change. Blocks the calling thread and does nothing if
/// the engine has already been warmed up with these options.
pub fn warm_up_ocr(options: &OcrOptions) {
    // captures are read with the built-in engine where the system one is unavailable
    let engine = match options.engine.as_str() {
        "system" if !system_available() => "paddle_builtin",
        engine => engine,
    };
    let options = OcrOptions {
        engine: engine.to_string(),
        ..options.clone()
    };
    let builtin = engine == "paddle_builtin";
    let system_warmed = || SYSTEM_WARMED.lock().unwrap_or_else(PoisonError::into_inner);
    let warmed = if builtin {
        BUILTIN_WARMED.swap(true, Ordering::Relaxed)
    } else {
        system_warmed().replace(options.clone()).as_ref() == Some(&options)
    };
    if warmed {
        return;
    }
    let started = Instant::now();
    let input = OcrInput::Png(Arc::new(WARM_UP_IMAGE.to_vec()));
    let result = recognize(&options, &input, &mut Stages::default());
    match result {
        Ok(_) => debug!("Warmed up {} OCR in {:?}", engine, started.elapsed()),
        Err(error) => {
            // let the next capture try again
            if builtin {
                BUILTIN_WARMED.store(false, Ordering::Relaxed);
            } else {
                system_warmed().take();
            }
            warn!("Failed to warm up {} OCR: {}", engine, error);
        }
    }
}

/// Recognize text with the operating system's OCR engine, recording its steps in `stages`.
fn recognize_system(
    input: &OcrInput,
    options: &OcrOptions,
    stages: &mut Stages,
) -> Result<OcrResult, AppError> {
    #[cfg(target_os = "macos")]
    {
        let png = input.png(stages)?;
        stages.time("vision", || vision::recognize(&png, options))
    }
    #[cfg(target_os = "windows")]
    {
        let pixels = input.pixels(stages)?;
        winrt::recognize(&pixels, options.language.as_deref(), stages)
    }
}

/// Size that fits an image within `max` pixels on each side, keeping its aspect ratio, or `None`
/// if it already fits.
#[cfg(any(target_os = "windows", test))]
fn fit_within(width: u32, height: u32, max: u32) -> Option<(u32, u32)> {
    let longest = width.max(height);
    if longest <= max || max == 0 {
        return None;
    }
    let scale = f64::from(max) / f64::from(longest);
    let fit = |side: u32| ((f64::from(side) * scale).round() as u32).clamp(1, max);
    Some((fit(width), fit(height)))
}

// average word height, in pixels, Windows OCR reads most reliably; Text Grab rescales captures to
// it, and ignores smaller changes of size than `MIN_RESCALE`
#[cfg(any(target_os = "windows", test))]
const IDEAL_WORD_HEIGHT: f64 = 40.0;
#[cfg(any(target_os = "windows", test))]
const MIN_RESCALE: f64 = 1.25;

// word height assumed when nothing was read, which is often text too small to be found
#[cfg(any(target_os = "windows", test))]
const UNREAD_WORD_HEIGHT: f64 = 10.0;

/// Size at which to read an image again so that its words become about `IDEAL_WORD_HEIGHT`
/// pixels tall, within `max` pixels on each side, or `None` if it would not grow by at least
/// `MIN_RESCALE`. Large text is not shrunk.
#[cfg(any(target_os = "windows", test))]
fn rescaled_size(
    word_height: Option<f64>,
    (width, height): (u32, u32),
    max: u32,
) -> Option<(u32, u32)> {
    let word_height = word_height.unwrap_or(UNREAD_WORD_HEIGHT).max(1.0);
    let longest = f64::from(width.max(height));
    let scale = (IDEAL_WORD_HEIGHT / word_height).min(f64::from(max) / longest);
    if scale < MIN_RESCALE {
        return None;
    }
    let grow = |side: u32| ((f64::from(side) * scale).round() as u32).clamp(1, max);
    Some((grow(width), grow(height)))
}

// gap between words, relative to the line's tallest word, at which Windows OCR joined separate
// pieces of text, such as table cells or columns, into one line
#[cfg(any(target_os = "windows", test))]
const WORD_GAP: f64 = 1.0;

/// Fragments of a Windows OCR line, split where the gap between words is wider than `WORD_GAP`
/// times the line's height, so that table cells and columns it joined are laid out apart.
///
/// Each word comes with its left, top, right and bottom edges.
#[cfg(any(target_os = "windows", test))]
fn split_line(words: &[(String, [f64; 4])]) -> Vec<OcrLine> {
    let height = words
        .iter()
        .map(|(_, [_, top, _, bottom])| bottom - top)
        .fold(0.0, f64::max);
    let mut fragments = Vec::new();
    let mut start = 0;
    for end in 1..=words.len() {
        let split = words
            .get(end)
            .is_none_or(|(_, next)| next[0] - words[end - 1].1[2] > WORD_GAP * height);
        if !split {
            continue;
        }
        let part = &words[start..end];
        let texts: Vec<&str> = part.iter().map(|(text, _)| text.as_str()).collect();
        let [left, top, right, bottom] = part.iter().fold(
            [
                f64::INFINITY,
                f64::INFINITY,
                f64::NEG_INFINITY,
                f64::NEG_INFINITY,
            ],
            |[l, t, r, b], (_, [left, top, right, bottom])| {
                [l.min(*left), t.min(*top), r.max(*right), b.max(*bottom)]
            },
        );
        fragments.push(OcrLine::from_rect(
            join_words(&texts),
            left,
            top,
            right - left,
            bottom - top,
        ));
        start = end;
    }
    fragments
}

/// Join OCR words, omitting the spaces some engines insert between Chinese and Japanese characters.
///
/// Korean separates words with spaces, so Hangul keeps them.
#[cfg(any(target_os = "windows", test))]
fn join_words<S: AsRef<str>>(words: &[S]) -> String {
    let mut text = String::new();
    for word in words.iter().map(AsRef::as_ref).filter(|w| !w.is_empty()) {
        let joins_cjk = matches!(
            (text.chars().last(), word.chars().next()),
            (Some(prev), Some(next)) if is_cjk(prev) || is_cjk(next)
        );
        if !text.is_empty() && !joins_cjk {
            text.push(' ');
        }
        text.push_str(word);
    }
    text
}

/// PaddleOCR running in-process on the bundled PP-OCRv6 tiny models.
///
/// Inference uses pure-Rust tract, so it needs no native runtime on any platform.
mod builtin {
    use super::{OcrLine, OcrResult, Stages, BUILTIN_WARMED};
    use crate::error::AppError;
    use image::{DynamicImage, ImageBuffer, Pixel, Rgb, RgbImage, RgbaImage};
    use log::debug;
    use pure_onnx_ocr::{DetLimitType, OcrEngine, OcrEngineBuilder, StageTimings};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    // models and their PaddleOCR configs (the recognition config holds the dictionary)
    const DET_MODEL: &[u8] = include_bytes!("../../models/pp-ocrv6-tiny/det.onnx");
    const DET_CONFIG: &str = include_str!("../../models/pp-ocrv6-tiny/det.yml");
    const REC_MODEL: &[u8] = include_bytes!("../../models/pp-ocrv6-tiny/rec.onnx");
    const REC_CONFIG: &str = include_str!("../../models/pp-ocrv6-tiny/rec.yml");

    // compiled inference plans kept for detection (one per image size) and recognition (one per
    // line width); each holds its own copy of the weights, and a new capture rarely has the size
    // of an earlier one, so a few are enough: the library defaults (4 and 16) cost about 65 MB
    // more with no faster recognition
    const DET_PLAN_CACHE: usize = 2;
    const REC_PLAN_CACHE: usize = 8;

    // most threads the engine's own pool runs the models on; in `engine_settings_benchmark` on a
    // 4-core Intel Mac, 4 threads recognized new captures about 1.6 times as fast as one (twice
    // as fast once their plans were compiled) at the same peak memory, and 8 added nothing
    const MAX_INFERENCE_THREADS: usize = 4;

    // text lines recognized in one batch; larger batches were slower at every thread count
    const REC_BATCH_SIZE: usize = 1;

    // confidence is the mean probability of the recognized characters: clean interface text at
    // 1x and 2x scored 0.95 to 1, and lone icons read as a letter or two 0.19 to 0.43
    const JUNK: f32 = 0.5;
    const JUNK_LENGTH: usize = 3;

    fn inference_threads() -> usize {
        std::thread::available_parallelism()
            .map_or(1, |threads| threads.get())
            .min(MAX_INFERENCE_THREADS)
    }

    // the engine and its plans take 100-200 MB, so it is released when OCR has not been used
    // for a while; starting a capture loads it again while the user selects a region
    const IDLE_RELEASE: Duration = Duration::from_secs(5 * 60);

    // background margin added around a capture, in pixels; detection misses text that touches
    // the image edges, which is common when a single line is captured tightly
    const MARGIN: u32 = 16;

    // longest side detection works at; larger images are scaled down to it. PaddleOCR's default
    // of 960 shrinks a capture across a 5K display fivefold, which loses 11pt Retina text; this
    // keeps about 0.8 pixels per point on displays up to 2560 points wide. Only captures larger
    // than 960 pixels pay for it: detecting a whole 5K display takes about three times as long
    // (under a second on an Intel Mac) and needs about 80 MB more while it runs
    const DET_LIMIT: u32 = 2048;

    // loaded on first use and kept while OCR is in use
    static ENGINE: Mutex<Option<OcrEngine>> = Mutex::new(None);

    // bumped by every recognition, so a pending idle release can tell the engine was used since
    static LAST_USE: AtomicU64 = AtomicU64::new(0);

    fn build_engine() -> Result<OcrEngine, AppError> {
        build_engine_with(inference_threads(), REC_BATCH_SIZE)
    }

    fn build_engine_with(threads: usize, batch_size: usize) -> Result<OcrEngine, AppError> {
        OcrEngineBuilder::new()
            .det_model_bytes(DET_MODEL)
            .det_config_yaml(DET_CONFIG)
            .rec_model_bytes(REC_MODEL)
            .rec_config_yaml(REC_CONFIG)
            .det_limit_type(DetLimitType::Max)
            .det_limit_side_len(DET_LIMIT)
            .plan_cache_capacity(DET_PLAN_CACHE, REC_PLAN_CACHE)
            .inference_threads(threads)
            .rec_batch_size(batch_size)
            .build()
            .map_err(|e| format!("Failed to load built-in PaddleOCR: {}", e).into())
    }

    /// Size of the image to recognize for a capture of the given size: `MARGIN` on every side,
    /// grown further so that detection scales each side to a whole multiple of 32. Detection
    /// rounds every side to one, which would otherwise squash a thin strip of text out of shape.
    fn padded_size(width: u32, height: u32) -> (u32, u32) {
        let (width, height) = (width + 2 * MARGIN, height + 2 * MARGIN);
        let longest = width.max(height);
        let scale = (f64::from(DET_LIMIT) / f64::from(longest)).min(1.0);
        let fit = |side: u32| {
            // the tolerance keeps a side that already fits from growing by a rounding error
            let scaled = (f64::from(side) * scale / 32.0 - 1e-6).ceil().max(1.0) * 32.0;
            ((scaled / scale).ceil() as u32).max(side)
        };
        if scale == 1.0 {
            // sides within the limit are rounded up to a multiple of 32, which stays within it
            (fit(width), fit(height))
        } else if width >= height {
            // the longest side of a scaled-down image already becomes exactly the limit
            (width, fit(height).min(longest))
        } else {
            (fit(width).min(longest), height)
        }
    }

    /// Median color of the image border, the background of most captures.
    fn border_color<P: Pixel<Subpixel = u8>>(image: &ImageBuffer<P, Vec<u8>>) -> Rgb<u8> {
        let (width, height) = image.dimensions();
        let mut channels: [Vec<u8>; 3] = Default::default();
        let border = (0..width)
            .flat_map(|x| [(x, 0), (x, height.saturating_sub(1))])
            .chain((0..height).flat_map(|y| [(0, y), (width.saturating_sub(1), y)]));
        for (x, y) in border {
            for (values, value) in channels.iter_mut().zip(image.get_pixel(x, y).to_rgb().0) {
                values.push(value);
            }
        }
        Rgb(channels.map(|mut values| {
            values.sort_unstable();
            values.get(values.len() / 2).copied().unwrap_or(u8::MAX)
        }))
    }

    /// A capture surrounded by its background, ready for recognition.
    struct Padded {
        image: DynamicImage,
        // where the capture sits in the padded image, and its size
        left: f64,
        top: f64,
        width: f64,
        height: f64,
    }

    /// Copy a capture onto its background, dropping the alpha channel the engine does not read.
    fn pad(capture: &RgbaImage) -> Padded {
        let (width, height) = capture.dimensions();
        let (padded_width, padded_height) = padded_size(width, height);
        let (left, top) = ((padded_width - width) / 2, (padded_height - height) / 2);
        let mut padded = RgbImage::from_pixel(padded_width, padded_height, border_color(capture));
        let (row_length, padded_row_length) = (width as usize * 4, padded_width as usize * 3);
        let rows = capture.as_raw().chunks_exact(row_length);
        let padded_rows = padded
            .chunks_exact_mut(padded_row_length)
            .skip(top as usize);
        for (row, padded_row) in rows.zip(padded_rows) {
            let start = left as usize * 3;
            let target = padded_row[start..start + width as usize * 3]
                .as_chunks_mut::<3>()
                .0;
            for (pixel, rgba) in target.iter_mut().zip(row.as_chunks::<4>().0) {
                pixel.copy_from_slice(&rgba[..3]);
            }
        }
        Padded {
            image: DynamicImage::ImageRgb8(padded),
            left: left.into(),
            top: top.into(),
            width: width.into(),
            height: height.into(),
        }
    }

    /// Release the engine once it has not been used for `IDLE_RELEASE`.
    fn schedule_idle_release() {
        let usage = LAST_USE.fetch_add(1, Ordering::Relaxed) + 1;
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(IDLE_RELEASE).await;
            if LAST_USE.load(Ordering::Relaxed) != usage {
                return;
            }
            // a recognition holding the engine schedules a release of its own when it ends
            let Ok(mut engine) = ENGINE.try_lock() else {
                return;
            };
            if LAST_USE.load(Ordering::Relaxed) == usage && engine.take().is_some() {
                // the next capture warms the engine up again
                BUILTIN_WARMED.store(false, Ordering::Relaxed);
                debug!("Released the idle built-in PaddleOCR engine");
            }
        });
    }

    /// Total time of a detection or recognition stage.
    fn stage_total(stage: &StageTimings) -> Duration {
        stage.preprocess + stage.inference + stage.postprocess
    }

    /// Recognize text in a PNG image with the built-in PaddleOCR engine.
    #[cfg(test)]
    pub fn recognize(png: &[u8]) -> Result<OcrResult, AppError> {
        recognize_pixels(&super::decode_png(png)?, &mut Stages::default())
    }

    /// Recognize text with the built-in PaddleOCR engine, recording its steps in `stages`.
    pub fn recognize_pixels(image: &RgbaImage, stages: &mut Stages) -> Result<OcrResult, AppError> {
        let padded = stages.time("prepare", || pad(image));
        let waiting = Instant::now();
        let mut engine = ENGINE.lock().unwrap_or_else(|poisoned| {
            // a panic inside the models left the engine in an unknown state; load it again
            ENGINE.clear_poison();
            let mut engine = poisoned.into_inner();
            *engine = None;
            engine
        });
        // another recognition, such as a warm-up, was still using the engine
        if waiting.elapsed() >= Duration::from_millis(1) {
            stages.push("wait", waiting.elapsed());
        }
        if engine.is_none() {
            *engine = Some(stages.time("load", build_engine)?);
        }
        let run = engine
            .as_ref()
            .ok_or("Built-in PaddleOCR is not loaded")?
            .run_with_metrics_from_image(&padded.image);
        // scheduled while the engine is still locked, so the release cannot slip in before
        schedule_idle_release();
        drop(engine);
        let run = run.map_err(|e| format!("Built-in PaddleOCR failed: {}", e))?;
        stages.push("detect", stage_total(&run.timings.detection));
        stages.push("recognize", stage_total(&run.timings.recognition));

        let lines: Vec<OcrLine> = run
            .results
            .into_iter()
            .filter(|result| {
                !result.text.trim().is_empty() && !is_junk(&result.text, result.confidence)
            })
            .filter_map(|result| {
                // the box is a closed ring starting at the top-left corner; boxes reaching into
                // the margin are kept within the capture
                let points: Vec<(f64, f64)> = result
                    .bounding_box
                    .exterior()
                    .points()
                    .map(|point| {
                        (
                            (point.x() - padded.left).clamp(0.0, padded.width),
                            (point.y() - padded.top).clamp(0.0, padded.height),
                        )
                    })
                    .collect();
                let quad = [
                    *points.first()?,
                    *points.get(1)?,
                    *points.get(2)?,
                    *points.get(3)?,
                ];
                Some(OcrLine::from_quad(result.text.trim().to_string(), quad))
            })
            .collect();
        Ok(OcrResult::arrange(lines))
    }

    /// Whether a fragment is an icon or other mark misread as text: a few characters read with
    /// little confidence. Icons read as text with high confidence, such as a grid as `88`, stay.
    fn is_junk(text: &str, confidence: f32) -> bool {
        confidence < JUNK && text.trim().chars().count() <= JUNK_LENGTH
    }

    #[cfg(test)]
    mod tests {
        use std::time::{Duration, Instant};

        #[test]
        fn bundled_models_recognize_lines_with_positions() {
            // 640x200 image with three lines of 14pt text at about 2x scale
            let result = super::recognize(super::super::WARM_UP_IMAGE)
                .expect("built-in PaddleOCR should run");
            let texts: Vec<&str> = result.lines.iter().map(|line| line.text.as_str()).collect();
            assert_eq!(
                texts,
                [
                    "Hello TextGO 1.2.2",
                    "截图识字功能测试",
                    "OCR result: 95% ok"
                ]
            );
            assert_eq!(result.text, texts.join("\n"));
            // lines are horizontal and ordered from top to bottom
            for pair in result.lines.windows(2) {
                assert!(pair[0].y + pair[0].height <= pair[1].y + 1.0, "{pair:?}");
            }
            assert!(result
                .lines
                .iter()
                .all(|line| line.angle == 0.0 && line.x > 0.0));
        }

        #[test]
        fn tightly_captured_lines_are_recognized() {
            let image = image::load_from_memory(super::super::WARM_UP_IMAGE).unwrap();
            let gray = image.to_luma8();
            let lines = super::recognize(super::super::WARM_UP_IMAGE).unwrap().lines;
            assert_eq!(lines.len(), 3);
            for line in lines {
                // capture the line right at the edges of its dark text
                let rows = line.y as u32..((line.y + line.height) as u32).min(gray.height());
                let ink: Vec<(u32, u32)> = rows
                    .flat_map(|y| (0..gray.width()).map(move |x| (x, y)))
                    .filter(|&(x, y)| gray.get_pixel(x, y).0[0] < 128)
                    .collect();
                let left = ink.iter().map(|point| point.0).min().unwrap();
                let right = ink.iter().map(|point| point.0).max().unwrap();
                let top = ink.iter().map(|point| point.1).min().unwrap();
                let bottom = ink.iter().map(|point| point.1).max().unwrap();
                let (width, height) = (right - left + 1, bottom - top + 1);
                let mut capture = Vec::new();
                image
                    .crop_imm(left, top, width, height)
                    .write_to(
                        &mut std::io::Cursor::new(&mut capture),
                        image::ImageFormat::Png,
                    )
                    .unwrap();

                let result = super::recognize(&capture).unwrap();
                assert_eq!(result.text, line.text, "{width}x{height} capture");
                // the box stays within the capture
                let found = &result.lines[0];
                assert!(found.x >= 0.0 && found.x + found.width <= f64::from(width));
                assert!(found.y >= 0.0 && found.y + found.height <= f64::from(height));
            }
        }

        #[test]
        fn icons_read_as_a_few_unlikely_characters_are_left_out() {
            // scores the engine gave to icons, a misread line and clean text
            assert!(super::is_junk("D", 0.19));
            assert!(super::is_junk("I", 0.43));
            assert!(!super::is_junk("88", 0.945));
            assert!(!super::is_junk("□小)12:45 C漁:", 0.72));
            assert!(!super::is_junk("OK", 0.97));
        }

        #[test]
        fn interface_text_at_100_percent_scaling_is_read_without_enlarging() {
            // rendered with the system font at 1x with grayscale anti-aliasing, as on a display at
            // 100% scaling: 11 px light-on-dark text, and 12 px gray text on white. Enlarging such
            // captures did not help this engine, which already scales each line to 48 px for
            // recognition: from 9 to 14 px, reading them as they are missed no more characters
            // than enlarging them 1.5, 2 or 3 times
            let captures: [&[u8]; 2] = [
                include_bytes!("../../tests/fixtures/ocr-1x-11px-dark.png"),
                include_bytes!("../../tests/fixtures/ocr-1x-12px-gray.png"),
            ];
            let expected = [
                "Settings General Shortcuts History",
                "Recognize text in screenshots at 100% scaling",
                "截图识字支持中文和英文混合识别",
                "Version 1.3.2 (build 4086), updated 12/16/2026",
            ];
            // spaces between words are judged from gaps, and a narrow one may be missed
            let characters = |line: &str| line.replace(' ', "");
            for capture in captures {
                let result = super::recognize(capture).unwrap();
                let lines: Vec<String> = result.text.lines().map(characters).collect();
                assert_eq!(lines, expected.map(characters), "{:?}", result.text);
            }
        }

        #[test]
        fn small_text_in_a_capture_across_a_5k_display_is_recognized() {
            let encode = |image: &image::RgbImage| {
                let mut png = Vec::new();
                image
                    .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
                    .unwrap();
                png
            };
            // three lines of text about 21 px tall, like 10.5pt type on a Retina display
            let text = image::load_from_memory(super::super::WARM_UP_IMAGE)
                .unwrap()
                .into_rgb8();
            let (width, height) = text.dimensions();
            let text = image::imageops::resize(
                &text,
                width * 3 / 4,
                height * 3 / 4,
                image::imageops::FilterType::Triangle,
            );
            // the same text at the left of a capture as wide as a 5K display
            let mut capture = image::RgbImage::from_pixel(5088, 688, super::border_color(&text));
            image::imageops::replace(&mut capture, &text, 40, 260);

            let alone = super::recognize(&encode(&text)).unwrap();
            assert_eq!(alone.lines.len(), 3, "{:?}", alone.text);
            let wide = super::recognize(&encode(&capture)).unwrap();
            // look-alike glyphs such as O and 0 may be read differently from the tight capture,
            // but scaling the wide capture down for detection must not lose lines or characters
            let lengths = |result: &super::super::OcrResult| -> Vec<usize> {
                let lines = result.lines.iter();
                lines.map(|line| line.text.chars().count()).collect()
            };
            assert_eq!(
                lengths(&wide),
                lengths(&alone),
                "{:?} instead of {:?}",
                wide.text,
                alone.text
            );
        }

        /// Captures of typical sizes built from the warm-up text, with their names.
        fn benchmark_captures() -> Vec<(&'static str, Vec<u8>)> {
            let encode = |image: &image::RgbImage| {
                let mut png = Vec::new();
                image
                    .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
                    .unwrap();
                png
            };
            let text = image::load_from_memory(super::super::WARM_UP_IMAGE)
                .unwrap()
                .into_rgb8();
            let (width, height) = text.dimensions();
            let background = super::border_color(&text);
            // copies of the three lines of text, `columns` across and `rows` down
            let tiled = |canvas: (u32, u32), columns: u32, rows: u32| {
                let mut capture = image::RgbImage::from_pixel(canvas.0, canvas.1, background);
                for row in 0..rows {
                    for column in 0..columns {
                        let (x, y) = (column * width, row * height);
                        image::imageops::replace(&mut capture, &text, x.into(), y.into());
                    }
                }
                capture
            };
            let small = image::imageops::resize(
                &text,
                width / 2,
                height / 2,
                image::imageops::FilterType::Triangle,
            );
            let mut strip = image::RgbImage::from_pixel(5088, 688, background);
            image::imageops::replace(&mut strip, &small, 40, 260);
            vec![
                ("3 small lines", encode(&small)),
                ("3 lines", encode(&tiled((700, 240), 1, 1))),
                ("18 lines", encode(&tiled((1280, 600), 2, 3))),
                ("45 lines, 1080p", encode(&tiled((1920, 1080), 3, 5))),
                ("3 lines, 5K strip", encode(&strip)),
            ]
        }

        /// Time engine settings on captures of typical sizes.
        ///
        /// `cargo test --release --manifest-path src-tauri/Cargo.toml --lib
        /// engine_settings_benchmark -- --ignored --nocapture`; `OCR_BENCH=2x4,4x8` limits the run
        /// to those threads x batch size pairs, such as one per process to compare memory.
        ///
        /// Each capture is first recognized once, which compiles plans for its size as a new
        /// capture would, then three more times for the median with those plans cached.
        #[test]
        #[ignore = "benchmark; run on demand"]
        fn engine_settings_benchmark() {
            let settings: Vec<(usize, usize)> = match std::env::var("OCR_BENCH") {
                Ok(list) => list
                    .split(',')
                    .filter_map(|pair| {
                        let (threads, batch) = pair.trim().split_once('x')?;
                        Some((threads.parse().ok()?, batch.parse().ok()?))
                    })
                    .collect(),
                Err(_) => [1, 2, 4, 8]
                    .into_iter()
                    .flat_map(|threads| [1, 4, 8].map(|batch| (threads, batch)))
                    .collect(),
            };
            let captures = benchmark_captures();
            let ms = |duration: Duration| duration.as_millis();
            for (threads, batch) in settings {
                let engine = super::build_engine_with(threads, batch).unwrap();
                let run = |png: &[u8]| {
                    let padded = super::pad(&super::super::decode_png(png).unwrap());
                    let started = Instant::now();
                    let lines = engine.run_from_image(&padded.image).unwrap().len();
                    (started.elapsed(), lines)
                };
                // the app warms the engine up the same way
                run(super::super::WARM_UP_IMAGE);
                let (mut first_total, mut repeat_total) = (Duration::ZERO, Duration::ZERO);
                let mut cells = Vec::new();
                for (name, png) in &captures {
                    let (first, lines) = run(png);
                    let mut repeats: Vec<Duration> = (0..3).map(|_| run(png).0).collect();
                    repeats.sort();
                    first_total += first;
                    repeat_total += repeats[1];
                    cells.push(format!(
                        "{name}: {}/{} ms ({lines})",
                        ms(first),
                        ms(repeats[1])
                    ));
                }
                println!(
                    "{threads} threads, batch {batch}: first/repeat {}/{} ms | {}",
                    ms(first_total),
                    ms(repeat_total),
                    cells.join(" | ")
                );
            }
        }

        #[test]
        fn padding_keeps_detection_from_squashing_text() {
            let sizes = [
                (64, 18),
                (300, 40),
                (1100, 26),
                (2000, 56),
                (4000, 56),
                (56, 2000),
                (1000, 1000),
                (1240, 470),
                (2880, 1800),
                (3840, 2160),
                (5120, 2880),
            ];
            for (width, height) in sizes {
                let (padded_width, padded_height) = super::padded_size(width, height);
                assert!(
                    padded_width >= width + 2 * super::MARGIN,
                    "{width}x{height}"
                );
                assert!(
                    padded_height >= height + 2 * super::MARGIN,
                    "{width}x{height}"
                );
                // detection scales the longest side down to the limit and rounds each side to a
                // multiple of 32, which must not change the side by more than a pixel
                let longest = f64::from(padded_width.max(padded_height));
                let scale = (f64::from(super::DET_LIMIT) / longest).min(1.0);
                for side in [padded_width, padded_height] {
                    let scaled = f64::from(side) * scale;
                    let rounded = (scaled / 32.0).round() * 32.0;
                    assert!((scaled - rounded).abs() < 1.0, "{width}x{height}: {scaled}");
                }
            }
            assert_eq!(super::padded_size(300, 40), (352, 96));
            // within the limit, both sides are rounded up to a multiple of 32
            assert_eq!(super::padded_size(2000, 56), (2048, 96));
            // beyond it, the short side grows so that it scales to a multiple of 32
            assert_eq!(super::padded_size(4000, 56), (4032, 126));
        }
    }
}

/// Read the pixel size from a PNG header.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
fn png_size(image: &[u8]) -> Option<(u32, u32)> {
    const SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
    // the IHDR chunk always comes first: length, type, width, height
    if image.len() < 24 || !image.starts_with(SIGNATURE) || &image[12..16] != b"IHDR" {
        return None;
    }
    let width = u32::from_be_bytes(image[16..20].try_into().ok()?);
    let height = u32::from_be_bytes(image[20..24].try_into().ok()?);
    Some((width, height))
}

// languages Apple Vision reads, in priority order, when none is chosen; filtered by what the
// current macOS supports at the recognition level
#[cfg(any(target_os = "macos", test))]
const PREFERRED_LANGUAGES: &[&str] = &[
    "zh-Hans", "zh-Hant", "en-US", "ja-JP", "ko-KR", "fr-FR", "de-DE", "es-ES", "pt-BR", "ru-RU",
];

// Apple Vision pairs other languages, Chinese among them, with English only
#[cfg(any(target_os = "macos", test))]
const ENGLISH: &str = "en-US";

/// Languages for Apple Vision to read in priority order, and whether it should detect the
/// language among them: the chosen language, then English, when Vision supports it; otherwise
/// the preferred languages it supports.
#[cfg(any(target_os = "macos", test))]
fn vision_languages(supported: &[String], chosen: Option<&str>) -> (Vec<String>, bool) {
    let supports = |language: &str| supported.iter().any(|s| s == language);
    if let Some(chosen) = chosen.filter(|chosen| supports(chosen)) {
        let mut languages = vec![chosen.to_string()];
        if chosen != ENGLISH && supports(ENGLISH) {
            languages.push(ENGLISH.to_string());
        }
        return (languages, false);
    }
    let preferred = PREFERRED_LANGUAGES
        .iter()
        .filter(|language| supports(language))
        .map(|language| language.to_string())
        .collect();
    (preferred, true)
}

/// Give code and other Latin text its ASCII punctuation back.
///
/// Where Apple Vision reads Chinese or Japanese, it also writes the brackets, colons and signs
/// of code next to it full-width, which breaks the code once it is copied. A line with CJK
/// characters keeps its punctuation, except for code before a comment written in them.
#[cfg(any(target_os = "macos", test))]
fn narrow_punctuation(line: &str) -> String {
    // letters, and the stops no code has; brackets say nothing, as Vision also reads the `]` of
    // code as `】`
    let has_cjk = |text: &str| {
        text.chars()
            .any(|c| is_cjk(c) && (c.is_alphanumeric() || matches!(c, '。' | '、')))
    };
    let latin = if has_cjk(line) {
        ["＃", "#", "//"]
            .iter()
            .filter_map(|mark| line.find(mark))
            .min()
            .filter(|&end| {
                // an open parenthesis belongs to a sentence that goes on: `（PR #12 已合并）`
                let code = &line[..end];
                !has_cjk(code) && code.matches('（').count() == code.matches('）').count()
            })
            .unwrap_or(0)
    } else {
        line.len()
    };
    line.char_indices()
        .map(|(index, c)| match c {
            // comments, headings and tags start with an ASCII number sign in any language
            '＃' => '#',
            '\u{FF01}'..='\u{FF5E}' if index < latin => {
                char::from_u32(c as u32 - 0xFEE0).unwrap_or(c)
            }
            _ => c,
        })
        .collect()
}

#[cfg(target_os = "macos")]
mod vision {
    use super::{OcrLanguage, OcrLine, OcrOptions, OcrResult};
    use crate::error::AppError;
    use objc2::rc::{autoreleasepool, Retained};
    use objc2::runtime::AnyObject;
    use objc2::{available, AnyThread};
    use objc2_foundation::{NSArray, NSData, NSDictionary, NSString};
    use objc2_vision::{
        VNImageOption, VNImageRequestHandler, VNRecognizeTextRequest, VNRequest,
        VNRequestTextRecognitionLevel,
    };

    /// Create a text request at the fast or accurate recognition level.
    fn text_request(fast: bool) -> Retained<VNRecognizeTextRequest> {
        let request = VNRecognizeTextRequest::new();
        request.setRecognitionLevel(if fast {
            VNRequestTextRecognitionLevel::Fast
        } else {
            VNRequestTextRecognitionLevel::Accurate
        });
        request
    }

    /// Languages a request can read at its recognition level.
    fn supported_languages(request: &VNRecognizeTextRequest) -> Result<Vec<String>, AppError> {
        // the instance query exists from macOS 12; calling it on macOS 11 raises an
        // Objective-C exception, so older systems ask the class for this revision instead
        let supported = if available!(macos = 12.0) {
            // SAFETY: the request is fully initialized and not shared across threads
            unsafe { request.supportedRecognitionLanguagesAndReturnError() }
        } else {
            // SAFETY: plain class query with the level and revision this request uses
            #[allow(deprecated)]
            unsafe {
                VNRecognizeTextRequest::supportedRecognitionLanguagesForTextRecognitionLevel_revision_error(
                    request.recognitionLevel(),
                    request.revision(),
                )
            }
        };
        supported
            .map(|languages| languages.iter().map(|l| l.to_string()).collect())
            .map_err(|error| error.localizedDescription().to_string().into())
    }

    /// Languages Vision reads at the fast or accurate recognition level, named by their tags.
    pub fn languages(fast: bool) -> Result<Vec<OcrLanguage>, AppError> {
        autoreleasepool(|_| {
            let languages = supported_languages(&text_request(fast))?;
            Ok(languages
                .into_iter()
                .map(|tag| OcrLanguage {
                    name: tag.clone(),
                    tag,
                })
                .collect())
        })
    }

    /// Recognize text with Apple's Vision framework.
    pub fn recognize(image: &[u8], options: &OcrOptions) -> Result<OcrResult, AppError> {
        autoreleasepool(|_| {
            let data = NSData::with_bytes(image);
            let image_options = NSDictionary::<VNImageOption, AnyObject>::new();
            let handler = VNImageRequestHandler::initWithData_options(
                VNImageRequestHandler::alloc(),
                &data,
                &image_options,
            );

            let request = text_request(options.fast);
            request.setUsesLanguageCorrection(true);
            if let Ok(supported) = supported_languages(&request) {
                let (languages, detect) =
                    super::vision_languages(&supported, options.language.as_deref());
                let languages: Vec<Retained<NSString>> = languages
                    .iter()
                    .map(|language| NSString::from_str(language))
                    .collect();
                if !languages.is_empty() {
                    request.setRecognitionLanguages(&NSArray::from_retained_slice(&languages));
                }
                if available!(macos = 13.0) {
                    request.setAutomaticallyDetectsLanguage(detect);
                }
            }

            let base: Retained<VNRequest> =
                Retained::into_super(Retained::into_super(request.clone()));
            handler
                .performRequests_error(&NSArray::from_retained_slice(&[base]))
                .map_err(|error| error.localizedDescription().to_string())?;

            // Vision reports normalized corners with the origin at the bottom left
            let (width, height) = super::png_size(image).ok_or("Invalid captured image")?;
            let (width, height) = (width as f64, height as f64);
            let lines: Vec<OcrLine> = request
                .results()
                .map(|observations| {
                    observations
                        .iter()
                        .filter_map(|observation| {
                            let text = observation
                                .topCandidates(1)
                                .firstObject()?
                                .string()
                                .to_string();
                            // SAFETY: the observation was produced by the completed request
                            let corners = unsafe {
                                [
                                    observation.topLeft(),
                                    observation.topRight(),
                                    observation.bottomRight(),
                                    observation.bottomLeft(),
                                ]
                            };
                            let quad = corners.map(|p| (p.x * width, (1.0 - p.y) * height));
                            Some(OcrLine::from_quad(super::narrow_punctuation(&text), quad))
                        })
                        .collect()
                })
                .unwrap_or_default();
            Ok(OcrResult::arrange(lines))
        })
    }
}

#[cfg(target_os = "windows")]
mod winrt {
    use super::{split_line, OcrLanguage, OcrLine, OcrResult, Stages, WINDOWS_OCR_UNAVAILABLE};
    use crate::error::AppError;
    use image::imageops::FilterType;
    use image::RgbaImage;
    use log::warn;
    use windows::core::HSTRING;
    use windows::Globalization::Language;
    use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
    use windows::Media::Ocr::OcrEngine;
    use windows::Security::Cryptography::CryptographicBuffer;
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

    // initialize COM for the blocking worker thread
    struct ComGuard(bool);

    impl ComGuard {
        fn new() -> Self {
            Self(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok())
        }
    }

    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe { CoUninitialize() };
            }
        }
    }

    /// Whether Windows OCR can read any language on this system.
    pub fn available() -> bool {
        let _com = ComGuard::new();
        OcrEngine::AvailableRecognizerLanguages()
            .and_then(|languages| languages.Size())
            .is_ok_and(|count| count > 0)
    }

    /// Languages Windows OCR can recognize on this system.
    pub fn languages() -> Result<Vec<OcrLanguage>, AppError> {
        let _com = ComGuard::new();
        let mut languages = Vec::new();
        for language in OcrEngine::AvailableRecognizerLanguages().map_err(|e| e.to_string())? {
            languages.push(OcrLanguage {
                tag: language
                    .LanguageTag()
                    .map_err(|e| e.to_string())?
                    .to_string(),
                name: language
                    .DisplayName()
                    .map_err(|e| e.to_string())?
                    .to_string(),
            });
        }
        Ok(languages)
    }

    /// Create an engine for the chosen language. Without one, or when it can no longer be read,
    /// the user's profile languages are used, then any language Windows OCR has installed.
    fn create_engine(language: Option<&str>) -> Result<OcrEngine, AppError> {
        if let Some(tag) = language.filter(|tag| !tag.is_empty()) {
            let chosen = Language::CreateLanguage(&HSTRING::from(tag)).and_then(|language| {
                if OcrEngine::IsLanguageSupported(&language)? {
                    OcrEngine::TryCreateFromLanguage(&language).map(Some)
                } else {
                    Ok(None)
                }
            });
            match chosen {
                Ok(Some(engine)) => return Ok(engine),
                Ok(None) => warn!("Windows OCR cannot read {}, using other languages", tag),
                Err(error) => warn!("Failed to use {} for Windows OCR: {}", tag, error),
            }
        }
        OcrEngine::TryCreateFromUserProfileLanguages()
            .or_else(|_| {
                let installed = OcrEngine::AvailableRecognizerLanguages()?.GetAt(0)?;
                OcrEngine::TryCreateFromLanguage(&installed)
            })
            .map_err(|_| WINDOWS_OCR_UNAVAILABLE.into())
    }

    /// Recognize text with Windows.Media.Ocr in the chosen language, recording its steps in `stages`.
    pub fn recognize(
        image: &RgbaImage,
        language: Option<&str>,
        stages: &mut Stages,
    ) -> Result<OcrResult, AppError> {
        let _com = ComGuard::new();
        let engine = create_engine(language)?;
        // Windows OCR rejects larger images, so oversized captures are read at a reduced size
        let max = OcrEngine::MaxImageDimension().map_err(|e| e.to_string())?;
        let (width, height) = image.dimensions();
        let size = super::fit_within(width, height, max).unwrap_or((width, height));
        let (mut lines, word_height) = stages.time("recognize", || read(&engine, image, size))?;
        // Windows OCR misreads or misses small text, such as interface text at 100% display
        // scaling; like Text Grab, read the capture again at a size that makes its words about
        // 40 pixels tall, keeping the first reading if the second finds nothing
        if let Some(size) = super::rescaled_size(word_height, size, max) {
            let (rescaled, _) = stages.time("rescaled", || read(&engine, image, size))?;
            if !rescaled.is_empty() || lines.is_empty() {
                lines = rescaled;
            }
        }
        Ok(OcrResult::arrange(lines))
    }

    /// Read a capture at the given size, returning its lines in capture pixels and the average
    /// height of its words in the pixels it was read at, if it has any.
    fn read(
        engine: &OcrEngine,
        image: &RgbaImage,
        (bitmap_width, bitmap_height): (u32, u32),
    ) -> Result<(Vec<OcrLine>, Option<f64>), AppError> {
        let (width, height) = image.dimensions();
        let resized;
        let source = if (bitmap_width, bitmap_height) == (width, height) {
            image
        } else {
            // shrinking averages neighboring pixels; enlarging keeps strokes sharp
            let filter = if bitmap_width > width {
                FilterType::CatmullRom
            } else {
                FilterType::Triangle
            };
            resized = image::imageops::resize(image, bitmap_width, bitmap_height, filter);
            &resized
        };
        // SoftwareBitmap reads BGRA
        let mut pixels = source.as_raw().clone();
        for pixel in pixels.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
        }
        let buffer =
            CryptographicBuffer::CreateFromByteArray(&pixels).map_err(|e| e.to_string())?;
        let bitmap = SoftwareBitmap::CreateCopyFromBuffer(
            &buffer,
            BitmapPixelFormat::Bgra8,
            bitmap_width as i32,
            bitmap_height as i32,
        )
        .map_err(|e| e.to_string())?;
        let result = engine
            .RecognizeAsync(&bitmap)
            .and_then(|operation| operation.join())
            .map_err(|e| e.to_string())?;

        // boxes are scaled back to the captured image
        let scale_x = f64::from(width) / f64::from(bitmap_width);
        let scale_y = f64::from(height) / f64::from(bitmap_height);
        let mut lines = Vec::new();
        let mut word_heights = Vec::new();
        for line in result.Lines().map_err(|e| e.to_string())? {
            // words and their rectangles in captured image pixels
            let mut words = Vec::new();
            for word in line.Words().map_err(|e| e.to_string())? {
                let text = word.Text().map_err(|e| e.to_string())?.to_string();
                let rect = word.BoundingRect().map_err(|e| e.to_string())?;
                word_heights.push(f64::from(rect.Height));
                let (left, top) = (f64::from(rect.X) * scale_x, f64::from(rect.Y) * scale_y);
                let right = left + f64::from(rect.Width) * scale_x;
                let bottom = top + f64::from(rect.Height) * scale_y;
                words.push((text, [left, top, right, bottom]));
            }
            lines.extend(split_line(&words));
        }
        let word_height = (!word_heights.is_empty())
            .then(|| word_heights.iter().sum::<f64>() / word_heights.len() as f64);
        Ok((lines, word_height))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotated_quads_keep_their_center_size_and_angle() {
        // a 40x10 box rotated 90 degrees clockwise around (50, 50)
        let line = OcrLine::from_quad(
            "rotated".into(),
            [(55.0, 30.0), (55.0, 70.0), (45.0, 70.0), (45.0, 30.0)],
        );
        assert!((line.width - 40.0).abs() < 1e-9);
        assert!((line.height - 10.0).abs() < 1e-9);
        assert!((line.x + line.width / 2.0 - 50.0).abs() < 1e-9);
        assert!((line.y + line.height / 2.0 - 50.0).abs() < 1e-9);
        assert!((line.angle - 90.0).abs() < 1e-9);

        // nearly horizontal boxes are treated as horizontal
        let flat = OcrLine::from_quad(
            "flat".into(),
            [(0.0, 0.0), (100.0, 1.0), (100.0, 21.0), (0.0, 20.0)],
        );
        assert_eq!(flat.angle, 0.0);
    }

    fn fragment(text: &str, x: f64, y: f64, width: f64, height: f64) -> OcrLine {
        OcrLine::from_rect(text.into(), x, y, width, height)
    }

    #[test]
    fn a_capture_is_logged_in_one_line_from_shortcut_to_text() {
        let millis = Duration::from_millis;
        let released = Instant::now();
        let mut timeline = CaptureTimeline {
            size: (1240, 470),
            grabbed: millis(42),
            overlay: millis(61),
            released,
            encoded: millis(9),
            painted: Some(millis(85)),
        };
        let mut stages = Stages::default();
        stages.push("prepare", millis(6));
        stages.push("detect", millis(210));
        stages.push("recognize", Duration::from_micros(205_900));
        let lines = vec![
            fragment("first", 0.0, 0.0, 100.0, 20.0),
            fragment("second", 0.0, 30.0, 100.0, 20.0),
        ];
        let times = (released + millis(160), released + millis(590));
        assert_eq!(
            describe_capture(
                7,
                Some(&timeline),
                times,
                "paddle_builtin",
                &stages,
                &Ok(OcrResult::arrange(lines))
            ),
            "Capture 7 (1240x470): grab 42ms, overlay 61ms | after release: PNG 9ms, pin 85ms, \
             OCR started 160ms, done 590ms | paddle_builtin: prepare 6ms, detect 210ms, \
             recognize 205ms -> 2 lines"
        );

        // recognition started on release can end before the pin has painted
        timeline.painted = None;
        let failed: Result<OcrResult, AppError> = Err("Unsupported OCR engine: other".into());
        let line = describe_capture(
            8,
            Some(&timeline),
            times,
            "other",
            &Stages::default(),
            &failed,
        );
        assert!(
            line.ends_with("pin pending, OCR started 160ms, done 590ms | other: - -> failed"),
            "{line}"
        );

        // a capture closed before its recognition ended has no timeline left
        let fallback = OcrResult {
            fallback: true,
            ..OcrResult::default()
        };
        assert_eq!(
            describe_capture(9, None, times, "system", &stages, &Ok(fallback)),
            "Capture 9 (not pinned): system in 430ms: prepare 6ms, detect 210ms, recognize 205ms \
             -> 0 lines (built-in fallback)"
        );
    }

    #[test]
    fn oversized_images_fit_within_the_limit() {
        assert_eq!(fit_within(800, 600, 10000), None);
        assert_eq!(fit_within(10000, 40, 10000), None);
        assert_eq!(fit_within(12000, 3000, 10000), Some((10000, 2500)));
        assert_eq!(fit_within(3000, 15000, 10000), Some((2000, 10000)));
        // a thin strip keeps at least one pixel
        assert_eq!(fit_within(30000, 1, 10000), Some((10000, 1)));
    }

    #[test]
    fn a_started_recognition_is_shared_only_with_requests_reading_the_same_way() {
        let pixels = Arc::new(decode_png(WARM_UP_IMAGE).unwrap());
        let options = OcrOptions {
            engine: "paddle_builtin".into(),
            ..OcrOptions::default()
        };
        // capture 0 is never pinned, so the log line has no timeline
        let recognition = start_recognition(0, &options, OcrInput::Pixels(pixels));
        assert!(recognition.reads_with(&options));
        let differ = |change: fn(&mut OcrOptions)| {
            let mut other = options.clone();
            change(&mut other);
            !recognition.reads_with(&other)
        };
        assert!(differ(|options| options.engine = "system".into()));
        assert!(differ(|options| options.language = Some("en-US".into())));
        assert!(differ(|options| options.fast = true));

        let first = tauri::async_runtime::block_on(recognition.clone().finish()).unwrap();
        assert_eq!(first.lines.len(), 3, "{:?}", first.text);
        assert!(recognition.is_done());
        // a request arriving after the end gets the same result without recognizing again
        let later = tauri::async_runtime::block_on(recognition.finish()).unwrap();
        assert_eq!(later, first);
    }

    #[test]
    fn small_words_are_read_again_at_about_forty_pixels_tall() {
        // UI text at 100% scaling grows threefold, and nothing read is taken for tiny text
        assert_eq!(
            rescaled_size(Some(13.0), (400, 60), 10000),
            Some((1231, 185))
        );
        assert_eq!(rescaled_size(None, (300, 40), 10000), Some((1200, 160)));
        // words that are nearly or already large enough are not read again, nor shrunk
        assert_eq!(rescaled_size(Some(34.0), (400, 60), 10000), None);
        assert_eq!(rescaled_size(Some(80.0), (400, 60), 10000), None);
        // growth stops at the largest image the engine accepts
        assert_eq!(
            rescaled_size(Some(10.0), (2000, 300), 4000),
            Some((4000, 600))
        );
        assert_eq!(rescaled_size(Some(10.0), (3500, 300), 4000), None);
    }

    #[test]
    fn png_size_reads_the_header() {
        let mut header = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        header.extend_from_slice(&640u32.to_be_bytes());
        header.extend_from_slice(&480u32.to_be_bytes());
        assert_eq!(png_size(&header), Some((640, 480)));
        assert_eq!(png_size(b"not a png"), None);
    }

    #[test]
    fn vision_reads_the_chosen_language_before_english() {
        let accurate: Vec<String> = ["en-US", "fr-FR", "zh-Hans", "zh-Hant", "ja-JP", "th-TH"]
            .map(String::from)
            .to_vec();
        let fast: Vec<String> = ["en-US", "fr-FR", "de-DE"].map(String::from).to_vec();
        assert_eq!(
            vision_languages(&accurate, Some("zh-Hans")),
            (vec!["zh-Hans".into(), "en-US".into()], false)
        );
        assert_eq!(
            vision_languages(&accurate, Some("th-TH")),
            (vec!["th-TH".into(), "en-US".into()], false)
        );
        assert_eq!(
            vision_languages(&accurate, Some("en-US")),
            (vec!["en-US".into()], false)
        );
        // without a choice, or one the recognition level cannot read, Vision detects the
        // language among the preferred ones it supports
        let detected = (
            vec![
                "zh-Hans".into(),
                "zh-Hant".into(),
                "en-US".into(),
                "ja-JP".into(),
                "fr-FR".into(),
            ],
            true,
        );
        assert_eq!(vision_languages(&accurate, None), detected);
        assert_eq!(
            vision_languages(&fast, Some("zh-Hans")),
            (vec!["en-US".into(), "fr-FR".into(), "de-DE".into()], true)
        );
    }

    #[test]
    fn code_next_to_chinese_text_gets_its_ascii_punctuation_back() {
        for (read, written) in [
            (
                "def total（items, rate=0.13）：",
                "def total(items, rate=0.13):",
            ),
            (
                "prices = ［i［\"price\"］* i［\"qty\"］ for i in items］",
                "prices = [i[\"price\"]* i[\"qty\"] for i in items]",
            ),
            (
                "＄ curl -sS https：//example.com",
                "$ curl -sS https://example.com",
            ),
            ("｝）；", "});"),
            ("if left［i】 <= right［j］：", "if left[i】 <= right[j]:"),
            // only the code before a comment, which keeps the punctuation of its language
            (
                "if （count ［key］>0）｛// 已经存在（旧值）",
                "if (count [key]>0){// 已经存在（旧值）",
            ),
            ("total = sum（items） ＃求和", "total = sum(items) #求和"),
            ("＃ 计算总价（含税）", "# 计算总价（含税）"),
        ] {
            assert_eq!(narrow_punctuation(read), written);
        }
    }

    #[test]
    fn chinese_and_japanese_text_keep_their_punctuation() {
        for text in [
            "下面的函数会计算订单总价（含税），调用前请先登录：",
            "合計：３点（税込）",
            "12.5%（USD）。",
            "ＴＥＬ：０３（１２３４）５６７８",
            "官网（https://example.com）",
            "（https://example.com 官网）",
            "（PR #12 已合并）",
            "（C# 语言）",
        ] {
            assert_eq!(narrow_punctuation(text), text);
        }
    }

    #[test]
    fn windows_lines_split_where_words_are_far_apart() {
        let word =
            |text: &str, left: f64, right: f64| (text.to_string(), [left, 10.0, right, 30.0]);
        let fragments = split_line(&[
            word("Name", 0.0, 44.0),
            word("Jane", 200.0, 240.0),
            word("Doe", 246.0, 280.0),
            word("截图", 400.0, 440.0),
            word("识字", 442.0, 482.0),
        ]);
        let texts: Vec<&str> = fragments.iter().map(|line| line.text.as_str()).collect();
        assert_eq!(texts, ["Name", "Jane Doe", "截图识字"]);
        let second = &fragments[1];
        assert_eq!(
            (second.x, second.y, second.width, second.height),
            (200.0, 10.0, 80.0, 20.0)
        );
        assert!(split_line(&[]).is_empty());
    }

    #[test]
    fn words_join_without_spaces_between_cjk_characters() {
        assert_eq!(join_words(&["你", "好", "世界"]), "你好世界");
        assert_eq!(join_words(&["Hello", "world"]), "Hello world");
        assert_eq!(join_words(&["使用", "OCR", "识别"]), "使用OCR识别");
        assert_eq!(join_words(&["", "a", "b"]), "a b");
        // Korean words keep their spaces; Japanese still joins like Chinese
        assert_eq!(join_words(&["안녕하세요", "세계"]), "안녕하세요 세계");
        assert_eq!(join_words(&["ㄱㄴ", "ㄷ"]), "ㄱㄴ ㄷ");
        assert_eq!(join_words(&["こんにちは", "世界"]), "こんにちは世界");
    }
}
