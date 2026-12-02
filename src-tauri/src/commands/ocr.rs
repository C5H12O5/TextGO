use super::capture::captured_image;
use crate::error::AppError;
use log::{debug, warn};
use serde::Serialize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

// small image of text; recognizing it once makes an engine load its models
const WARM_UP_IMAGE: &[u8] = include_bytes!("../../models/ocr-warm-up.png");

// engines that have already been warmed up in this process
static SYSTEM_WARMED: AtomicBool = AtomicBool::new(false);
static BUILTIN_WARMED: AtomicBool = AtomicBool::new(false);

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
        }
    }
}

/// Recognized text and the positioned lines it was built from.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct OcrResult {
    pub text: String,
    pub lines: Vec<OcrLine>,
}

impl OcrResult {
    fn from_lines(lines: Vec<OcrLine>) -> Self {
        let text = lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        Self { text, lines }
    }
}

/// Recognize text in a pinned capture.
///
/// `engine` is `system` (Apple Vision / Windows.Media.Ocr) or `paddle_builtin` (bundled PP-OCRv6 models).
/// Fails if `capture_id` is no longer pinned, so results never belong to another screenshot.
#[tauri::command]
pub async fn recognize_captured_image(
    engine: String,
    capture_id: u64,
) -> Result<OcrResult, AppError> {
    let image = captured_image(capture_id)?;
    tauri::async_runtime::spawn_blocking(move || {
        let started = Instant::now();
        let result = match engine.as_str() {
            "system" => recognize_system(&image),
            "paddle_builtin" => builtin::recognize(&image),
            other => Err(format!("Unsupported OCR engine: {}", other).into()),
        };
        debug!("Recognized with {} OCR in {:?}", engine, started.elapsed());
        result
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Recognize a sample image once so the engine's models are loaded before the first capture.
///
/// Apple Vision needs 10-20 seconds for this on Intel Macs. Blocks the calling thread and
/// does nothing if the engine has already been warmed up.
pub fn warm_up_ocr(engine: &str) {
    type Recognize = fn(&[u8]) -> Result<OcrResult, AppError>;
    let (warmed, recognize): (&AtomicBool, Recognize) = match engine {
        "paddle_builtin" => (&BUILTIN_WARMED, builtin::recognize),
        _ => (&SYSTEM_WARMED, recognize_system),
    };
    if warmed.swap(true, Ordering::Relaxed) {
        return;
    }
    let started = Instant::now();
    match recognize(WARM_UP_IMAGE) {
        Ok(_) => debug!("Warmed up {} OCR in {:?}", engine, started.elapsed()),
        Err(error) => {
            // let the next capture try again
            warmed.store(false, Ordering::Relaxed);
            warn!("Failed to warm up {} OCR: {}", engine, error);
        }
    }
}

/// Recognize text with the operating system's OCR engine.
fn recognize_system(image: &[u8]) -> Result<OcrResult, AppError> {
    #[cfg(target_os = "macos")]
    {
        vision::recognize(image)
    }
    #[cfg(target_os = "windows")]
    {
        winrt::recognize(image)
    }
}

/// Join OCR words, omitting the spaces some engines insert between Chinese and Japanese characters.
///
/// Korean separates words with spaces, so Hangul keeps them.
#[cfg(any(target_os = "windows", test))]
fn join_words<S: AsRef<str>>(words: &[S]) -> String {
    fn is_cjk(c: char) -> bool {
        matches!(c,
            '\u{2E80}'..='\u{312F}'   // CJK radicals, punctuation, kana, Bopomofo
            | '\u{3190}'..='\u{9FFF}' // kanbun, strokes, kana extensions, unified ideographs
            | '\u{F900}'..='\u{FAFF}' // CJK compatibility ideographs
            | '\u{FF00}'..='\u{FF9F}' // full-width forms and half-width kana
            | '\u{FFE0}'..='\u{FFEF}' // full-width symbols
        )
    }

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
    use super::{OcrLine, OcrResult};
    use crate::error::AppError;
    use pure_onnx_ocr::{OcrEngine, OcrEngineBuilder};
    use std::sync::Mutex;

    // models and their PaddleOCR configs (the recognition config holds the dictionary)
    const DET_MODEL: &[u8] = include_bytes!("../../models/pp-ocrv6-tiny/det.onnx");
    const DET_CONFIG: &str = include_str!("../../models/pp-ocrv6-tiny/det.yml");
    const REC_MODEL: &[u8] = include_bytes!("../../models/pp-ocrv6-tiny/rec.onnx");
    const REC_CONFIG: &str = include_str!("../../models/pp-ocrv6-tiny/rec.yml");

    // loaded on first use and kept, since it caches inference plans per image size
    static ENGINE: Mutex<Option<OcrEngine>> = Mutex::new(None);

    fn build_engine() -> Result<OcrEngine, AppError> {
        OcrEngineBuilder::new()
            .det_model_bytes(DET_MODEL)
            .det_config_yaml(DET_CONFIG)
            .rec_model_bytes(REC_MODEL)
            .rec_config_yaml(REC_CONFIG)
            .build()
            .map_err(|e| format!("Failed to load built-in PaddleOCR: {}", e).into())
    }

    /// Recognize text with the built-in PaddleOCR engine.
    pub fn recognize(image: &[u8]) -> Result<OcrResult, AppError> {
        let mut engine = ENGINE.lock().unwrap_or_else(|poisoned| {
            // a panic inside the models left the engine in an unknown state; load it again
            ENGINE.clear_poison();
            let mut engine = poisoned.into_inner();
            *engine = None;
            engine
        });
        if engine.is_none() {
            *engine = Some(build_engine()?);
        }
        let results = engine
            .as_ref()
            .ok_or("Built-in PaddleOCR is not loaded")?
            .run_from_bytes(image)
            .map_err(|e| format!("Built-in PaddleOCR failed: {}", e))?;

        let lines = results
            .into_iter()
            .filter(|result| !result.text.trim().is_empty())
            .filter_map(|result| {
                // the box is a closed ring starting at the top-left corner
                let points: Vec<(f64, f64)> = result
                    .bounding_box
                    .exterior()
                    .points()
                    .map(|point| (point.x(), point.y()))
                    .collect();
                let quad = [
                    *points.first()?,
                    *points.get(1)?,
                    *points.get(2)?,
                    *points.get(3)?,
                ];
                Some(OcrLine::from_quad(result.text, quad))
            })
            .collect();
        Ok(OcrResult::from_lines(lines))
    }

    #[cfg(test)]
    mod tests {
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

#[cfg(target_os = "macos")]
mod vision {
    use super::{OcrLine, OcrResult};
    use crate::error::AppError;
    use objc2::rc::{autoreleasepool, Retained};
    use objc2::runtime::AnyObject;
    use objc2::{available, AnyThread};
    use objc2_foundation::{NSArray, NSData, NSDictionary, NSString};
    use objc2_vision::{
        VNImageOption, VNImageRequestHandler, VNRecognizeTextRequest, VNRequest,
        VNRequestTextRecognitionLevel,
    };

    // preferred recognition languages, filtered by what the current macOS supports
    const PREFERRED_LANGUAGES: &[&str] = &[
        "zh-Hans", "zh-Hant", "en-US", "ja-JP", "ko-KR", "fr-FR", "de-DE", "es-ES", "pt-BR",
        "ru-RU",
    ];

    /// Recognize text with Apple's Vision framework.
    pub fn recognize(image: &[u8]) -> Result<OcrResult, AppError> {
        autoreleasepool(|_| {
            let data = NSData::with_bytes(image);
            let options = NSDictionary::<VNImageOption, AnyObject>::new();
            let handler = VNImageRequestHandler::initWithData_options(
                VNImageRequestHandler::alloc(),
                &data,
                &options,
            );

            let request = VNRecognizeTextRequest::new();
            request.setRecognitionLevel(VNRequestTextRecognitionLevel::Accurate);
            request.setUsesLanguageCorrection(true);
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
                        VNRequestTextRecognitionLevel::Accurate,
                        request.revision(),
                    )
                }
            };
            if let Ok(supported) = supported {
                let supported: Vec<String> = supported.iter().map(|l| l.to_string()).collect();
                let languages: Vec<Retained<NSString>> = PREFERRED_LANGUAGES
                    .iter()
                    .filter(|language| supported.iter().any(|s| s == *language))
                    .map(|language| NSString::from_str(language))
                    .collect();
                if !languages.is_empty() {
                    request.setRecognitionLanguages(&NSArray::from_retained_slice(&languages));
                }
            }
            if available!(macos = 13.0) {
                request.setAutomaticallyDetectsLanguage(true);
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
                            Some(OcrLine::from_quad(text, quad))
                        })
                        .collect()
                })
                .unwrap_or_default();
            Ok(OcrResult::from_lines(lines))
        })
    }
}

#[cfg(target_os = "windows")]
mod winrt {
    use super::{join_words, OcrLine, OcrResult};
    use crate::error::AppError;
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

    /// Decode a PNG into BGRA pixels for SoftwareBitmap.
    fn decode_bgra(image: &[u8]) -> Result<(u32, u32, Vec<u8>), AppError> {
        let mut decoder = png::Decoder::new(std::io::Cursor::new(image));
        decoder.set_transformations(png::Transformations::ALPHA | png::Transformations::STRIP_16);
        let mut reader = decoder.read_info().map_err(|e| e.to_string())?;
        let size = reader
            .output_buffer_size()
            .ok_or("Captured image is too large")?;
        let mut pixels = vec![0; size];
        let info = reader.next_frame(&mut pixels).map_err(|e| e.to_string())?;
        pixels.truncate(info.buffer_size());
        if info.color_type != png::ColorType::Rgba || info.bit_depth != png::BitDepth::Eight {
            return Err("Unsupported captured image format".into());
        }
        for pixel in pixels.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
        }
        Ok((info.width, info.height, pixels))
    }

    /// Recognize text with Windows.Media.Ocr using the user's profile languages.
    pub fn recognize(image: &[u8]) -> Result<OcrResult, AppError> {
        let _com = ComGuard::new();
        let (width, height, pixels) = decode_bgra(image)?;

        let max = OcrEngine::MaxImageDimension().map_err(|e| e.to_string())?;
        if width > max || height > max {
            return Err(format!(
                "Selected area is too large for Windows OCR (max {} px)",
                max
            )
            .into());
        }

        let engine = OcrEngine::TryCreateFromUserProfileLanguages().map_err(|_| {
            "Windows OCR is unavailable. Install an OCR-capable language in Windows Settings > Time & language."
        })?;
        let buffer =
            CryptographicBuffer::CreateFromByteArray(&pixels).map_err(|e| e.to_string())?;
        let bitmap = SoftwareBitmap::CreateCopyFromBuffer(
            &buffer,
            BitmapPixelFormat::Bgra8,
            width as i32,
            height as i32,
        )
        .map_err(|e| e.to_string())?;
        let result = engine
            .RecognizeAsync(&bitmap)
            .and_then(|operation| operation.join())
            .map_err(|e| e.to_string())?;

        let mut lines = Vec::new();
        for line in result.Lines().map_err(|e| e.to_string())? {
            let mut texts = Vec::new();
            // union of the word rectangles in image pixels
            let mut bounds: Option<(f64, f64, f64, f64)> = None;
            for word in line.Words().map_err(|e| e.to_string())? {
                texts.push(word.Text().map_err(|e| e.to_string())?.to_string());
                let rect = word.BoundingRect().map_err(|e| e.to_string())?;
                let (left, top) = (rect.X as f64, rect.Y as f64);
                let (right, bottom) = (left + rect.Width as f64, top + rect.Height as f64);
                bounds = Some(match bounds {
                    Some((l, t, r, b)) => (l.min(left), t.min(top), r.max(right), b.max(bottom)),
                    None => (left, top, right, bottom),
                });
            }
            let (left, top, right, bottom) = bounds.unwrap_or_default();
            lines.push(OcrLine::from_rect(
                join_words(&texts),
                left,
                top,
                right - left,
                bottom - top,
            ));
        }
        Ok(OcrResult::from_lines(lines))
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

    #[test]
    fn png_size_reads_the_header() {
        let mut header = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        header.extend_from_slice(&640u32.to_be_bytes());
        header.extend_from_slice(&480u32.to_be_bytes());
        assert_eq!(png_size(&header), Some((640, 480)));
        assert_eq!(png_size(b"not a png"), None);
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
