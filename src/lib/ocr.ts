import { ocrEngine, ocrLanguage } from '$lib/stores.svelte';
import type { OcrResult } from '$lib/types';
import { invoke } from '@tauri-apps/api/core';

/**
 * Recognize text in a pinned screenshot.
 *
 * The first request gets the recognition the native side started when the selection was released,
 * if it did with the same engine and language.
 *
 * @param captureId - pinned capture; fails if it has been closed or replaced
 * @returns recognized text, one detected line per row, and the position of each line
 */
export async function recognizeCapture(captureId: number): Promise<OcrResult> {
  await Promise.all([ocrEngine.ready, ocrLanguage.ready]);
  return invoke<OcrResult>('recognize_captured_image', {
    engine: ocrEngine.current === 'paddle_builtin' ? 'paddle_builtin' : 'system',
    captureId,
    // only Windows OCR reads it; the other engines choose languages themselves
    language: ocrLanguage.current || null
  });
}
