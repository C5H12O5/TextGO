import { createExecutionGuard, execute } from '$lib/executor';
import { ocrAutoRecognize, shortcuts, toolbarPositionOffsetX, toolbarPositionOffsetY } from '$lib/stores.svelte';
import type { OcrEngine, OcrResult, Rule } from '$lib/types';
import { invoke } from '@tauri-apps/api/core';
import { emitTo, listen } from '@tauri-apps/api/event';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { LONG_PRESS_SHORTCUT, OCR_EXCLUDED_ACTIONS, SCRIPT_MARK } from './constants';
import { isMouseShortcut } from './helpers';

// how long the pin of a quiet mode screenshot shows what was done with its text before closing
const QUIET_NOTICE_MS = 1000;

// engines a screenshot can be read with, offered in turn when one finds no text or fails
const OCR_ENGINES: OcrEngine[] = ['system', 'paddle_builtin'];

/**
 * Pinned screenshot waiting for recognition, the shortcut that took it, and the engines that have
 * read it.
 */
type PinnedCapture = { shortcut: string; appId: string; captureId: number; tried: OcrEngine[] };

/**
 * Update case ID in rules with given prefix.
 *
 * @param prefix - case ID prefix
 * @param caseId - current case ID
 * @param newCaseId - new case ID
 */
export function updateCaseId(prefix: string, caseId: string, newCaseId: string) {
  for (const shortcut in shortcuts.current) {
    const s = shortcuts.current[shortcut];
    if (s && s.rules) {
      for (const rule of s.rules) {
        if (rule.case === `${prefix}${caseId}`) {
          rule.case = `${prefix}${newCaseId}`;
        }
      }
    }
  }
}

/**
 * Update action ID in rules with given prefix.
 *
 * @param prefix - action ID prefix
 * @param actionId - current action ID
 * @param newActionId - new action ID
 */
export function updateActionId(prefix: string, actionId: string, newActionId: string) {
  for (const shortcut in shortcuts.current) {
    const s = shortcuts.current[shortcut];
    if (s && s.rules) {
      for (const rule of s.rules) {
        if (rule.action === `${prefix}${actionId}`) {
          rule.action = `${prefix}${newActionId}`;
        }
      }
    }
  }
}

/**
 * Shortcut manager class.
 */
export class Manager {
  private pendingCapture?: { id: number; isCurrent: () => boolean };

  constructor() {
    this.initialize();
  }

  /**
   * Initialize event listeners.
   */
  private async initialize(): Promise<void> {
    if (getCurrentWindow().label === 'main') {
      try {
        // listen for shortcut triggered events from Rust backend
        await listen('shortcut', async (event) => {
          const {
            shortcut,
            selection = '',
            appId,
            captureId,
            pending
          } = event.payload as {
            shortcut: string;
            selection?: string;
            appId?: string;
            captureId?: number;
            pending?: boolean;
          };
          if (pending && captureId !== undefined) {
            this.pendingCapture = { id: captureId, isCurrent: createExecutionGuard(true) };
            return;
          }
          if (captureId !== undefined) {
            const capture = this.pendingCapture;
            if (capture?.id !== captureId) return;
            this.pendingCapture = undefined;
            if (selection.trim()) await this.handleShortcutEvent(shortcut, selection, appId, capture.isCurrent);
            return;
          }
          this.pendingCapture = undefined;
          await this.handleShortcutEvent(shortcut, selection, appId, createExecutionGuard());
        });
        // a screenshot OCR shortcut supersedes earlier gestures as soon as its selection starts
        await listen('capture-started', () => this.supersedeGestures());
        // listen for regions captured by screenshot OCR shortcuts
        await listen('ocr', async (event) => {
          const payload = event.payload as { shortcut: string; appId?: string; captureId: number };
          this.supersedeGestures();
          await this.handleCaptureEvent(payload.shortcut, payload.appId ?? '', payload.captureId);
        });
        // listen for the toolbar OCR button, which may ask for another engine
        await listen<{ captureId: number; engine?: OcrEngine }>('ocr-recognize', async (event) => {
          await this.recognizeCapture(event.payload.captureId, event.payload.engine);
        });
        // a toolbar that was set up late asks again for the status it may have missed
        await listen<{ captureId: number }>('capture-status-request', async (event) => {
          const status = this.captureStatus;
          if (status && status.captureId === event.payload.captureId) {
            await emitTo('toolbar', 'capture-ocr', status).catch((error) => {
              console.error(`Failed to resend OCR status to toolbar: ${error}`);
            });
          }
        });
        // a closed pin's text and matched rules are no longer needed
        await listen<{ captureId: number }>('pin-closed', (event) => this.releaseCapture(event.payload.captureId));
        // a pin page that loaded after recognition started asks for what it missed
        await listen<{ captureId: number }>('pin-ocr-request', async (event) => {
          const result = this.pinResult;
          if (result && result.captureId === event.payload.captureId) {
            await emitTo('pin', 'pin-ocr', result).catch((error) => {
              console.error(`Failed to resend OCR result to pin: ${error}`);
            });
          }
        });
      } catch (error) {
        console.error(`Failed to initialize shortcut event listener: ${error}`);
      }
    }
  }

  /**
   * Invalidate earlier shortcut gestures, so their pending matching or output cannot take the
   * toolbar from a screenshot or type into another application.
   */
  private supersedeGestures(): void {
    this.pendingCapture = undefined;
    try {
      createExecutionGuard();
    } catch (error) {
      console.error(`Failed to supersede earlier shortcuts: ${error}`);
    }
  }

  /**
   * Handle a pinned screenshot by the mode of its shortcut.
   *
   * Toolbar mode, shown as Pin Mode, docks the toolbar and recognizes the capture now or when
   * requested. Quiet mode, shown as Quick Mode, recognizes it right away and uses the text without a toolbar.
   *
   * @param shortcut - triggered OCR shortcut string
   * @param appId - application that was frontmost when the shortcut was pressed
   * @param captureId - pinned capture
   */
  private async handleCaptureEvent(shortcut: string, appId: string, captureId: number): Promise<void> {
    this.capture = { shortcut, appId, captureId, tried: [] };
    try {
      await Promise.all([shortcuts.ready, ocrAutoRecognize.ready]);
      if (this.capture?.captureId !== captureId) {
        return;
      }
      if (shortcuts.current[shortcut]?.mode === 'quiet') {
        await this.recognizeQuietly(captureId);
        return;
      }
      const recognize = ocrAutoRecognize.current;
      await this.showCaptureToolbar(captureId, recognize);
      if (recognize) {
        await this.recognizeCapture(captureId);
      }
    } catch (error) {
      console.error(`Failed to handle screenshot capture: ${error}`);
    }
  }

  /**
   * Dock the toolbar below a pinned screenshot.
   *
   * @param captureId - pinned capture
   * @param recognize - whether recognition is starting, so the toolbar shows progress instead of the OCR button
   */
  private async showCaptureToolbar(captureId: number, recognize: boolean): Promise<void> {
    const payload = JSON.stringify({ rules: [], selection: '', docked: true, capture: { captureId, recognize } });
    await invoke('show_toolbar', { payload, mouse: false, docked: true });
  }

  /**
   * Recognize a capture taken by a quiet mode shortcut and use its text without the toolbar.
   *
   * The first matching rule runs on the text; without one, the text is copied. The pin only shows
   * progress and a short notice before it closes. If recognition fails, the docked toolbar shows
   * why and offers to try again.
   *
   * @param captureId - pinned capture
   */
  private async recognizeQuietly(captureId: number): Promise<void> {
    const capture = this.capture;
    if (capture?.captureId !== captureId || this.recognizingCapture === captureId) {
      return;
    }
    this.recognizingCapture = captureId;
    const isCurrent = () => this.capture?.captureId === captureId;
    try {
      await this.sendToPin({ captureId, recognizing: true });
      let result: OcrResult;
      try {
        result = await this.read(capture);
      } catch (error) {
        const reason = error instanceof Error ? error.message : String(error);
        console.error(`Screenshot OCR failed: ${reason}`);
        if (isCurrent()) {
          // the toolbar asks for this status once it is shown
          const alternative = this.alternativeEngine(capture);
          this.captureStatus = { captureId, status: 'error', error: reason, alternative };
          await this.sendToPin({ captureId, error: reason });
          await this.showCaptureToolbar(captureId, false);
        }
        return;
      }
      if (!isCurrent()) {
        return;
      }
      const recognized = Date.now();
      const text = result.text;
      if (!text.trim()) {
        await this.sendToPin({ captureId, ...result, notice: 'empty' });
        this.closePinLater(captureId);
        return;
      }

      const s = shortcuts.current[capture.shortcut];
      const rulesList =
        s && !s.disabled ? (s.rules ?? []).filter((rule) => !OCR_EXCLUDED_ACTIONS.has(rule.action)) : [];
      const { matchOne } = await import('$lib/matcher');
      const matched = rulesList.length > 0 ? await matchOne(text, rulesList, capture.appId) : null;
      if (!isCurrent()) {
        return;
      }
      // follows the native capture timeline logged when recognition ended
      console.debug(
        `Capture ${captureId}: Quick Mode ${matched ? `runs ${matched.action}` : 'copies the text'} ${Date.now() - recognized} ms after recognition`
      );
      if (matched) {
        // output of earlier shortcuts must not land after this one's
        const guard = createExecutionGuard();
        // close the pin and give focus back to the source application before output
        const { closed, focusRestored } = await invoke<{ closed: boolean; focusRestored: boolean }>('close_pin', {
          captureId,
          restoreFocus: true
        });
        if (!closed || !guard()) {
          return;
        }
        // scripts may type, which would reach whatever application is in front
        if (!focusRestored && matched.action.startsWith(SCRIPT_MARK)) {
          console.warn(`Skipped ${matched.action}: the source application could not be focused`);
          return;
        }
        // recognized text is not selected in any application, so a replacement is shown in a popup
        const rule: Rule = {
          ...matched,
          preview: false,
          outputMode: matched.outputMode === 'replace' ? 'popup' : matched.outputMode
        };
        await execute(rule, text, undefined, guard);
        return;
      }

      await invoke('set_clipboard_text', { text });
      if (isCurrent()) {
        await this.sendToPin({ captureId, ...result, notice: 'copied' });
        this.closePinLater(captureId);
      }
    } catch (error) {
      console.error(`Failed to recognize screenshot: ${error}`);
    } finally {
      if (this.recognizingCapture === captureId) {
        this.recognizingCapture = null;
      }
    }
  }

  /**
   * Close the pin of a quiet mode capture once its notice has been seen, unless the user closed it
   * or took another screenshot meanwhile.
   *
   * @param captureId - pinned capture
   */
  private closePinLater(captureId: number): void {
    setTimeout(() => {
      if (this.capture?.captureId !== captureId) {
        return;
      }
      invoke('close_pin', { captureId, restoreFocus: true }).catch((error) => {
        console.error(`Failed to close pin: ${error}`);
      });
    }, QUIET_NOTICE_MS);
  }

  // pinned capture waiting for recognition and the shortcut that took it
  private capture: PinnedCapture | null = null;

  // whether the pin has told the user that the built-in engine stood in for the system one
  private fallbackNoticed = false;

  /**
   * Recognize a pinned capture and remember which engines have read it.
   *
   * @param capture - pinned capture
   * @param engine - engine to read it with; the one chosen in settings by default
   * @returns recognized text and lines
   */
  private async read(capture: PinnedCapture, engine?: OcrEngine): Promise<OcrResult> {
    // load OCR clients only when a region has been captured
    const { recognizeCapture, selectedOcrEngine } = await import('$lib/ocr');
    const used = engine ?? (await selectedOcrEngine());
    capture.tried.push(used);
    const result = await recognizeCapture(capture.captureId, used);
    // the system engine is unavailable, so the built-in one read the capture instead
    if (result.fallback) {
      capture.tried.push('paddle_builtin');
    }
    return result;
  }

  /**
   * Find an engine to offer after the capture was read without text or failed.
   *
   * @param capture - pinned capture
   * @returns an engine that has not read the capture yet, or null
   */
  private alternativeEngine(capture: PinnedCapture): OcrEngine | null {
    return OCR_ENGINES.find((engine) => !capture.tried.includes(engine)) ?? null;
  }

  // capture currently being recognized
  private recognizingCapture: number | null = null;

  // latest status sent to the docked toolbar
  private captureStatus: ({ captureId: number } & Record<string, unknown>) | null = null;

  // latest recognition state sent to the pin window
  private pinResult: ({ captureId: number } & Record<string, unknown>) | null = null;

  /**
   * Forget a capture whose pin was closed, including its cached text and matched rules.
   * Recognition still running for it then finds it is no longer current.
   *
   * @param captureId - capture whose pin was closed
   */
  private releaseCapture(captureId: number): void {
    if (this.capture?.captureId !== captureId) {
      return;
    }
    this.capture = null;
    this.captureStatus = null;
    this.pinResult = null;
  }

  /**
   * Send recognition state to the pin window, keeping it for a pin page that loads later.
   *
   * @param payload - recognition state for one capture
   */
  private sendToPin(payload: { captureId: number } & Record<string, unknown>): Promise<void> {
    this.pinResult = payload;
    return emitTo('pin', 'pin-ocr', payload).catch((error) => {
      console.error(`Failed to send OCR result to pin: ${error}`);
    });
  }

  /**
   * Recognize a pinned capture and match the shortcut rules against its text.
   *
   * Lines go to the pin window; status and matched rules go to the docked toolbar. An empty or
   * failed reading offers the toolbar an engine that has not read the capture yet.
   *
   * @param captureId - pinned capture to recognize
   * @param engine - engine to read it with; the one chosen in settings by default
   */
  private async recognizeCapture(captureId: number, engine?: OcrEngine): Promise<void> {
    const capture = this.capture;
    if (capture?.captureId !== captureId || this.recognizingCapture === captureId) {
      return;
    }
    this.recognizingCapture = captureId;
    const isCurrent = () => this.capture?.captureId === captureId;
    const report = (payload: Record<string, unknown>) => {
      this.captureStatus = { captureId, ...payload };
      return emitTo('toolbar', 'capture-ocr', this.captureStatus).catch((error) => {
        console.error(`Failed to send OCR status to toolbar: ${error}`);
      });
    };
    try {
      await shortcuts.ready;
      if (!isCurrent()) {
        return;
      }
      await report({ status: 'recognizing' });
      await this.sendToPin({ captureId, recognizing: true });
      let result: OcrResult;
      try {
        result = await this.read(capture, engine);
      } catch (error) {
        const reason = error instanceof Error ? error.message : String(error);
        console.error(`Screenshot OCR failed: ${reason}`);
        // a failure for a replaced screenshot must not displace the current one's cached result
        if (isCurrent()) {
          await report({ status: 'error', error: reason, alternative: this.alternativeEngine(capture) });
          await this.sendToPin({ captureId, error: reason });
        }
        return;
      }
      if (!isCurrent()) {
        return;
      }
      const recognized = Date.now();
      // once per launch, the pin says that the built-in engine stood in for the system one
      const notice = result.fallback && !this.fallbackNoticed ? 'fallback' : null;
      if (notice) {
        this.fallbackNoticed = true;
      }
      // the pin ignores results for a capture it no longer shows
      await this.sendToPin({ captureId, ...result, ...(notice ? { notice } : {}) });
      const text = result.text;
      if (!text.trim()) {
        await report({ status: 'empty', alternative: this.alternativeEngine(capture) });
        return;
      }

      const s = shortcuts.current[capture.shortcut];
      // rules saved before these actions were left out of OCR shortcuts, or imported with a configuration, are skipped
      const rulesList =
        s && !s.disabled ? (s.rules ?? []).filter((rule) => !OCR_EXCLUDED_ACTIONS.has(rule.action)) : [];
      const { matchAll } = await import('$lib/matcher');
      const rules = rulesList.length > 0 ? await matchAll(text, rulesList, capture.appId) : [];
      if (isCurrent()) {
        await report({ status: 'done', rules, selection: text });
        // follows the native capture timeline logged when recognition ended
        console.debug(
          `Capture ${captureId}: text and ${rules.length} matching actions sent ${Date.now() - recognized} ms after recognition`
        );
      }
    } catch (error) {
      console.error(`Failed to recognize screenshot: ${error}`);
      if (isCurrent()) {
        await report({ status: 'error', error: String(error) });
      }
    } finally {
      if (this.recognizingCapture === captureId) {
        this.recognizingCapture = null;
      }
    }
  }

  /**
   * Handle shortcut event.
   *
   * @param shortcut - triggered shortcut string
   * @param selection - selected text
   * @param appId - source application identifier captured by the native shortcut handler
   * @param isCurrent - validity of the original gesture, including time spent capturing it
   * @returns promise resolving after matching/execution; superseded selections are discarded
   */
  private async handleShortcutEvent(
    shortcut: string,
    selection: string,
    appId: string | undefined,
    isCurrent: () => boolean
  ): Promise<void> {
    try {
      await Promise.all([shortcuts.ready, toolbarPositionOffsetX.ready, toolbarPositionOffsetY.ready]);
      if (!isCurrent()) {
        return;
      }

      // handle long press shortcut
      if (LONG_PRESS_SHORTCUT === shortcut) {
        const payload = JSON.stringify({ rules: [{ action: 'paste', shortcut }], selection, mouse: true });
        await invoke('show_toolbar', { payload, mouse: true });
        return;
      }

      // get all rules bound to this shortcut
      const s = shortcuts.current[shortcut];
      if (!s || s.disabled || !s.rules?.length) return;
      const mouse = isMouseShortcut(shortcut);
      // Enabled gestures arrive with their native capture. Only ordinary mouse rules
      // request a selection, so toggling the preference cannot create a fallback read.
      if (mouse && !selection.trim()) {
        selection = await invoke<string>('get_selection', { mouse: true });
        if (!isCurrent() || !selection.trim()) return;
      }

      const { matchAll, matchOne } = await import('$lib/matcher');
      if (!isCurrent()) {
        return;
      }
      if (s.mode === 'toolbar') {
        // find all matching rules
        const rules = await matchAll(selection, s.rules, appId);
        if (!isCurrent()) {
          return;
        }
        if (rules.length === 0) {
          console.warn('No matching rules found');
          return;
        }
        // show toolbar window
        const payload = JSON.stringify({ rules, selection, mouse });
        if (mouse) {
          await invoke('show_toolbar', { payload, mouse });
        } else {
          // slight delay to ensure keyboard event has fully processed
          setTimeout(async () => {
            if (!isCurrent()) {
              return;
            }
            try {
              await invoke('show_toolbar', { payload, mouse });
            } catch (error) {
              console.error(`Failed to show toolbar: ${error}`);
            }
          }, 100);
        }
      } else {
        // find first matching rule
        const rule = await matchOne(selection, s.rules, appId);
        if (!isCurrent()) {
          return;
        }
        if (rule === null) {
          console.warn('No matching rule found');
          return;
        }
        // execute action immediately
        rule.preview = false;
        await execute(rule, selection, undefined, isCurrent);
      }
    } catch (error) {
      console.error(`Failed to handle shortcut event: ${error}`);
    }
  }

  /**
   * Enable or disable a shortcut group and expand or collapse its rules.
   *
   * @param shortcut - shortcut string
   * @param enabled - whether the shortcut should be enabled
   */
  async setEnabled(shortcut: string, enabled: boolean): Promise<void> {
    try {
      const s = shortcuts.current[shortcut];
      if (!s) {
        return;
      }

      if (!isMouseShortcut(shortcut) && (s.rules.length > 0 || s.ocr)) {
        const isRegistered = await invoke('is_shortcut_registered', { shortcut });
        if (enabled && !isRegistered) {
          await invoke('register_shortcut', { shortcut });
        } else if (!enabled && isRegistered) {
          await invoke('unregister_shortcut', { shortcut });
        }
      }

      s.disabled = !enabled;
      s.collapsed = !enabled;
    } catch (error) {
      console.error(`Failed to update shortcut state: ${error}`);
      throw error;
    }
  }

  /**
   * Register rule.
   *
   * @param rule - rule object
   */
  async register(rule: Rule): Promise<void> {
    try {
      const shortcut = rule.shortcut;
      const s = shortcuts.current[shortcut];
      await this.registerKeys(shortcut);
      // save rule to frontend registry
      if (s && s.rules && !s.rules.find((r) => r.id === rule.id)) {
        s.rules.push(rule);
      }
    } catch (error) {
      console.error(`Failed to register rule: ${error}`);
      throw error;
    }
  }

  /**
   * Unregister rule.
   *
   * @param rule - rule object
   */
  async unregister(rule: Rule): Promise<void> {
    try {
      const shortcut = rule.shortcut;
      // remove rule from frontend registry
      const s = shortcuts.current[shortcut];
      if (s && s.rules) {
        const index = s.rules.findIndex((r) => r.id === rule.id);
        if (index !== -1) {
          s.rules.splice(index, 1);
        }
        // unregister backend shortcut when no remaining rules; screenshot OCR works without rules
        if (s.rules.length === 0 && !s.ocr) {
          await this.unregisterKeys(shortcut);
        }
      }
    } catch (error) {
      console.error(`Failed to unregister rule: ${error}`);
      throw error;
    }
  }

  /**
   * Register the keys of a keyboard shortcut group with the backend, unless the group is disabled.
   *
   * Groups are normally registered through their first rule; screenshot OCR groups also work
   * without rules, showing only the OCR button in the toolbar.
   *
   * @param shortcut - shortcut string
   */
  async registerKeys(shortcut: string): Promise<void> {
    if (isMouseShortcut(shortcut) || shortcuts.current[shortcut]?.disabled) {
      return;
    }
    // check if backend shortcut is registered
    if (!(await invoke<boolean>('is_shortcut_registered', { shortcut }))) {
      // register backend shortcut with full shortcut string
      await invoke('register_shortcut', { shortcut });
    }
  }

  /**
   * Unregister the keys of a keyboard shortcut group from the backend if they are registered.
   *
   * @param shortcut - shortcut string
   */
  async unregisterKeys(shortcut: string): Promise<void> {
    if (isMouseShortcut(shortcut)) {
      return;
    }
    if (await invoke<boolean>('is_shortcut_registered', { shortcut })) {
      await invoke('unregister_shortcut', { shortcut });
    }
  }
}

// export singleton instance
export const manager = new Manager();
