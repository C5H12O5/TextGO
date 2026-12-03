<script lang="ts">
  import { m } from '$lib/paraglide/messages';
  import type { AnnotationTool, OcrLine } from '$lib/types';
  import { invoke } from '@tauri-apps/api/core';
  import { emitTo, listen } from '@tauri-apps/api/event';
  import XIcon from 'phosphor-svelte/lib/XIcon';
  import { onMount, tick } from 'svelte';

  // OCR result for a capture, sent by the main window
  type OcrPayload = { captureId: number; recognizing?: boolean; text?: string; lines?: OcrLine[]; error?: string };

  // capture currently shown and its image
  let captureId: number | null = $state(null);
  let imageUrl = $state('');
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

  const textVisible = $derived(status === 'done' && naturalWidth > 0 && (tool === null || textPreview));

  // short confirmation after copying
  let copied = $state(false);
  let copiedTimer: ReturnType<typeof setTimeout> | null = null;

  // result that arrived before the capture it belongs to was shown
  let pendingResult: OcrPayload | null = null;

  // text layer element holding one element per line
  let textLayer: HTMLDivElement | null = $state(null);

  // shown image, drawn again with its annotations when the image is copied
  let imageElement: HTMLImageElement | null = $state(null);

  // a copy that closes the pin is in progress
  let copying = false;

  // image pixels to CSS pixels
  const scaleX = $derived(naturalWidth ? viewWidth / naturalWidth : 1);
  const scaleY = $derived(naturalHeight ? viewHeight / naturalHeight : 1);

  /**
   * Shrink or stretch a line horizontally so its text spans the recognized box.
   *
   * @param node - line text element
   * @param width - target width in CSS pixels
   */
  function fitWidth(node: HTMLElement, width: number) {
    const update = (target: number) => {
      node.style.transform = '';
      const natural = node.scrollWidth;
      if (natural > 0 && target > 0) {
        node.style.transform = `scaleX(${target / natural})`;
      }
    };
    update(width);
    return { update };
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
    if (payload.recognizing) {
      status = 'recognizing';
      return true;
    }
    if (payload.error) {
      status = 'error';
      return true;
    }
    text = payload.text ?? '';
    lines = (payload.lines ?? []).filter((line) => line.text.trim() && line.width > 0 && line.height > 0);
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
      imageUrl = URL.createObjectURL(new Blob([bytes], { type: 'image/png' }));
    } catch (error) {
      console.error(`Failed to load captured image: ${error}`);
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
    copied = false;
    window.getSelection()?.removeAllRanges();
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
   * Get the selected part of the recognized text, keeping one row per line.
   *
   * @returns selected text, or an empty string when nothing in the text layer is selected
   */
  function selectedText(): string {
    const selection = window.getSelection();
    if (!textLayer || !selection || selection.rangeCount === 0 || selection.isCollapsed) {
      return '';
    }
    const range = selection.getRangeAt(0);
    const parts: string[] = [];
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
        parts.push(value);
      }
    }
    return parts.join('\n');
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
   * Draw the capture with its annotations at the image's own resolution.
   *
   * @returns PNG bytes
   */
  async function renderImage(): Promise<ArrayBuffer> {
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

  function handleKeyDown(event: KeyboardEvent) {
    const modifier = event.metaKey || event.ctrlKey;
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
    } else if (modifier && event.key.toLowerCase() === 'z') {
      event.preventDefault();
      undo();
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
      shapes = shapes.slice(0, -1);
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
  class="group fixed inset-0 overflow-hidden outline-1 -outline-offset-1 outline-capture/70 select-none"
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
    <div class="absolute inset-0" bind:this={textLayer}>
      {#each lines as line, index (index)}
        {@const width = line.width * scaleX}
        {@const height = line.height * scaleY}
        <div
          data-ocr-line
          class="absolute flex cursor-text items-center overflow-visible rounded-[2px] bg-base-100/90 text-base-content select-text"
          style:left="{line.x * scaleX}px"
          style:top="{line.y * scaleY}px"
          style:width="{width}px"
          style:height="{height}px"
          style:transform={line.angle ? `rotate(${line.angle}deg)` : undefined}
        >
          <span
            class="origin-left leading-none whitespace-pre"
            style:font-size="{Math.max(6, height * 0.78)}px"
            use:fitWidth={width}
          >
            {line.text}
          </span>
        </div>
      {/each}
    </div>
  {/if}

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

  <!-- recognition status is shown in the docked toolbar -->
  {#if copied && viewWidth >= 64 && viewHeight >= 24}
    <div
      class="pointer-events-none absolute bottom-1 left-1 max-w-[calc(100%-0.5rem)] truncate rounded-sm bg-black/70 px-1.5 py-0.5 text-xs text-white"
    >
      {m.ocr_text_copied()}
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
