<script lang="ts">
  import { m } from '$lib/paraglide/messages';
  import type { AnnotationTool, OcrLine } from '$lib/types';
  import { invoke } from '@tauri-apps/api/core';
  import { emitTo, listen } from '@tauri-apps/api/event';
  import XIcon from 'phosphor-svelte/lib/XIcon';
  import { onMount, tick } from 'svelte';
  import { fade } from 'svelte/transition';

  // OCR result for a capture, sent by the main window; quiet mode shortcuts add a notice of what
  // was done with the text, shown until the main window closes the pin, and the first reading by
  // the built-in engine in place of an unavailable system engine says so for a few seconds
  type OcrNotice = 'copied' | 'empty' | 'fallback';
  type OcrPayload = {
    captureId: number;
    recognizing?: boolean;
    text?: string;
    lines?: OcrLine[];
    error?: string;
    notice?: OcrNotice;
  };

  // recognized text size relative to its line box, which includes some space around the glyphs;
  // boxes that are too tall for their text are corrected by fitting the width
  const FONT_HEIGHT_RATIO = 0.85;
  // smallest font size for recognized text in CSS pixels
  const MIN_FONT_SIZE = 6;
  // widest horizontal stretch used to make recognized text span its line box
  const MAX_TEXT_STRETCH = 1.15;
  // lowest contrast ratio accepted between a sampled text color and its background
  const MIN_TEXT_CONTRAST = 3;

  // capture currently shown and its image
  let captureId: number | null = $state(null);
  let imageUrl = $state('');
  // the shown image as captured, copied as it is while nothing is drawn on it
  let imageFile: Blob | null = null;
  let naturalWidth = $state(0);
  let naturalHeight = $state(0);

  // window content size in CSS pixels
  let viewWidth = $state(0);
  let viewHeight = $state(0);

  // recognition state
  let status = $state<'idle' | 'recognizing' | 'done' | 'empty' | 'error'>('idle');
  let lines: OcrLine[] = $state([]);
  let text = $state('');

  // annotation tool chosen in the docked toolbar; the recognized text is hidden while drawing
  let tool: AnnotationTool | null = $state(null);
  let strokeColor = $state('#ef4444');
  let strokeWidth = $state(4);

  // show the text over the annotations while the pointer is on the toolbar's OCR results
  let textPreview = $state(false);

  // annotation drawn on the capture, in CSS pixels
  type Shape = { tool: AnnotationTool; color: string; width: number; points: { x: number; y: number }[] };
  // replaced rather than mutated, so long brush strokes are not deeply proxied
  let shapes: Shape[] = $state.raw([]);
  let drawing: Shape | null = $state.raw(null);
  // annotations taken back by undo, most recent last; drawing a new one clears them
  let undone: Shape[] = [];

  const textVisible = $derived(status === 'done' && naturalWidth > 0 && (tool === null || textPreview));

  // short confirmation after copying
  let copied = $state(false);
  let copiedTimer: ReturnType<typeof setTimeout> | null = null;

  // how long the notice that the built-in engine stood in for the system one stays
  const FALLBACK_NOTICE_MS = 5000;

  // notice sent with an OCR result
  let notice: OcrNotice | null = $state(null);
  let noticeTimer: ReturnType<typeof setTimeout> | null = null;
  const badge = $derived(
    notice === 'empty'
      ? m.ocr_no_text()
      : notice === 'fallback'
        ? m.ocr_fallback_notice()
        : notice === 'copied' || copied
          ? m.ocr_text_copied()
          : ''
  );

  // result that arrived before the capture it belongs to was shown
  let pendingResult: OcrPayload | null = null;

  // text layer element holding one element per line
  let textLayer: HTMLDivElement | null = $state(null);

  // selected text the toolbar last heard of
  let reportedSelection = '';

  // shown image, drawn again with its annotations when the image is copied
  let imageElement: HTMLImageElement | null = $state(null);

  // a copy that closes the pin is in progress
  let copying = false;

  // image pixels to CSS pixels
  const scaleX = $derived(naturalWidth ? viewWidth / naturalWidth : 1);
  const scaleY = $derived(naturalHeight ? viewHeight / naturalHeight : 1);

  /**
   * Size a line's text to cover its recognized box.
   *
   * The font size follows the box height, then shrinks if the text would be wider than the box, so
   * glyphs keep their shape instead of being squeezed. Only a slight stretch makes up the rest of the
   * width, since engines pad their boxes differently and the original font is not known.
   *
   * @param node - line text element
   * @param box - box size in CSS pixels
   */
  function fitText(node: HTMLElement, box: { width: number; height: number }) {
    const update = ({ width, height }: { width: number; height: number }) => {
      node.style.transform = '';
      const size = Math.max(MIN_FONT_SIZE, height * FONT_HEIGHT_RATIO);
      node.style.fontSize = `${size}px`;
      // the layout width, which transforms of the rotated line box do not affect
      const natural = node.scrollWidth;
      if (natural <= 0 || width <= 0) {
        return;
      }
      if (natural > width) {
        node.style.fontSize = `${Math.max(MIN_FONT_SIZE, (size * width) / natural)}px`;
      }
      const fitted = node.scrollWidth;
      // squeeze only what the minimum font size cannot, and stretch a little at most
      const scale = Math.min(width / fitted, MAX_TEXT_STRETCH);
      if (fitted > 0 && Math.abs(scale - 1) > 0.01) {
        node.style.transform = `scaleX(${scale})`;
      }
    };
    update(box);
    return { update };
  }

  /**
   * Pick the background and text colors of a recognized line from its pixels.
   *
   * The background is the median color along the box edges, which engines place around the text,
   * and the text color is the average of the pixels that differ most from it. Text that would be
   * hard to read falls back to black or white.
   *
   * @param data - RGBA pixels of the line's bounding rectangle
   * @param width - rectangle width in pixels
   * @param height - rectangle height in pixels
   * @returns CSS colors, or null for an empty rectangle
   */
  function pickLineColors(
    data: ArrayLike<number>,
    width: number,
    height: number
  ): { background: string; foreground: string } | null {
    if (width < 1 || height < 1 || data.length < width * height * 4) {
      return null;
    }
    const channels: [number[], number[], number[]] = [[], [], []];
    const addEdge = (x: number, y: number) => {
      const offset = (y * width + x) * 4;
      channels.forEach((values, channel) => values.push(data[offset + channel]));
    };
    for (let x = 0; x < width; x++) {
      addEdge(x, 0);
      if (height > 1) {
        addEdge(x, height - 1);
      }
    }
    for (let y = 1; y < height - 1; y++) {
      addEdge(0, y);
      if (width > 1) {
        addEdge(width - 1, y);
      }
    }
    const background = channels.map((values) => values.sort((a, b) => a - b)[values.length >> 1]);

    // ink is what differs most from the background; anti-aliased edges in between are left out
    let maxDistance = 0;
    const distances = new Float32Array(width * height);
    for (let i = 0; i < distances.length; i++) {
      const offset = i * 4;
      const distance =
        Math.abs(data[offset] - background[0]) +
        Math.abs(data[offset + 1] - background[1]) +
        Math.abs(data[offset + 2] - background[2]);
      distances[i] = distance;
      maxDistance = Math.max(maxDistance, distance);
    }
    let foreground = [0, 0, 0];
    if (maxDistance > 0) {
      const sum = [0, 0, 0];
      let count = 0;
      for (let i = 0; i < distances.length; i++) {
        if (distances[i] >= maxDistance * 0.6) {
          const offset = i * 4;
          sum[0] += data[offset];
          sum[1] += data[offset + 1];
          sum[2] += data[offset + 2];
          count++;
        }
      }
      foreground = sum.map((value) => Math.round(value / count));
    }

    // relative luminance and contrast ratio as defined by WCAG
    const luminance = (color: number[]) => {
      const [r, g, b] = color.map((value) => {
        const c = value / 255;
        return c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
      });
      return 0.2126 * r + 0.7152 * g + 0.0722 * b;
    };
    const backgroundLuminance = luminance(background);
    const foregroundLuminance = luminance(foreground);
    const contrast =
      (Math.max(backgroundLuminance, foregroundLuminance) + 0.05) /
      (Math.min(backgroundLuminance, foregroundLuminance) + 0.05);
    if (contrast < MIN_TEXT_CONTRAST) {
      // whichever of black and white stands out more
      foreground = backgroundLuminance > 0.179 ? [0, 0, 0] : [255, 255, 255];
    }
    const css = (color: number[]) => `rgb(${color.join(' ')})`;
    return { background: css(background), foreground: css(foreground) };
  }

  /**
   * Sample the colors behind and of each recognized line in the shown capture.
   *
   * @param image - loaded capture image
   * @param targets - recognized lines in image pixels
   * @returns colors for each line, null where none could be read
   */
  function sampleLineColors(image: HTMLImageElement, targets: OcrLine[]) {
    const canvas = document.createElement('canvas');
    canvas.width = image.naturalWidth;
    canvas.height = image.naturalHeight;
    const context = canvas.getContext('2d', { willReadFrequently: true });
    if (!context) {
      return [];
    }
    context.drawImage(image, 0, 0);
    const colors = targets.map((line) => {
      // axis-aligned bounds of the rotated box
      const radians = (line.angle * Math.PI) / 180;
      const cos = Math.abs(Math.cos(radians));
      const sin = Math.abs(Math.sin(radians));
      const halfWidth = (line.width * cos + line.height * sin) / 2;
      const halfHeight = (line.width * sin + line.height * cos) / 2;
      const centerX = line.x + line.width / 2;
      const centerY = line.y + line.height / 2;
      const left = Math.max(0, Math.floor(centerX - halfWidth));
      const top = Math.max(0, Math.floor(centerY - halfHeight));
      const right = Math.min(canvas.width, Math.ceil(centerX + halfWidth));
      const bottom = Math.min(canvas.height, Math.ceil(centerY + halfHeight));
      if (right <= left || bottom <= top) {
        return null;
      }
      const { data } = context.getImageData(left, top, right - left, bottom - top);
      return pickLineColors(data, right - left, bottom - top);
    });
    // release the bitmap right away instead of waiting for garbage collection
    canvas.width = 0;
    canvas.height = 0;
    return colors;
  }

  // colors of each recognized line, sampled once the capture and its lines are both shown
  let lineColors: ({ background: string; foreground: string } | null)[] = $state.raw([]);
  $effect(() => {
    const image = imageElement;
    const targets = lines;
    if (status !== 'done' || !image || naturalWidth === 0 || targets.length === 0) {
      lineColors = [];
      return;
    }
    try {
      lineColors = sampleLineColors(image, targets);
    } catch (error) {
      console.error(`Failed to sample recognized line colors: ${error}`);
      lineColors = [];
    }
  });

  /**
   * Leave out lines without text or size, which the text layer cannot show.
   *
   * A left-out line that ended a row passes its line break to the line before it, so copied
   * selections still break where the recognized text does.
   *
   * @param recognized - lines in reading order
   * @returns lines to show
   */
  function shownLines(recognized: OcrLine[]): OcrLine[] {
    const shown: OcrLine[] = [];
    for (const line of recognized) {
      if (line.text.trim() && line.width > 0 && line.height > 0) {
        shown.push(line);
      } else if (shown.length > 0 && line.separator.includes('\n')) {
        shown[shown.length - 1] = { ...shown[shown.length - 1], separator: line.separator };
      }
    }
    return shown;
  }

  /**
   * Join the selected parts of recognized lines the way the recognized text joins the lines.
   *
   * @param parts - selected text of each line, in reading order, with the line's index
   * @param separators - what follows each line in the recognized text
   * @returns selected text
   */
  function joinSelectedLines(parts: { index: number; text: string }[], separators: string[]): string {
    return parts
      .map(({ index, text }, i) => {
        const next = parts[i + 1];
        if (!next) {
          return text;
        }
        // a line skipped between two parts may still have ended a row
        const between = separators.slice(index, next.index);
        return text + (between.filter((separator) => separator.includes('\n')).pop() ?? between[0] ?? '\n');
      })
      .join('');
  }

  /**
   * Apply an OCR result if it belongs to the shown capture.
   *
   * @param payload - result sent by the main window
   * @returns whether the result was applied
   */
  function applyResult(payload: OcrPayload): boolean {
    if (payload.captureId !== captureId) {
      return false;
    }
    showNotice(payload.notice ?? null);
    if (payload.recognizing) {
      status = 'recognizing';
      return true;
    }
    if (payload.error) {
      status = 'error';
      return true;
    }
    text = payload.text ?? '';
    lines = shownLines(payload.lines ?? []);
    status = text.trim() ? 'done' : 'empty';
    return true;
  }

  /**
   * Show a new capture and wait for its OCR result.
   *
   * @param id - capture identifier
   */
  async function load(id: number) {
    reset();
    captureId = id;
    if (pendingResult && applyResult(pendingResult)) {
      pendingResult = null;
    }
    // recognition may have started before this page was listening
    emitTo('main', 'pin-ocr-request', { captureId: id }).catch((error) =>
      console.error(`Failed to request OCR result: ${error}`)
    );
    try {
      // raw responses arrive as a number array once IPC has fallen back to postMessage
      const response = await invoke<ArrayBuffer | number[]>('get_captured_image', { captureId: id });
      if (captureId !== id) {
        return;
      }
      const bytes = response instanceof ArrayBuffer ? response : new Uint8Array(response);
      imageFile = new Blob([bytes], { type: 'image/png' });
      imageUrl = URL.createObjectURL(imageFile);
    } catch (error) {
      console.error(`Failed to load captured image: ${error}`);
    }
  }

  /**
   * Show the notice sent with a result, removing the one about the fallback engine after a while.
   *
   * @param next - notice to show, or null for none
   */
  function showNotice(next: OcrNotice | null) {
    if (noticeTimer) {
      clearTimeout(noticeTimer);
      noticeTimer = null;
    }
    notice = next;
    if (next === 'fallback') {
      noticeTimer = setTimeout(() => {
        noticeTimer = null;
        notice = null;
      }, FALLBACK_NOTICE_MS);
    }
  }

  /**
   * Forget the shown capture.
   */
  function reset() {
    if (imageUrl) {
      URL.revokeObjectURL(imageUrl);
    }
    captureId = null;
    imageFile = null;
    imageUrl = '';
    naturalWidth = 0;
    naturalHeight = 0;
    status = 'idle';
    lines = [];
    text = '';
    tool = null;
    textPreview = false;
    shapes = [];
    drawing = null;
    undone = [];
    copied = false;
    showNotice(null);
    window.getSelection()?.removeAllRanges();
    reportedSelection = '';
  }

  /**
   * Close the pinned capture and give focus back to the source application.
   */
  async function close() {
    try {
      await invoke('close_pin', { captureId, restoreFocus: true });
    } catch (error) {
      console.error(`Failed to close pin: ${error}`);
    }
  }

  /**
   * Get the selected part of the recognized text, joined the way the whole text is.
   *
   * @returns selected text, or an empty string when nothing in the text layer is selected
   */
  function selectedText(): string {
    const selection = window.getSelection();
    if (!textLayer || !selection || selection.rangeCount === 0 || selection.isCollapsed) {
      return '';
    }
    const range = selection.getRangeAt(0);
    const parts: { index: number; text: string }[] = [];
    for (const element of textLayer.querySelectorAll<HTMLElement>('[data-ocr-line]')) {
      if (!range.intersectsNode(element)) {
        continue;
      }
      const part = document.createRange();
      part.selectNodeContents(element);
      if (range.compareBoundaryPoints(Range.START_TO_START, part) > 0) {
        part.setStart(range.startContainer, range.startOffset);
      }
      if (range.compareBoundaryPoints(Range.END_TO_END, part) < 0) {
        part.setEnd(range.endContainer, range.endOffset);
      }
      const value = part.toString();
      if (value) {
        parts.push({ index: Number(element.dataset.ocrLine), text: value });
      }
    }
    return joinSelectedLines(
      parts,
      lines.map((line) => line.separator)
    );
  }

  /**
   * Tell the toolbar which part of the recognized text is selected, for its actions to use.
   */
  function reportSelection() {
    const value = selectedText();
    if (captureId === null || value === reportedSelection) {
      return;
    }
    reportedSelection = value;
    emitTo('toolbar', 'pin-selection', { captureId, text: value }).catch((error) =>
      console.error(`Failed to report selected text: ${error}`)
    );
  }

  /**
   * Copy the selected text, or all recognized text when nothing is selected.
   */
  async function copy() {
    const value = selectedText() || text;
    if (!value) {
      return;
    }
    try {
      await invoke('set_clipboard_text', { text: value });
      copied = true;
      if (copiedTimer) {
        clearTimeout(copiedTimer);
      }
      copiedTimer = setTimeout(() => (copied = false), 1200);
    } catch (error) {
      console.error(`Failed to copy recognized text: ${error}`);
    }
  }

  /**
   * Get the capture with its annotations at the image's own resolution.
   *
   * Without annotations it is the captured image itself: drawing it again takes about a second
   * for a 5K display and turns wide-gamut colors into sRGB.
   *
   * @returns PNG bytes
   */
  async function renderImage(): Promise<ArrayBuffer> {
    if (shapes.length === 0 && imageFile) {
      return imageFile.arrayBuffer();
    }
    if (!imageElement || !naturalWidth || !naturalHeight || !viewWidth || !viewHeight) {
      throw new Error('The captured image is not loaded');
    }
    const canvas = document.createElement('canvas');
    canvas.width = naturalWidth;
    canvas.height = naturalHeight;
    const context = canvas.getContext('2d');
    if (!context) {
      throw new Error('Canvas is not available');
    }
    context.drawImage(imageElement, 0, 0);

    // annotations are kept in CSS pixels and drawn the same way as on screen
    context.scale(naturalWidth / viewWidth, naturalHeight / viewHeight);
    context.lineCap = 'round';
    for (const shape of shapes) {
      const first = shape.points[0];
      const last = shape.points[shape.points.length - 1];
      context.strokeStyle = shape.color;
      context.fillStyle = shape.color;
      context.lineWidth = shape.width;
      context.lineJoin = 'round';
      context.beginPath();
      if (shape.tool === 'rectangle') {
        context.lineJoin = 'miter';
        context.rect(
          Math.min(first.x, last.x),
          Math.min(first.y, last.y),
          Math.abs(last.x - first.x),
          Math.abs(last.y - first.y)
        );
        context.stroke();
      } else if (shape.tool === 'arrow') {
        const arrow = arrowGeometry(shape);
        if (!arrow) {
          continue;
        }
        context.moveTo(arrow.start.x, arrow.start.y);
        context.lineTo(arrow.shaftEnd.x, arrow.shaftEnd.y);
        context.stroke();
        context.beginPath();
        arrow.head.forEach((point) => context.lineTo(point.x, point.y));
        context.closePath();
        context.fill();
        context.lineWidth = 1;
        context.stroke();
      } else {
        shape.points.forEach((point) => context.lineTo(point.x, point.y));
        context.stroke();
      }
    }

    const blob = await new Promise<Blob | null>((resolve) => canvas.toBlob(resolve, 'image/png'));
    if (!blob) {
      throw new Error('Failed to encode the image');
    }
    return blob.arrayBuffer();
  }

  /**
   * Copy the capture with its annotations, or the recognized text, then close the pin.
   * Selected text is copied instead of all of it, as with the copy shortcut.
   *
   * @param kind - what to copy
   */
  async function copyAndClose(kind: 'image' | 'text') {
    const id = captureId;
    if (copying || id === null) {
      return;
    }
    copying = true;
    try {
      if (kind === 'image') {
        const png = await renderImage();
        if (captureId !== id) {
          return;
        }
        // sent as the raw request body rather than a JSON number array
        await invoke('set_clipboard_image', png);
      } else {
        const value = selectedText() || text;
        if (!value) {
          return;
        }
        await invoke('set_clipboard_text', { text: value });
      }
      if (captureId === id) {
        await close();
      }
    } catch (error) {
      console.error(`Failed to copy ${kind}: ${error}`);
    } finally {
      copying = false;
    }
  }

  /**
   * Annotation history command of a key press: Cmd/Ctrl+Z undoes, Cmd/Ctrl+Shift+Z and Ctrl+Y redo.
   *
   * @param event - key press
   * @returns the command, or null for any other key
   */
  function historyCommand(event: Pick<KeyboardEvent, 'key' | 'metaKey' | 'ctrlKey' | 'shiftKey'>) {
    if (!event.metaKey && !event.ctrlKey) {
      return null;
    }
    const key = event.key.toLowerCase();
    if (key === 'z') {
      return event.shiftKey ? 'redo' : 'undo';
    }
    return key === 'y' && event.ctrlKey && !event.shiftKey ? 'redo' : null;
  }

  function handleKeyDown(event: KeyboardEvent) {
    const modifier = event.metaKey || event.ctrlKey;
    const history = historyCommand(event);
    if (event.key === 'Escape') {
      event.preventDefault();
      const selection = window.getSelection();
      if (selection && !selection.isCollapsed) {
        // the first Escape only clears selected text
        selection.removeAllRanges();
      } else {
        close();
      }
    } else if (modifier && event.key.toLowerCase() === 'c') {
      event.preventDefault();
      copy();
    } else if (history) {
      event.preventDefault();
      if (history === 'undo') {
        undo();
      } else {
        redo();
      }
    } else if (modifier && event.key.toLowerCase() === 'a' && textLayer && textVisible) {
      // select the recognized text only, not the buttons
      event.preventDefault();
      const range = document.createRange();
      range.selectNodeContents(textLayer);
      const selection = window.getSelection();
      selection?.removeAllRanges();
      selection?.addRange(range);
    }
  }

  /**
   * Tell the toolbar how many annotations can be undone.
   */
  function reportAnnotations() {
    if (captureId === null) {
      return;
    }
    emitTo('toolbar', 'pin-annotations', { captureId, count: shapes.length }).catch((error) =>
      console.error(`Failed to report annotations: ${error}`)
    );
  }

  /**
   * Remove the latest annotation.
   */
  function undo() {
    if (shapes.length > 0) {
      undone = [...undone, shapes[shapes.length - 1]];
      shapes = shapes.slice(0, -1);
      reportAnnotations();
    }
  }

  /**
   * Bring back the latest annotation removed by undo.
   */
  function redo() {
    if (undone.length > 0) {
      shapes = [...shapes, undone[undone.length - 1]];
      undone = undone.slice(0, -1);
      reportAnnotations();
    }
  }

  /**
   * Build the shaft and head of an arrow.
   *
   * @param shape - arrow annotation with start and end points
   * @returns shaft end point and head triangle corners, or null for a zero-length arrow
   */
  function arrowGeometry(shape: Shape) {
    const [start, end] = [shape.points[0], shape.points[shape.points.length - 1]];
    const length = Math.hypot(end.x - start.x, end.y - start.y);
    if (length < 1) {
      return null;
    }
    const ux = (end.x - start.x) / length;
    const uy = (end.y - start.y) / length;
    const head = Math.min(length, Math.max(10, shape.width * 4));
    const half = head * 0.45;
    const baseX = end.x - ux * head;
    const baseY = end.y - uy * head;
    return {
      start,
      // end the shaft inside the head so its square cap stays hidden
      shaftEnd: { x: baseX + ux * Math.min(head / 2, shape.width), y: baseY + uy * Math.min(head / 2, shape.width) },
      head: [
        { x: end.x, y: end.y },
        { x: baseX - uy * half, y: baseY + ux * half },
        { x: baseX + uy * half, y: baseY - ux * half }
      ]
    };
  }

  /**
   * Whether a finished stroke is large enough to keep.
   *
   * @param shape - annotation being drawn
   */
  function isVisibleShape(shape: Shape): boolean {
    const first = shape.points[0];
    const last = shape.points[shape.points.length - 1];
    if (shape.tool === 'brush') {
      return shape.points.length > 1;
    }
    return Math.abs(last.x - first.x) >= 3 || Math.abs(last.y - first.y) >= 3;
  }

  // window dragging state: pointer and window position when the drag started
  // window position is in placement units; scale converts CSS pixels of pointer movement to them
  let drag: { pointerX: number; pointerY: number; windowX: number; windowY: number; scale: number } | null = null;
  // pointer that pressed on the background; cleared on release, even before the drag starts
  let dragPointer: number | null = null;
  let dragTarget: { x: number; y: number } | null = null;
  let dragMoving = false;

  /**
   * Send the latest drag position, one move request at a time.
   */
  async function flushDrag() {
    if (dragMoving) {
      return;
    }
    dragMoving = true;
    try {
      while (dragTarget) {
        const target = dragTarget;
        dragTarget = null;
        await invoke('move_pin', target);
      }
    } catch (error) {
      console.error(`Failed to move pin: ${error}`);
    } finally {
      dragMoving = false;
    }
  }

  async function handlePointerDown(event: PointerEvent) {
    if (event.button !== 0) {
      return;
    }
    const target = event.target as HTMLElement;
    if (target.closest('button')) {
      return;
    }
    if (tool) {
      // draw instead of moving the window while a tool is selected
      event.preventDefault();
      (event.currentTarget as HTMLElement).setPointerCapture(event.pointerId);
      const point = { x: event.clientX, y: event.clientY };
      drawing = { tool, color: strokeColor, width: strokeWidth, points: [point, point] };
      return;
    }
    // recognized text is selected instead of dragged
    if (target.closest('[data-ocr-line]')) {
      return;
    }
    event.preventDefault();
    window.getSelection()?.removeAllRanges();
    (event.currentTarget as HTMLElement).setPointerCapture(event.pointerId);
    const pointerId = event.pointerId;
    const pointerX = event.screenX;
    const pointerY = event.screenY;
    dragPointer = pointerId;
    try {
      const position = await invoke<{ x: number; y: number; scale: number }>('get_pin_position');
      // a quick click may already have been released while the position was read
      if (dragPointer === pointerId) {
        drag = { pointerX, pointerY, windowX: position.x, windowY: position.y, scale: position.scale };
      }
    } catch (error) {
      console.error(`Failed to start dragging pin: ${error}`);
    }
  }

  function handlePointerMove(event: PointerEvent) {
    if (drawing) {
      const point = { x: event.clientX, y: event.clientY };
      // brushes keep every point; shapes only need their start and end
      const points = drawing.tool === 'brush' ? [...drawing.points, point] : [drawing.points[0], point];
      drawing = { ...drawing, points };
      return;
    }
    if (!drag) {
      return;
    }
    if (!(event.buttons & 1)) {
      // the release happened outside this window
      handlePointerUp();
      return;
    }
    dragTarget = {
      x: drag.windowX + (event.screenX - drag.pointerX) * drag.scale,
      y: drag.windowY + (event.screenY - drag.pointerY) * drag.scale
    };
    flushDrag();
  }

  function handlePointerUp() {
    drag = null;
    dragPointer = null;
    if (drawing) {
      if (isVisibleShape(drawing)) {
        shapes = [...shapes, drawing];
        undone = [];
        reportAnnotations();
      }
      drawing = null;
    }
  }

  onMount(() => {
    let active = true;
    /**
     * Show a capture unless it is already shown, then take keyboard focus.
     *
     * @param id - capture identifier
     */
    const show = async (id: number) => {
      if (id === captureId) {
        return;
      }
      await load(id);
      await tick();
      window.focus();
    };
    const unlistenShow = listen<{ captureId: number }>('show-pin', (event) => show(event.payload.captureId));
    const unlistenResult = listen<OcrPayload>('pin-ocr', (event) => {
      if (!applyResult(event.payload) && (captureId === null || event.payload.captureId > captureId)) {
        // the capture is about to be shown
        pendingResult = event.payload;
      }
    });
    const unlistenTool = listen<{ captureId: number; tool: AnnotationTool | null; color: string; width: number }>(
      'pin-tool',
      (event) => {
        if (event.payload.captureId !== captureId) {
          return;
        }
        tool = event.payload.tool;
        strokeColor = event.payload.color;
        strokeWidth = event.payload.width;
        textPreview = false;
        if (tool) {
          window.getSelection()?.removeAllRanges();
        }
      }
    );
    const unlistenPreview = listen<{ captureId: number; visible: boolean }>('pin-text-preview', (event) => {
      if (event.payload.captureId === captureId) {
        textPreview = event.payload.visible;
      }
    });
    const unlistenUndo = listen<{ captureId: number }>('pin-undo', (event) => {
      if (event.payload.captureId === captureId) {
        undo();
      }
    });
    const unlistenCopy = listen<{ captureId: number; kind: 'image' | 'text' }>('pin-copy', (event) => {
      if (event.payload.captureId === captureId) {
        copyAndClose(event.payload.kind);
      }
    });
    // another selection took over the toolbar, so drawing can no longer be switched off
    const unlistenDetached = listen('pin-toolbar-detached', () => {
      tool = null;
      textPreview = false;
    });
    const unlistenHide = listen('hide-pin', () => {
      drag = null;
      dragPointer = null;
      pendingResult = null;
      reset();
    });

    // the page may only load once its window is first shown, after `show-pin` was sent,
    // so ask for the pinned capture once every listener is in place
    Promise.all([
      unlistenShow,
      unlistenResult,
      unlistenTool,
      unlistenPreview,
      unlistenUndo,
      unlistenCopy,
      unlistenDetached,
      unlistenHide
    ])
      .then(() => invoke<number | null>('get_pinned_capture'))
      .then((id) => {
        // a capture sent after the listeners were ready is already shown
        if (active && id !== null && captureId === null) {
          return show(id);
        }
      })
      .catch((error) => console.error(`Failed to get the pinned capture: ${error}`));

    return () => {
      active = false;
      if (copiedTimer) {
        clearTimeout(copiedTimer);
      }
      reset();
      unlistenShow.then((fn) => fn());
      unlistenResult.then((fn) => fn());
      unlistenHide.then((fn) => fn());
      unlistenTool.then((fn) => fn());
      unlistenPreview.then((fn) => fn());
      unlistenUndo.then((fn) => fn());
      unlistenCopy.then((fn) => fn());
      unlistenDetached.then((fn) => fn());
    };
  });
</script>

<svelte:window onkeydown={handleKeyDown} />
<svelte:document onselectionchange={reportSelection} />

<svelte:head>
  <style>
    html,
    body {
      background: transparent !important;
      overflow: hidden;
    }
  </style>
</svelte:head>

<!-- svelte-ignore a11y_no_static_element_interactions -->
<div
  class="group fixed inset-0 overflow-hidden select-none"
  class:cursor-move={!tool}
  class:cursor-crosshair={!!tool}
  bind:clientWidth={viewWidth}
  bind:clientHeight={viewHeight}
  onpointerdown={handlePointerDown}
  onpointermove={handlePointerMove}
  onpointerup={handlePointerUp}
  onpointercancel={handlePointerUp}
  oncontextmenu={(event) => event.preventDefault()}
>
  {#if imageUrl}
    <img
      bind:this={imageElement}
      src={imageUrl}
      alt=""
      draggable="false"
      class="pointer-events-none absolute inset-0 size-full"
      onerror={() => console.error(`Failed to decode captured image ${captureId}`)}
      onload={(event) => {
        const image = event.currentTarget as HTMLImageElement;
        naturalWidth = image.naturalWidth;
        naturalHeight = image.naturalHeight;
        // the selection overlay waits for this before it disappears
        const id = captureId;
        requestAnimationFrame(() => {
          if (id !== null && id === captureId) {
            invoke('pin_image_ready', { captureId: id }).catch((error) =>
              console.error(`Failed to report pinned image: ${error}`)
            );
          }
        });
      }}
    />
  {/if}

  {#if status === 'recognizing'}
    <!-- scanning sweep while the text is being recognized -->
    <div class="scan pointer-events-none absolute inset-x-0 h-1/3"></div>
  {/if}

  <!-- annotations stay below the recognized text -->
  <svg
    class="pointer-events-none absolute inset-0 size-full"
    fill="none"
    stroke-linecap="round"
    stroke-linejoin="round"
  >
    {#each drawing ? [...shapes, drawing] : shapes as shape, index (index)}
      {@const first = shape.points[0]}
      {@const last = shape.points[shape.points.length - 1]}
      {#if shape.tool === 'rectangle'}
        <rect
          x={Math.min(first.x, last.x)}
          y={Math.min(first.y, last.y)}
          width={Math.abs(last.x - first.x)}
          height={Math.abs(last.y - first.y)}
          stroke={shape.color}
          stroke-width={shape.width}
          stroke-linejoin="miter"
        />
      {:else if shape.tool === 'arrow'}
        {@const arrow = arrowGeometry(shape)}
        {#if arrow}
          <line
            x1={arrow.start.x}
            y1={arrow.start.y}
            x2={arrow.shaftEnd.x}
            y2={arrow.shaftEnd.y}
            stroke={shape.color}
            stroke-width={shape.width}
          />
          <polygon
            points={arrow.head.map((point) => `${point.x},${point.y}`).join(' ')}
            fill={shape.color}
            stroke={shape.color}
            stroke-width="1"
          />
        {/if}
      {:else}
        <polyline
          points={shape.points.map((point) => `${point.x},${point.y}`).join(' ')}
          stroke={shape.color}
          stroke-width={shape.width}
        />
      {/if}
    {/each}
  </svg>

  {#if textVisible}
    <!-- each line is redrawn in the colors sampled from the capture, so the text blends into it -->
    <div class="absolute inset-0" bind:this={textLayer} transition:fade={{ duration: 120 }}>
      {#each lines as line, index (index)}
        {@const width = line.width * scaleX}
        {@const height = line.height * scaleY}
        {@const colors = lineColors[index]}
        <div
          data-ocr-line={index}
          class={[
            'absolute flex cursor-text items-center overflow-visible rounded-[2px] select-text',
            !colors && 'bg-base-100/90 text-base-content'
          ]}
          style:background-color={colors?.background}
          style:color={colors?.foreground}
          style:left="{line.x * scaleX}px"
          style:top="{line.y * scaleY}px"
          style:width="{width}px"
          style:height="{height}px"
          style:transform={line.angle ? `rotate(${line.angle}deg)` : undefined}
        >
          <span class="origin-left leading-none whitespace-pre" use:fitText={{ width, height }}>
            {line.text}
          </span>
        </div>
      {/each}
    </div>
  {/if}

  <!-- the capture covers the very spot it was taken from, so only this border tells it from the screen,
       with a light line inside for blue content; an element of its own because the image would cover an
       outline or border of the container -->
  <div class="pointer-events-none absolute inset-0 border-[1px] border-capture inset-ring inset-ring-white/70"></div>

  <!-- controls appear while hovering the capture -->
  <div
    class="absolute top-1 right-1 flex gap-1 opacity-0 transition-opacity group-hover:opacity-100"
    class:hidden={viewWidth < 64 || viewHeight < 28}
  >
    <!-- the web view lets Tab reach buttons, so WebKit would give the only tabbable element keyboard
         focus, with its focus ring, whenever the pin becomes key; Escape closes the pin instead -->
    <button
      class="flex size-6 cursor-pointer items-center justify-center rounded-sm bg-black/60 text-white hover:bg-black/80"
      title={m.ocr_close_pin()}
      tabindex="-1"
      onclick={close}
    >
      <XIcon class="size-4" />
    </button>
  </div>

  <!-- recognition status is shown in the docked toolbar; quiet mode and the fallback engine add a notice -->
  {#if badge && viewWidth >= 64 && viewHeight >= 24}
    <div
      class="pointer-events-none absolute bottom-1 left-1 max-w-[calc(100%-0.5rem)] truncate rounded-sm bg-black/70 px-1.5 py-0.5 text-xs text-white"
    >
      {badge}
    </div>
  {/if}
</div>

<style>
  .scan {
    background: linear-gradient(
      to bottom,
      transparent,
      color-mix(in oklab, var(--color-capture) 35%, transparent) 85%,
      var(--color-capture)
    );
    animation: scan 1.4s ease-in-out infinite;
  }

  @keyframes scan {
    from {
      top: -33%;
    }
    to {
      top: 100%;
    }
  }
</style>
