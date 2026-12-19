import { ocrEngine, ocrLanguage, ocrMergeLines } from '$lib/stores.svelte';
import type { OcrEngine, OcrResult } from '$lib/types';
import { invoke } from '@tauri-apps/api/core';

/**
 * Get the OCR engine chosen in settings.
 *
 * @returns the built-in engine if chosen, otherwise the system engine
 */
export async function selectedOcrEngine(): Promise<OcrEngine> {
  await ocrEngine.ready;
  return ocrEngine.current === 'paddle_builtin' ? 'paddle_builtin' : 'system';
}

/**
 * Recognize text in a pinned screenshot.
 *
 * The first request with the engine chosen in settings gets the recognition the native side
 * started when the selection was released, if it did.
 *
 * @param captureId - pinned capture; fails if it has been closed or replaced
 * @param engine - engine to read it with
 * @returns recognized text, with each row or each paragraph on a line, and the position of each line
 */
export async function recognizeCapture(captureId: number, engine: OcrEngine): Promise<OcrResult> {
  await Promise.all([ocrLanguage.ready, ocrMergeLines.ready]);
  return invoke<OcrResult>('recognize_captured_image', {
    engine,
    captureId,
    // only the system engines read it; the built-in one reads Chinese and English
    language: ocrLanguage.current || null,
    mergeLines: ocrMergeLines.current
  });
}
