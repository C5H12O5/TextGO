<script lang="ts">
  import AnnotationOptions from '$lib/components/AnnotationOptions.svelte';
  import AnnotationTools from '$lib/components/AnnotationTools.svelte';
  import Icon from '$lib/components/Icon.svelte';
  import {
    PROMPT_MARK,
    SCRIPT_MARK,
    SEARCHER_MARK,
    TOOLBAR_ACTION_COUNT,
    TOOLBAR_ANIMATION_DURATION,
    TOOLBAR_AUTO_HIDE_DELAY,
    TOOLBAR_CORNER_RADIUS,
    TOOLBAR_OPACITY
  } from '$lib/constants';
  import {
    CONVERT_ACTIONS,
    createExecutionGuard,
    DEFAULT_ACTIONS,
    execute,
    GENERAL_ACTIONS,
    PROCESS_ACTIONS
  } from '$lib/executor';
  import { CaptureIcon } from '$lib/icons';
  import { m } from '$lib/paraglide/messages';
  import { resolvePhosphorIcon } from '$lib/phosphor';
  import {
    annotationColor,
    annotationWidth,
    prompts,
    scripts,
    searchers,
    toolbarAnimation,
    toolbarAnimationDuration,
    toolbarAutoHide,
    toolbarAutoHideDelay,
    toolbarCornerRadius,
    toolbarMaxActions,
    toolbarOpacity,
    toolbarPosition,
    toolbarSize
  } from '$lib/stores.svelte';
  import type { AnnotationTool, OcrEngine, Rule, WindowPlacement } from '$lib/types';
  import { invoke } from '@tauri-apps/api/core';
  import { LogicalPosition, LogicalSize } from '@tauri-apps/api/dpi';
  import { emitTo, listen } from '@tauri-apps/api/event';
  import { Image } from '@tauri-apps/api/image';
  import { IconMenuItem, Menu } from '@tauri-apps/api/menu';
  import { currentMonitor, getCurrentWindow } from '@tauri-apps/api/window';
  import { type } from '@tauri-apps/plugin-os';
  import { memoize } from 'es-toolkit/function';
  import type { IconComponentProps } from 'phosphor-svelte';
  import ArrowLeftIcon from 'phosphor-svelte/lib/ArrowLeftIcon';
  import ArrowsClockwiseIcon from 'phosphor-svelte/lib/ArrowsClockwiseIcon';
  import CodeIcon from 'phosphor-svelte/lib/CodeIcon';
  import DotsThreeVerticalIcon from 'phosphor-svelte/lib/DotsThreeVerticalIcon';
  import LineVerticalIcon from 'phosphor-svelte/lib/LineVerticalIcon';
  import MagnifyingGlassIcon from 'phosphor-svelte/lib/MagnifyingGlassIcon';
  import RobotIcon from 'phosphor-svelte/lib/RobotIcon';
  import type { Component } from 'svelte';
  import { mount, onMount, tick, unmount, untrack } from 'svelte';
  import { fade, fly, scale, type TransitionConfig } from 'svelte/transition';

  // operating system type
  const osType = type();
  const isWindows = osType === 'windows';

  // bottom safe area offset to avoid taskbar/dock, aligned with Tauri window positioning
  const SAFE_AREA_BOTTOM = 80;

  // current window
  const currentWindow = getCurrentWindow();

  // toolbar initialized state
  let initialized = $state(false);

  // main container element
  let container: HTMLDivElement | null = $state(null);

  // tool row of a docked toolbar, kept centered on the pinned screenshot
  let dockedRow: HTMLDivElement | null = $state(null);

  // current text selection
  let selection: string = $state('');

  // track if mouse is inside toolbar
  let pointerInside = $state(false);
  let hoverEnabled = $state(true);

  // whether the toolbar is rendering as an HTML menu
  let menuMode = $state(false);

  // whether the toolbar is docked below a pinned screenshot OCR capture
  let docked = $state(false);

  // pinned screenshot this toolbar belongs to and its recognition state; after an empty or failed
  // reading, the main window may offer an engine that has not read it yet
  type CaptureState = {
    captureId: number;
    status: 'idle' | 'recognizing' | 'done' | 'empty' | 'error';
    error: string;
    alternative: OcrEngine | null;
  };
  let capture: CaptureState | null = $state(null);

  // selected annotation tool; null shows the recognized text on the pin
  let tool: AnnotationTool | null = $state(null);

  // number of annotations drawn on the pin, for the undo button
  let annotationCount = $state(0);

  // part of the recognized text selected on the pin, which actions use instead of all of it
  let pinSelection = '';

  // toolbar auto-hide state
  let autoHideReady = $state(false);
  let nativeMenuOpen = $state(false);
  let autoHideTimer: ReturnType<typeof setTimeout> | null = null;

  // toolbar action type
  type Action = {
    id: string;
    icon?: Component<IconComponentProps> | string;
    label: string;
    rule: Rule;
  };

  // matched actions to display
  let actions: Action[] = $state([]);
  let maxVisibleActions = $derived.by(() => {
    const value = toolbarMaxActions.current;
    if (!Number.isFinite(value)) {
      return TOOLBAR_ACTION_COUNT.default;
    }
    return Math.min(TOOLBAR_ACTION_COUNT.max, Math.max(TOOLBAR_ACTION_COUNT.min, Math.trunc(value)));
  });
  let visibleActions: Action[] = $derived(actions.slice(0, maxVisibleActions));
  let overflowActions: Action[] = $derived(actions.slice(maxVisibleActions));

  // scale rem-based toolbar dimensions together and resize an already visible window
  $effect(() => {
    const size = toolbarSize.current;
    document.documentElement.style.fontSize = `${size === 'small' ? 14 : size === 'large' ? 18 : 16}px`;
    untrack(() => {
      if (initialized) {
        // a docked toolbar stays aligned with the pinned screenshot
        void resizeToolbar(false, docked);
      }
    });
    return () => document.documentElement.style.removeProperty('font-size');
  });

  // toolbar corner radius style
  let cornerRadiusStyle = $derived.by(() => {
    const value = toolbarCornerRadius.current;
    if (!Number.isFinite(value)) {
      return `${TOOLBAR_CORNER_RADIUS.default}px`;
    }
    const cornerRadius = Math.min(TOOLBAR_CORNER_RADIUS.max, Math.max(TOOLBAR_CORNER_RADIUS.min, Math.trunc(value)));
    return `${cornerRadius}px`;
  });

  // toolbar opacity value
  let toolbarOpacityValue = $derived.by(() => {
    const value = toolbarOpacity.current;
    return Number.isFinite(value)
      ? Math.min(TOOLBAR_OPACITY.max, Math.max(TOOLBAR_OPACITY.min, Math.trunc(value)))
      : TOOLBAR_OPACITY.default;
  });

  // toolbar background style
  let toolbarBackgroundStyle = $derived.by(() => {
    const opacity = toolbarOpacityValue;
    return `color-mix(in oklab, var(--color-base-200) ${opacity}%, transparent)`;
  });

  // toolbar appearance animation duration in milliseconds
  let animationDuration = $derived.by(() => {
    const value = toolbarAnimationDuration.current;
    return Number.isFinite(value)
      ? Math.min(TOOLBAR_ANIMATION_DURATION.max, Math.max(TOOLBAR_ANIMATION_DURATION.min, Math.trunc(value)))
      : TOOLBAR_ANIMATION_DURATION.default;
  });

  // a docked toolbar lies on the content it was captured from, often in the same colors, so it is
  // opaque with a stronger edge than usual; `border` would force the theme's fainter border color
  const dockedPanelClass =
    'overflow-hidden border-[1px] border-base-content/30 bg-base-200 shadow-[0_1px_3px_rgb(0_0_0/0.35)]';

  /**
   * Play the configured toolbar appearance animation.
   *
   * @param node - element being shown
   * @param params - vertical start offset used by the fly animation
   * @returns transition config using the configured duration; an empty duration shows the element immediately
   */
  function appear(node: Element, { y }: { y: number }): TransitionConfig {
    switch (toolbarAnimation.current) {
      case 'none':
        return { duration: 0 };
      case 'fade':
        return fade(node, { duration: animationDuration });
      case 'scale':
        return scale(node, { start: 0.9, duration: animationDuration });
      default:
        return fly(node, { y, duration: animationDuration });
    }
  }

  // action background style
  let actionBackgroundStyle = $derived.by(() => {
    const opacity = toolbarOpacityValue;
    const centerOpacity = Math.max(18, Math.round((100 - opacity) * 0.72));
    const middleOpacity = Math.round(centerOpacity * 0.42);
    const highlightOpacity = Math.round(centerOpacity * 0.18);
    const colorMix = (color: string, mixOpacity: number) => `color-mix(in oklab, ${color} ${mixOpacity}%, transparent)`;
    const highlightGradient = [
      'linear-gradient(to bottom',
      colorMix('var(--color-base-100)', highlightOpacity),
      'transparent 46%)'
    ].join(', ');
    const actionGlowGradient = [
      'radial-gradient(120% 95% at 50% 48%',
      `${colorMix('var(--color-base-200)', centerOpacity)} 0%`,
      `${colorMix('var(--color-base-200)', middleOpacity)} 48%`,
      'transparent 78%)'
    ].join(', ');
    return `${highlightGradient}, ${actionGlowGradient}`;
  });

  /**
   * Clear the pending toolbar auto-hide timer.
   */
  function clearAutoHideTimer() {
    if (autoHideTimer) {
      clearTimeout(autoHideTimer);
      autoHideTimer = null;
    }
  }

  /**
   * Hide the toolbar after the configured inactivity delay.
   */
  function startAutoHideTimer(value = toolbarAutoHideDelay.current) {
    clearAutoHideTimer();

    if (!toolbarAutoHide.current || !autoHideReady || pointerInside || nativeMenuOpen || docked) {
      return;
    }

    const delay = Number.isFinite(value)
      ? Math.min(TOOLBAR_AUTO_HIDE_DELAY.max, Math.max(TOOLBAR_AUTO_HIDE_DELAY.min, Math.trunc(value)))
      : TOOLBAR_AUTO_HIDE_DELAY.default;

    autoHideTimer = setTimeout(async () => {
      autoHideTimer = null;
      if (!toolbarAutoHide.current || !autoHideReady || pointerInside || nativeMenuOpen || docked) {
        return;
      }

      try {
        await currentWindow.hide();
        autoHideReady = false;
        initialized = false;
        menuMode = false;
      } catch (error) {
        console.error(`Failed to auto-hide toolbar: ${error}`);
      }
    }, delay * 1000);
  }

  $effect(() => {
    const enabled = toolbarAutoHide.current;
    const delay = toolbarAutoHideDelay.current;
    const ready = autoHideReady;
    const hovering = pointerInside;
    const menuOpen = nativeMenuOpen;

    // a docked toolbar stays until its pinned capture is closed
    if (!enabled || !ready || hovering || menuOpen || docked) {
      clearAutoHideTimer();
      return;
    }

    startAutoHideTimer(delay);
  });

  // custom action types
  let actionTypes = $derived([
    {
      mark: SCRIPT_MARK,
      collection: scripts.current,
      defaultIcon: CodeIcon
    },
    {
      mark: PROMPT_MARK,
      collection: prompts.current,
      defaultIcon: RobotIcon
    },
    {
      mark: SEARCHER_MARK,
      collection: searchers.current,
      defaultIcon: MagnifyingGlassIcon
    }
  ]);

  // memoized function to find built-in action
  const findBuiltinAction = memoize((action: string) =>
    [...DEFAULT_ACTIONS, ...GENERAL_ACTIONS, ...CONVERT_ACTIONS, ...PROCESS_ACTIONS].find((a) => a.value === action)
  );

  /**
   * Map rule to toolbar action.
   *
   * @param rule - rule object
   */
  function mapToAction(rule: Rule): Action | undefined {
    const actionId = rule.action;

    // check for custom action types
    for (const type of actionTypes) {
      if (actionId.startsWith(type.mark)) {
        const itemId = actionId.substring(type.mark.length);
        const item = type.collection.find((i) => i.id === itemId);
        if (item) {
          return {
            id: actionId,
            icon: item.icon || type.defaultIcon,
            label: itemId,
            rule: rule
          };
        }
      }
    }

    // check for built-in action
    const builtin = findBuiltinAction(actionId);
    if (builtin) {
      return {
        id: actionId,
        icon: builtin.icon,
        label: builtin.label,
        rule: rule
      };
    }

    return undefined;
  }

  /**
   * Setup toolbar with given rules and selection.
   *
   * @param data - toolbar setup data
   * @param requestId - selection request this setup belongs to; a newer one discards it
   * @returns whether the toolbar window should be shown
   */
  async function setup(
    data: {
      rules: Rule[];
      selection: string;
      mouse?: boolean;
      docked?: boolean;
      capture?: { captureId: number; recognize: boolean };
    },
    requestId: number
  ): Promise<boolean> {
    menuMode = false;
    docked = data?.docked ?? false;
    capture = null;
    tool = null;
    annotationCount = 0;
    pinSelection = '';

    if (!data || !data.rules || !Array.isArray(data.rules)) {
      return false;
    }

    // a pinned screenshot starts with annotation tools; matched actions follow its recognition
    if (data.capture && docked) {
      capture = {
        captureId: data.capture.captureId,
        status: data.capture.recognize ? 'recognizing' : 'idle',
        error: '',
        alternative: null
      };
      actions = [];
      selection = '';
      initialized = true;
      await resizeToolbar(false, true);
      // recognition may have progressed before this window finished loading
      emitTo('main', 'capture-status-request', { captureId: capture.captureId }).catch((error) =>
        console.error(`Failed to request OCR status: ${error}`)
      );
      return true;
    }

    const loaded = await loadActions(data.rules, data.selection);
    if (requestId !== selectionRequestId) {
      // a newer selection owns the toolbar; its own setup decides what is shown
      return false;
    }
    actions = loaded.actions;
    selection = loaded.selection;
    if (actions.length === 0) {
      return false;
    }

    // show native menu directly if no visible actions
    if (maxVisibleActions === 0) {
      if (isWindows) {
        menuMode = true;
        initialized = true;
        await resizeToolbar(data.mouse ?? false, true);
        return true;
      }

      await currentWindow.hide();
      await showNativeMenu(actions);
      return false;
    }

    // mark as initialized
    initialized = true;

    await resizeToolbar(data.mouse ?? false, true);

    return true;
  }

  /**
   * Map rules to toolbar actions and render their previews for the selected text.
   *
   * Previews can be slow, so callers publish the result only if their request is still current.
   *
   * @param rules - matched rules
   * @param text - selected or recognized text
   * @returns actions with their final labels, and the text they act on
   */
  async function loadActions(rules: Rule[], text: string): Promise<{ actions: Action[]; selection: string }> {
    const loaded = rules.map(mapToAction).filter((a) => !!a);
    const loadedText = text || '';

    // replace label with preview result
    for (const action of loaded) {
      if (action.rule.preview) {
        const result = await execute(action.rule, loadedText);
        if (result) {
          action.label = result;
        } else {
          // disable preview if execution failed
          action.rule.preview = false;
        }
      }
    }

    return { actions: loaded, selection: loadedText };
  }

  // keep the pin's stroke in sync with the options row
  $effect(() => {
    void [annotationColor.current, annotationWidth.current];
    untrack(syncAnnotationTool);
  });

  /**
   * Tell the pin which annotation tool, color and width to draw with.
   */
  function syncAnnotationTool() {
    if (!capture) {
      return;
    }
    emitTo('pin', 'pin-tool', {
      captureId: capture.captureId,
      tool,
      color: annotationColor.current,
      width: annotationWidth.current
    }).catch((error) => console.error(`Failed to update annotation tool: ${error}`));
  }

  /**
   * Toggle an annotation tool; the recognized text is hidden while drawing.
   *
   * @param value - tool to select, or null to show the recognized text again
   */
  async function selectTool(value: AnnotationTool | null) {
    const previous = tool;
    tool = value === tool ? null : value;
    syncAnnotationTool();
    // the options row appears with a selected tool
    if ((previous === null) !== (tool === null)) {
      await resizeToolbar(false, true);
    }
  }

  /**
   * Show the recognized text on the pin while the pointer is over the OCR results.
   *
   * @param visible - whether to show the text over the annotations
   */
  function previewRecognizedText(visible: boolean) {
    if (!capture || tool === null) {
      return;
    }
    emitTo('pin', 'pin-text-preview', { captureId: capture.captureId, visible }).catch((error) =>
      console.error(`Failed to preview recognized text: ${error}`)
    );
  }

  /**
   * Remove the latest annotation from the pin.
   */
  function undoAnnotation() {
    if (!capture) {
      return;
    }
    emitTo('pin', 'pin-undo', { captureId: capture.captureId }).catch((error) =>
      console.error(`Failed to undo annotation: ${error}`)
    );
  }

  /**
   * Have the pin copy its image with the annotations, or its recognized text, and close.
   *
   * @param kind - what to copy
   */
  function copyCapture(kind: 'image' | 'text') {
    if (!capture || (kind === 'text' && capture.status !== 'done')) {
      return;
    }
    emitTo('pin', 'pin-copy', { captureId: capture.captureId, kind }).catch((error) =>
      console.error(`Failed to copy capture: ${error}`)
    );
  }

  // pinned screenshot drag: pointer and pin position when the drag started
  // pin position is in placement units; scale converts CSS pixels of pointer movement to them
  let pinDrag: { pointerX: number; pointerY: number; x: number; y: number; scale: number } | null = null;
  // pointer holding the handle; cleared on release, even before the drag starts
  let pinDragPointer: number | null = null;
  let pinDragTarget: { x: number; y: number } | null = null;
  let pinMoving = false;

  /**
   * Start moving the pinned screenshot from the toolbar's drag handle.
   *
   * @param event - pointer down on the handle
   */
  async function startPinDrag(event: PointerEvent) {
    if (event.button !== 0) {
      return;
    }
    event.preventDefault();
    (event.currentTarget as HTMLElement).setPointerCapture(event.pointerId);
    const pointerId = event.pointerId;
    const pointerX = event.screenX;
    const pointerY = event.screenY;
    pinDragPointer = pointerId;
    try {
      const position = await invoke<{ x: number; y: number; scale: number }>('get_pin_position');
      // a quick click may already have been released while the position was read
      if (pinDragPointer === pointerId) {
        pinDrag = { pointerX, pointerY, x: position.x, y: position.y, scale: position.scale };
      }
    } catch (error) {
      console.error(`Failed to start moving pin: ${error}`);
    }
  }

  /**
   * Move the pinned screenshot with the pointer; the docked toolbar follows it.
   *
   * @param event - pointer move while the handle is held
   */
  function movePinDrag(event: PointerEvent) {
    if (!pinDrag) {
      return;
    }
    if (!(event.buttons & 1)) {
      // the release happened outside this window
      endPinDrag();
      return;
    }
    // screen coordinates stay valid while this window moves under the pointer
    pinDragTarget = {
      x: pinDrag.x + (event.screenX - pinDrag.pointerX) * pinDrag.scale,
      y: pinDrag.y + (event.screenY - pinDrag.pointerY) * pinDrag.scale
    };
    void flushPinDrag();
  }

  function endPinDrag() {
    pinDrag = null;
    pinDragPointer = null;
  }

  /**
   * Send the latest drag position, one move request at a time.
   */
  async function flushPinDrag() {
    if (pinMoving) {
      return;
    }
    pinMoving = true;
    try {
      while (pinDragTarget) {
        const target = pinDragTarget;
        pinDragTarget = null;
        await invoke('move_pin', target);
      }
    } catch (error) {
      console.error(`Failed to move pin: ${error}`);
    } finally {
      pinMoving = false;
    }
  }

  /**
   * Handle the OCR button: show the recognized text, and recognize the capture if needed.
   */
  async function handleOcrButton() {
    if (!capture) {
      return;
    }
    await selectTool(null);
    if (capture.status === 'idle' || capture.status === 'error') {
      await requestRecognition();
    }
  }

  /**
   * Read the capture again with the engine the main window offered after an empty or failed reading.
   */
  async function handleAlternativeButton() {
    if (!capture?.alternative) {
      return;
    }
    await selectTool(null);
    await requestRecognition(capture.alternative);
  }

  /**
   * Ask the main window to recognize the capture, showing progress meanwhile.
   *
   * @param engine - engine to read it with; the one chosen in settings by default
   */
  async function requestRecognition(engine?: OcrEngine) {
    if (!capture) {
      return;
    }
    capture.status = 'recognizing';
    capture.error = '';
    capture.alternative = null;
    await resizeToolbar(false, true);
    try {
      await emitTo('main', 'ocr-recognize', { captureId: capture.captureId, engine });
    } catch (error) {
      console.error(`Failed to request recognition: ${error}`);
    }
  }

  /**
   * Name an OCR engine as the settings do on this system.
   *
   * @param engine - OCR engine
   * @returns engine name
   */
  function engineName(engine: OcrEngine): string {
    if (engine === 'paddle_builtin') {
      return m.ocr_engine_paddle();
    }
    return osType === 'macos' ? m.ocr_engine_vision() : m.ocr_engine_windows();
  }

  /**
   * Resize the toolbar window to fit current content.
   *
   * @param mouse - whether to position near mouse cursor
   * @param reposition - whether to reposition the toolbar after resizing
   * @returns a promise resolved after window updates; failures are logged
   */
  async function resizeToolbar(mouse: boolean, reposition: boolean) {
    await tick();
    if (!container) {
      return;
    }

    try {
      // measure natural content size instead of the viewport-constrained layout size
      let toolbarZoomFactor = 1;
      if (isWindows) {
        toolbarZoomFactor = await invoke<number>('get_toolbar_zoom_factor');
      } else if (osType !== 'macos') {
        toolbarZoomFactor = window.devicePixelRatio / (await currentWindow.scaleFactor());
      }
      // the page padding, plus the border when it lies outside the measured container
      const panels = capture !== null && !menuMode;
      const frame = panels ? 8 : 10;
      const width = Math.ceil((container.scrollWidth + frame) * toolbarZoomFactor);
      const height = Math.ceil((container.scrollHeight + frame) * toolbarZoomFactor);
      // a docked toolbar is centered by its tool row, so the options below it never move it
      const anchorWidth =
        panels && dockedRow ? Math.ceil((dockedRow.getBoundingClientRect().width + 8) * toolbarZoomFactor) : null;
      // keep separate IPC calls so native geometry updates can run between stages
      await currentWindow.setSize(new LogicalSize(width, height));
      if (reposition) {
        await invoke('position_toolbar', { mouse, anchorWidth });
      } else if (menuMode) {
        await clampToolbarToSafeArea();
      }
    } catch (error) {
      console.error(`Failed to resize window: ${error}`);
    }
  }

  /**
   * Keep the resized HTML menu inside the current monitor safe area.
   */
  async function clampToolbarToSafeArea() {
    const monitor = await currentMonitor();
    if (!monitor) {
      return;
    }

    const scaleFactor = await currentWindow.scaleFactor();
    const windowPosition = (await currentWindow.outerPosition()).toLogical(scaleFactor);
    const windowSize = (await currentWindow.outerSize()).toLogical(scaleFactor);
    const screenPosition = monitor.position.toLogical(scaleFactor);
    const screenSize = monitor.size.toLogical(scaleFactor);
    const safeAreaBottom = SAFE_AREA_BOTTOM / scaleFactor;

    const minX = screenPosition.x;
    const maxX = Math.max(minX, screenPosition.x + screenSize.width - windowSize.width);
    const minY = screenPosition.y;
    const maxY = Math.max(minY, screenPosition.y + screenSize.height - windowSize.height - safeAreaBottom);
    const x = Math.min(maxX, Math.max(minX, windowPosition.x));
    const y = Math.min(maxY, Math.max(minY, windowPosition.y));

    await currentWindow.setPosition(new LogicalPosition(x, y));
  }

  /**
   * Show actions in a native menu.
   *
   * @param menuActions - actions to show in menu
   * @param position - optional menu position relative to toolbar window
   */
  async function showNativeMenu(menuActions: Action[], position?: LogicalPosition) {
    let menu: Menu | undefined;
    nativeMenuOpen = true;
    clearAutoHideTimer();

    try {
      // create menu items with icons
      menu = await Menu.new({
        items: await Promise.all(
          menuActions.map(async (action) => {
            return await IconMenuItem.new({
              id: action.id,
              text: action.label,
              icon: await iconToImage(action.icon),
              action: () => executeAction(action)
            });
          })
        )
      });

      await invoke('set_toolbar_menu_open', { open: true });

      if (position) {
        // popup menu at the given position of toolbar window
        await menu.popup(position, currentWindow);
      } else {
        // popup menu at current mouse position
        await menu.popup();
      }
    } catch (error) {
      console.error(`Failed to show actions menu: ${error}`);
    } finally {
      try {
        await invoke('set_toolbar_menu_open', { open: false });
        await menu?.close();
      } catch (error) {
        console.error(`Failed to cleanup actions menu: ${error}`);
      } finally {
        nativeMenuOpen = false;
      }
    }
  }

  /**
   * Leave the HTML overflow menu and show the toolbar again.
   */
  async function closeMenuMode() {
    menuMode = false;
    await resizeToolbar(false, docked);
  }

  /**
   * Show more actions in overflow menu.
   */
  async function showMoreActions() {
    try {
      if (isWindows) {
        menuMode = true;
        await resizeToolbar(false, false);
        return;
      }

      // calculate bottom-right corner position
      const size = await currentWindow.innerSize();
      const scale = await currentWindow.scaleFactor();
      const width = size.width / scale;
      const height = size.height / scale;
      const bottomRightPosition = new LogicalPosition(width - 32, height - 2);

      // popup menu at bottom-right corner of toolbar window
      await showNativeMenu(overflowActions, bottomRightPosition);
    } catch (error) {
      console.error(`Failed to show more actions menu: ${error}`);
    }
  }

  /**
   * Convert icon component or base64 string to menu item image.
   *
   * @param icon - action icon
   */
  async function iconToImage(icon: Component<IconComponentProps> | string | undefined): Promise<Image | undefined> {
    if (!icon) {
      return undefined;
    }

    if (typeof icon === 'string' && !icon.startsWith('data:')) {
      icon = await resolvePhosphorIcon(icon);
      if (!icon) {
        return undefined;
      }
    }

    // create a temporary container to render the icon
    const tempElement = document.createElement('div');

    // render the Icon component using mount function
    const iconComponent = mount(Icon, {
      target: tempElement,
      props: { icon }
    });

    const size = 32;
    let objectURL: string | undefined;

    try {
      // wait for rendering to complete
      await tick();

      // get the SVG or validated custom image element
      const svg = tempElement.querySelector('svg');
      const customImage = tempElement.querySelector<HTMLElement>('[data-image]');
      if (!svg && !customImage) {
        return undefined;
      }

      // set fill color for SVG icons
      if (svg && osType === 'macos') {
        // detect if system is in dark mode
        const prefersDark = window.matchMedia && window.matchMedia('(prefers-color-scheme: dark)').matches;
        svg.style.color = prefersDark ? '#ffffff' : '#000000';
      }

      // create URL for the icon
      let url: string;
      if (svg) {
        // handle SVG element
        svg.setAttribute('width', String(size));
        svg.setAttribute('height', String(size));
        const svgData = new XMLSerializer().serializeToString(svg);
        const svgBlob = new Blob([svgData], { type: 'image/svg+xml;charset=utf-8' });
        objectURL = URL.createObjectURL(svgBlob);
        url = objectURL;
      } else if (customImage?.dataset.image) {
        // handle base64 image
        url = customImage.dataset.image;
      } else {
        return undefined;
      }

      // create canvas to draw the icon
      const canvas = document.createElement('canvas');
      canvas.width = size;
      canvas.height = size;
      const ctx = canvas.getContext('2d');
      if (!ctx) {
        return undefined;
      }

      // load image from URL
      const imageEl = new window.Image();
      await new Promise<void>((resolve, reject) => {
        imageEl.onload = () => resolve();
        imageEl.onerror = reject;
        imageEl.src = url;
      });

      // draw a single frame onto the canvas for static native menu icons
      ctx.clearRect(0, 0, size, size);
      const scale = Math.min(size / imageEl.naturalWidth, size / imageEl.naturalHeight);
      const width = imageEl.naturalWidth * scale;
      const height = imageEl.naturalHeight * scale;
      ctx.drawImage(imageEl, (size - width) / 2, (size - height) / 2, width, height);

      if (customImage?.dataset.useTextColor === 'true') {
        // match the CSS mask with the native menu's text color
        ctx.globalCompositeOperation = 'source-in';
        ctx.fillStyle = window.matchMedia('(prefers-color-scheme: dark)').matches ? '#ffffff' : '#000000';
        ctx.fillRect(0, 0, size, size);
      }

      // get RGBA pixel data
      const imageData = ctx.getImageData(0, 0, size, size);
      const rgbaBytes = new Uint8Array(imageData.data);

      // create menu item image from pixel data
      return await Image.new(rgbaBytes, size, size);
    } catch (error) {
      console.error(`Failed to convert icon to Image: ${error}`);
      return undefined;
    } finally {
      // cleanup URL object
      if (objectURL) {
        URL.revokeObjectURL(objectURL);
      }

      // cleanup component and temp container
      unmount(iconComponent);
      tempElement.remove();
    }
  }

  /**
   * Get current window placement information.
   */
  async function windowPlacement(): Promise<WindowPlacement> {
    const outerPosition = await currentWindow.outerPosition();
    const scaleFactor = await currentWindow.scaleFactor();
    const monitor = await currentMonitor();
    return {
      screenSize: monitor?.size.toLogical(scaleFactor),
      screenPosition: monitor?.position.toLogical(scaleFactor),
      windowPosition: outerPosition.toLogical(scaleFactor)
    };
  }

  /**
   * Handle action click event.
   *
   * @param action - toolbar action
   * @returns promise resolving after execution; pending translation is discarded if the selection changes
   */
  async function executeAction(action: Action) {
    const requestId = selectionRequestId;
    // the pinned screenshot this action was chosen for
    const pinnedCapture = docked ? (capture?.captureId ?? null) : null;
    const partial = pinnedCapture !== null && pinSelection.trim() !== '';
    const selectedText = partial ? pinSelection : selection;
    const rule: Rule = { ...action.rule };
    // recognized text is not selected in any application, so a replacement would be pasted
    // wherever the focus happens to be and lost; show it in a popup instead
    if (pinnedCapture !== null && rule.outputMode === 'replace') {
      rule.outputMode = 'popup';
    }
    // previews were rendered for all of the text, so run the action again for a part of it
    if (partial) {
      rule.preview = false;
    }
    try {
      const isCurrent = createExecutionGuard();
      autoHideReady = false;
      clearAutoHideTimer();

      // get current window placement
      const placement = await windowPlacement();
      if (!isCurrent() || requestId !== selectionRequestId) {
        return;
      }
      // hide the toolbar window
      await currentWindow.hide();
      if (pinnedCapture !== null) {
        // close the pinned capture and give focus back to the source application before output
        const result = await invoke<{ closed: boolean; focusRestored: boolean }>('close_pin', {
          captureId: pinnedCapture,
          restoreFocus: true
        });
        // the capture was dismissed or replaced while the action started
        if (!result.closed || !isCurrent() || requestId !== selectionRequestId) {
          return;
        }
        // scripts may type, which would reach whatever application is in front
        if (!result.focusRestored && rule.action.startsWith(SCRIPT_MARK)) {
          console.warn(`Skipped ${rule.action}: the source application could not be focused`);
          return;
        }
      }

      if (rule.preview) {
        if (rule.outputMode === 'replace') {
          // replace selection with preview text
          await invoke('enter_text', {
            text: action.label,
            clipboard: rule.clipboard
          });
        } else if (rule.outputMode === 'popup') {
          // show popup with preview text
          await invoke('show_popup_sameplace', {
            payload: JSON.stringify({
              id: crypto.randomUUID(),
              result: action.label,
              copyOnPopup: rule.clipboard
            }),
            placement: placement
          });
        } else if (rule.outputMode === undefined && rule.clipboard) {
          // copy preview text to clipboard
          await invoke('set_clipboard_text', { text: action.label });
        }
      } else {
        // execute the action normally
        await execute(rule, selectedText, placement, () => isCurrent() && requestId === selectionRequestId);
      }
    } catch (error) {
      console.error(`Failed to execute action: ${error}`);
    }
  }

  onMount(async () => {
    await Promise.all([
      toolbarSize.ready,
      toolbarPosition.ready,
      toolbarAnimation.ready,
      toolbarAnimationDuration.ready
    ]);
    await invoke('set_toolbar_position', { position: toolbarPosition.current });
    // mark toolbar as initialized
    await invoke('mark_toolbar_initialized');
  });

  // Invalidate pending prompt detection when a new toolbar selection arrives.
  let selectionRequestId = 0;

  onMount(() => {
    // listen to window show/hide events
    const unlistenWindowShow = listen<string>('show-toolbar', (event) => {
      const requestId = ++selectionRequestId;
      autoHideReady = false;
      pointerInside = false;
      clearAutoHideTimer();
      initialized = false;
      setup(JSON.parse(event.payload), requestId)
        .then(async (showToolbar) => {
          // a newer selection took over while this one was being set up
          if (requestId !== selectionRequestId) {
            return;
          }
          if (!showToolbar) {
            await currentWindow.hide();
            return;
          }
          // still try showing after a resize/position failure, using the existing placement
          await invoke('show_toolbar_regardless', { onlyIfHidden: true });
          autoHideReady = true;
        })
        .catch((error) => {
          console.error(`Failed to show toolbar: ${error}`);
        });
    });
    const unlistenWindowHide = listen('hide-toolbar', () => {
      autoHideReady = false;
      pointerInside = false;
      clearAutoHideTimer();
      initialized = false;
      menuMode = false;
      docked = false;
      capture = null;
      tool = null;
      endPinDrag();
    });

    // recognition progress and matched rules for the pinned screenshot
    const unlistenCaptureOcr = listen<{
      captureId: number;
      status: 'recognizing' | 'done' | 'empty' | 'error';
      rules?: Rule[];
      selection?: string;
      error?: string;
      alternative?: OcrEngine | null;
    }>('capture-ocr', async (event) => {
      const { captureId, status, rules, selection: text, error, alternative } = event.payload;
      if (!capture || capture.captureId !== captureId) {
        return;
      }
      if (status === 'done') {
        // a replayed result for a capture that already shows its actions changes nothing
        if (capture.status === 'done') {
          return;
        }
        const requestId = selectionRequestId;
        const loaded = await loadActions(rules ?? [], text ?? '');
        // another capture or selection may have taken the toolbar during the previews
        if (requestId !== selectionRequestId || capture?.captureId !== captureId) {
          return;
        }
        actions = loaded.actions;
        selection = loaded.selection;
      }
      capture.status = status;
      capture.error = error ?? '';
      capture.alternative = alternative ?? null;
      await resizeToolbar(false, true);
    });
    const unlistenAnnotations = listen<{ captureId: number; count: number }>('pin-annotations', (event) => {
      if (capture?.captureId === event.payload.captureId) {
        annotationCount = event.payload.count;
      }
    });
    const unlistenSelection = listen<{ captureId: number; text: string }>('pin-selection', (event) => {
      if (capture?.captureId === event.payload.captureId) {
        pinSelection = event.payload.text;
      }
    });

    // listen to mouse enter/exit events
    const unlistenMouseEntered = listen('toolbar-entered', () => {
      pointerInside = true;
      hoverEnabled = true;
    });
    const unlistenMouseExited = listen('toolbar-exited', () => {
      pointerInside = false;
      hoverEnabled = false;
      // DOM pointerleave is unreliable on the macOS panel
      previewRecognizedText(false);
    });

    return () => {
      clearAutoHideTimer();
      unlistenWindowShow.then((fn) => fn());
      unlistenWindowHide.then((fn) => fn());
      unlistenCaptureOcr.then((fn) => fn());
      unlistenAnnotations.then((fn) => fn());
      unlistenSelection.then((fn) => fn());
      unlistenMouseExited.then((fn) => fn());
      unlistenMouseEntered.then((fn) => fn());
    };
  });
</script>

<main
  class="bg-transparent p-[4px] select-none"
  onpointerenter={() => (pointerInside = true)}
  onpointerleave={() => (pointerInside = false)}
>
  {#if initialized && menuMode && actions.length > 0}
    <div
      class={['w-fit', capture ? dockedPanelClass : 'overflow-hidden border shadow-sm']}
      style:border-radius={cornerRadiusStyle}
      in:appear={{ y: -6 }}
    >
      <div
        class={['w-52 py-1 macos:px-1 windows:px-1', !capture && 'bg-base-200/95 backdrop-blur-sm']}
        bind:this={container}
      >
        {#if capture}
          <!-- a docked toolbar never hides on its own, so the menu needs a way back to the tools -->
          <button
            class="flex h-8 w-full cursor-pointer items-center gap-2 px-2 text-left opacity-70 transition-colors macos:rounded-field windows:rounded-field"
            class:hover:bg-btn-hover={hoverEnabled}
            class:hover:opacity-100={hoverEnabled}
            onclick={closeMenuMode}
          >
            <ArrowLeftIcon class="size-4.5 shrink-0" />
            <span class="min-w-0 flex-1 truncate text-xs font-[450]">{m.back()}</span>
          </button>
        {/if}
        {#each actions as action (action.id)}
          <button
            class="flex h-8 w-full cursor-pointer items-center gap-2 px-2 text-left transition-colors macos:rounded-field windows:rounded-field"
            class:hover:bg-btn-hover={hoverEnabled}
            class:hover:text-primary={hoverEnabled}
            class:macos:hover:bg-emphasis={hoverEnabled}
            class:macos:hover:text-neutral-content={hoverEnabled}
            class:windows:hover:text-inherit={hoverEnabled}
            onclick={() => executeAction(action)}
            title={action.label}
          >
            {#if action.icon}
              <Icon icon={action.icon} class="size-4.5 shrink-0" />
            {:else}
              <span class="size-4.5 shrink-0"></span>
            {/if}
            <span class="min-w-0 flex-1 truncate text-xs font-[450]">{action.label}</span>
          </button>
        {/each}
      </div>
    </div>
  {:else if initialized && capture}
    <!-- pinned screenshot: annotation tools, then OCR and the actions matched to its text;
         the selected tool's options get their own panel below, so the tool row keeps its size -->
    <div class="flex w-max flex-col items-start gap-1.5" bind:this={container} in:appear={{ y: -10 }}>
      <div class={dockedPanelClass} style:border-radius={cornerRadiusStyle} bind:this={dockedRow}>
        <div class="flex h-8 w-max">
          <!-- the handle moves the pinned screenshot, and the docked toolbar with it -->
          <span
            class="flex shrink-0 cursor-grab items-center opacity-20 transition-opacity active:cursor-grabbing"
            class:hover:opacity-90={hoverEnabled}
            style:background-image={actionBackgroundStyle}
            role="presentation"
            onpointerdown={startPinDrag}
            onpointermove={movePinDrag}
            onpointerup={endPinDrag}
            onpointercancel={endPinDrag}
          >
            <CaptureIcon name="grip" class="pointer-events-none size-4" />
          </span>
          <AnnotationTools
            {tool}
            canUndo={annotationCount > 0}
            {hoverEnabled}
            backgroundImage={actionBackgroundStyle}
            onselect={selectTool}
            onundo={undoAnnotation}
          />
          <button
            class="flex shrink-0 cursor-pointer items-center px-1.75 transition-colors"
            class:hover:bg-btn-hover={hoverEnabled}
            class:hover:text-primary={hoverEnabled}
            style:background-image={actionBackgroundStyle}
            title={m.ocr_copy_image()}
            onclick={() => copyCapture('image')}
          >
            <CaptureIcon name="copy-image" class="size-4.5" />
          </button>
          <span class="flex shrink-0 items-center px-0.5" style:background-image={actionBackgroundStyle}>
            <span class="h-4 w-px bg-current opacity-15"></span>
          </span>
          <!-- svelte-ignore a11y_no_static_element_interactions -->
          <div
            class="flex"
            onpointerenter={() => previewRecognizedText(true)}
            onpointerleave={() => previewRecognizedText(false)}
          >
            {@render ocrButton(capture)}
            {#if capture.alternative && (capture.status === 'empty' || capture.status === 'error')}
              {@render alternativeButton(capture.alternative)}
            {/if}
            {@render copyTextButton(capture)}
            {#each visibleActions as action (action.id)}
              {@render actionButton(action)}
            {/each}
            {#if overflowActions.length > 0}
              {@render moreButton()}
            {/if}
          </div>
        </div>
      </div>
      {#if tool}
        <div class={dockedPanelClass} style:border-radius={cornerRadiusStyle}>
          <div class="w-max">
            <AnnotationOptions
              bind:color={annotationColor.current}
              bind:width={annotationWidth.current}
              {hoverEnabled}
              backgroundImage={actionBackgroundStyle}
            />
          </div>
        </div>
      {/if}
    </div>
  {:else if initialized && visibleActions.length > 0}
    <div class="w-fit overflow-hidden border shadow-sm" style:border-radius={cornerRadiusStyle} in:appear={{ y: -10 }}>
      <div class="flex h-8 w-max min-w-max" style:background-color={toolbarBackgroundStyle} bind:this={container}>
        <span
          class="flex shrink-0 cursor-grab items-center opacity-20 transition-opacity active:cursor-grabbing"
          class:hover:opacity-90={hoverEnabled}
          style:background-image={actionBackgroundStyle}
          data-tauri-drag-region
        >
          <LineVerticalIcon class="pointer-events-none size-4" />
        </span>
        {#each visibleActions as action (action.id)}
          {@render actionButton(action)}
        {/each}
        {#if overflowActions.length > 0}
          {@render moreButton()}
        {/if}
      </div>
    </div>
  {/if}
</main>

{#snippet actionButton(action: Action)}
  {@const showIcon = action.rule.displayMode !== 'label'}
  {@const showLabel = action.rule.displayMode !== 'icon'}
  <button
    class="flex shrink-0 cursor-pointer items-center gap-0.5 px-1.75 transition-colors"
    class:hover:bg-btn-hover={hoverEnabled}
    class:hover:text-primary={hoverEnabled}
    style:background-image={actionBackgroundStyle}
    onclick={() => executeAction(action)}
    title={action.label}
  >
    {#if showIcon && action.icon}
      <span class="flex size-4.5 shrink-0 items-center justify-center">
        <Icon icon={action.icon} class="size-4.5" />
      </span>
    {/if}
    {#if showLabel}
      <span class="max-w-30 truncate text-xs font-[450]">{action.label}</span>
    {/if}
  </button>
{/snippet}

{#snippet moreButton()}
  <button
    class="h-8 shrink-0 cursor-pointer opacity-30 transition"
    class:hover:bg-btn-hover={hoverEnabled}
    class:hover:opacity-100={hoverEnabled}
    style:background-image={actionBackgroundStyle}
    onclick={showMoreActions}
  >
    <DotsThreeVerticalIcon weight="bold" class="size-5" />
  </button>
{/snippet}

{#snippet copyTextButton(state: CaptureState)}
  {@const enabled = state.status === 'done'}
  <button
    class="flex shrink-0 items-center px-1.75 transition-colors disabled:opacity-30"
    class:cursor-pointer={enabled}
    class:hover:bg-btn-hover={hoverEnabled && enabled}
    class:hover:text-primary={hoverEnabled && enabled}
    style:background-image={actionBackgroundStyle}
    title={m.ocr_copy_text()}
    disabled={!enabled}
    onclick={() => copyCapture('text')}
  >
    <CaptureIcon name="copy-text" class="size-4.5" />
  </button>
{/snippet}

{#snippet alternativeButton(engine: OcrEngine)}
  <button
    class="flex shrink-0 cursor-pointer items-center gap-0.5 px-1.75 transition-colors"
    class:hover:bg-btn-hover={hoverEnabled}
    class:hover:text-primary={hoverEnabled}
    style:background-image={actionBackgroundStyle}
    title={m.ocr_try_engine({ engine: engineName(engine) })}
    onclick={handleAlternativeButton}
  >
    <span class="flex size-4.5 shrink-0 items-center justify-center">
      <ArrowsClockwiseIcon class="size-4.5" />
    </span>
    <span class="max-w-30 truncate text-xs font-[450]">{m.ocr_try_engine({ engine: engineName(engine) })}</span>
  </button>
{/snippet}

{#snippet ocrButton(state: CaptureState)}
  {@const selected = tool === null && state.status === 'done'}
  <!-- once recognized, the button only reacts while a tool hides the text it brings back -->
  {@const interactive =
    state.status === 'idle' || state.status === 'error' || (tool !== null && state.status !== 'recognizing')}
  <button
    class="flex shrink-0 items-center gap-0.5 px-1.75 transition-colors"
    class:cursor-pointer={interactive}
    class:text-primary={selected}
    class:hover:bg-btn-hover={hoverEnabled && interactive}
    class:hover:text-primary={hoverEnabled && interactive}
    style:background-image={actionBackgroundStyle}
    title={state.status === 'error'
      ? state.error
      : state.status === 'done'
        ? m.ocr_show_text()
        : state.status === 'empty'
          ? m.ocr_no_text()
          : m.ocr_recognize()}
    disabled={state.status === 'recognizing'}
    onclick={handleOcrButton}
  >
    <span class="flex size-4.5 shrink-0 items-center justify-center">
      {#if state.status === 'recognizing'}
        <span class="loading size-3.5 loading-spinner"></span>
      {:else if state.status === 'error'}
        <CaptureIcon name="warning" class="size-4.5 text-error" />
      {:else}
        <CaptureIcon name="recognize" class="size-4.5" />
      {/if}
    </span>
    {#if state.status === 'recognizing'}
      <span class="max-w-30 truncate text-xs font-[450]">{m.ocr_recognizing()}</span>
    {:else if state.status === 'error'}
      <span class="max-w-30 truncate text-xs font-[450]">{m.ocr_failed()}</span>
    {:else if state.status === 'empty'}
      <span class="max-w-30 truncate text-xs font-[450] opacity-60">{m.ocr_no_text()}</span>
    {/if}
  </button>
{/snippet}

<style>
  :global {
    html,
    body {
      background: transparent;
    }
  }
</style>
