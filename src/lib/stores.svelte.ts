import {
  DEFAULT_POPUP_WINDOW_SIZE,
  POPUP_CORNER_RADIUS,
  POPUP_FONT_SIZE,
  POPUP_OPACITY,
  TOOLBAR_ACTION_COUNT,
  TOOLBAR_ANIMATION_DURATION,
  TOOLBAR_AUTO_HIDE_DELAY,
  TOOLBAR_CORNER_RADIUS,
  TOOLBAR_OPACITY,
  TOOLBAR_POSITION_OFFSET,
  TRIPLE_CLICK_SHORTCUT
} from '$lib/constants';
import { PROVIDER_API_KEY_SETTINGS, resolveProviderConflicts } from '$lib/providers';
import { isSystemTheme, type Theme, type ThemeSetting } from '$lib/theme';
import type {
  CustomLLMProvider,
  Entry,
  Model,
  OcrEngine,
  Predicate,
  Prompt,
  Regexp,
  Script,
  Searcher,
  Shortcut,
  WindowSize
} from '$lib/types';
import { decrypt, encrypt } from '$lib/utils';
import { invoke } from '@tauri-apps/api/core';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { type } from '@tauri-apps/plugin-os';
import { LazyStore } from '@tauri-apps/plugin-store';
import { debounce } from 'es-toolkit/function';
import { tick, untrack } from 'svelte';

// create a global LazyStore instance
export const settings = new LazyStore('.settings.dat');

// share the initial read within this window without retaining its snapshot after startup
let initialSettings: Promise<Map<string, unknown> | undefined> | undefined = settings
  .entries<unknown>()
  .then((entries) => new Map(entries))
  .catch((error) => {
    console.error(`Failed to load initial settings: ${error}`);
    return undefined;
  })
  .finally(() => {
    initialSettings = undefined;
  });

// the type of snapshot of a state
type Snapshot<T> = ReturnType<typeof $state.snapshot<T>>;

/**
 * Options for creating persisted state.
 */
type Options<T> = {
  /** Callback function when loading is complete. */
  onload?: (value: T) => void;
  decrypt?: (value: T) => T;
  /** Callback function when the stored value changes. */
  onchange?: (value: T | Snapshot<T>) => void;
  encrypt?: (value: T | Snapshot<T>) => T;
};

/**
 * Create a persisted reactive state.
 *
 * @param key - key for local storage
 * @param initial - initial value
 * @param options - persistence options
 * @returns persisted state with a ready promise that resolves after initial loading or rejects on read failure
 */
function persisted<T>(key: string, initial: T, options?: Options<T>) {
  let initialized = false;
  let syncing = false;
  let state = $state(initial);

  // get current window label
  const currentWindow = getCurrentWindow().label;

  /**
   * Read settings, normalizing legacy shortcut language cases only in memory.
   *
   * @param initialLoad - whether to use the shared startup snapshot when available
   * @returns loaded settings; rejects if the store cannot be read
   */
  const loadValue = async (initialLoad = false): Promise<T | undefined> => {
    const snapshot = initialLoad ? await initialSettings : undefined;
    const item = snapshot ? (snapshot.get(key) as T | undefined) : await settings.get<T>(key);
    if (key === 'shortcuts' && item) {
      const languageCodes: Record<string, string> = {
        eng: 'en',
        cmn: 'zh',
        jpn: 'ja',
        kor: 'ko',
        rus: 'ru',
        fra: 'fr',
        deu: 'de',
        spa: 'es',
        por: 'pt',
        arb: 'ar'
      };
      for (const shortcut of Object.values(item as Record<string, Shortcut>)) {
        for (const rule of shortcut?.rules ?? []) {
          if (rule && Object.hasOwn(languageCodes, rule.case)) {
            rule.case = languageCodes[rule.case];
          }
        }
      }
    }
    return item;
  };

  // load data from store
  const ready = loadValue(true).then(async (item) => {
    if (item !== undefined) {
      state = options?.decrypt?.(item) ?? item;
      options?.onload?.(state);
      options?.onchange?.(state);
    }
    // mark as initialized
    await tick();
    initialized = true;
  });

  // watch for state changes and persist to store
  $effect.root(() => {
    $effect(() => {
      // get snapshot of current state
      const snapshot = $state.snapshot(state);
      untrack(() => {
        if (!initialized || syncing) {
          return;
        }
        // persist to store
        settings.set(key, options?.encrypt?.(snapshot) ?? snapshot).then(() => {
          options?.onchange?.(snapshot);
          // use localStorage to notify other windows
          localStorage.removeItem(key);
          localStorage.setItem(key, currentWindow);
          console.info(`[${currentWindow}] Persisted key "${key}" to store.`);
        });
      });
    });

    // ensure it won't be cleaned up
    return () => {};
  });

  // listen for localStorage changes to implement cross-window sync
  const reloadFromStore = debounce(() => {
    console.info(`[${currentWindow}] Detected external change for key "${key}", reloading from store.`);
    syncing = true;
    loadValue().then((item) => {
      if (item !== undefined) {
        state = options?.decrypt?.(item) ?? item;
        options?.onchange?.(state);
      }
      // mark syncing as complete
      tick().then(() => (syncing = false));
    });
  }, 100);
  window.addEventListener('storage', (event: StorageEvent) => {
    if (!initialized) {
      return;
    }
    // only handle changes for the specific key and ignore changes from the same window
    if (event.key === key && event.newValue && event.newValue !== currentWindow) {
      reloadFromStore();
    }
  });

  return {
    get current() {
      return state;
    },
    set current(value: T) {
      state = value;
    },
    ready
  };
}

// theme (light / dark / system / system inverse)
export const theme = persisted<ThemeSetting>('theme', 'light', {
  onchange: (setting) => {
    if (isSystemTheme(setting)) {
      // follow system theme
      getCurrentWindow().setTheme(null);
    } else {
      // set data-theme attribute on root element to switch theme
      const root = document.documentElement;
      root.setAttribute('data-theme', setting);
      // the theme set here is application-wide, not specific to the current window
      getCurrentWindow().setTheme(setting);
    }
  }
});

// custom light and dark themes generated by daisyUI
export const customThemes = persisted<Record<Theme, string>>('customThemes', { light: '', dark: '' });

// shortcut groups
export const shortcuts = persisted<Record<string, Shortcut>>(
  'shortcuts',
  {},
  {
    onchange: (shortcuts) => {
      if (getCurrentWindow().label === 'main') {
        invoke('set_triple_click_registered', { registered: !!shortcuts[TRIPLE_CLICK_SHORTCUT] });
      }
    },
    onload: async (shortcuts) => {
      // register all shortcut groups when main window initializes
      if (getCurrentWindow().label === 'main') {
        const { manager } = await import('$lib/shortcut');
        // rules are already loaded; one rule is enough to register its shortcut group,
        // and screenshot OCR groups are registered even without rules
        for (const [shortcut, group] of Object.entries(shortcuts)) {
          const rule = group.rules[0];
          if (rule) {
            await manager.register(rule);
          } else if (group.ocr) {
            await manager.registerKeys(shortcut);
          }
        }
      }
    }
  }
);

// blacklist of applications/websites
export const blacklist = persisted<string[]>('blacklist', []);

// auto start setting
export const autoStart = persisted<boolean>('autoStart', false);

// auto update setting
export const autoUpdate = persisted<boolean>('autoUpdate', false);

// minimize to tray setting
export const minimizeToTray = persisted<boolean>('minimizeToTray', false);

// accessibility permission granted
export const accessibility = persisted<boolean>('accessibility', false);

// maximum number of visible toolbar actions
export const toolbarMaxActions = persisted<number>('toolbarMaxActions', TOOLBAR_ACTION_COUNT.default);

// toolbar size preset
export const toolbarSize = persisted<'small' | 'medium' | 'large'>('toolbarSize', 'medium');

// toolbar position relative to the mouse or selection
export const toolbarPosition = persisted<'top' | 'top-right' | 'right' | 'bottom' | 'bottom-right'>(
  'toolbarPosition',
  'bottom-right',
  {
    onchange: (position) => {
      invoke('set_toolbar_position', { position });
    }
  }
);

// additional toolbar position offsets in logical pixels
export const toolbarPositionOffsetX = persisted<number>('toolbarPositionOffsetX', TOOLBAR_POSITION_OFFSET.default, {
  onchange: (x) => {
    invoke('set_toolbar_position_offset', { x });
  }
});
export const toolbarPositionOffsetY = persisted<number>('toolbarPositionOffsetY', TOOLBAR_POSITION_OFFSET.default, {
  onchange: (y) => {
    invoke('set_toolbar_position_offset', { y });
  }
});

// toolbar corner radius in pixels
export const toolbarCornerRadius = persisted<number>('toolbarCornerRadius', TOOLBAR_CORNER_RADIUS.default);

// toolbar background opacity percentage
export const toolbarOpacity = persisted<number>('toolbarOpacity', TOOLBAR_OPACITY.default);

// toolbar appearance animation
export const toolbarAnimation = persisted<'fly' | 'fade' | 'scale' | 'none'>('toolbarAnimation', 'fly');

// toolbar appearance animation duration in milliseconds
export const toolbarAnimationDuration = persisted<number>(
  'toolbarAnimationDuration',
  TOOLBAR_ANIMATION_DURATION.default
);

// whether to hide the toolbar automatically after inactivity
export const toolbarAutoHide = persisted<boolean>('toolbarAutoHide', false);

// toolbar auto-hide delay in seconds
export const toolbarAutoHideDelay = persisted<number>('toolbarAutoHideDelay', TOOLBAR_AUTO_HIDE_DELAY.default);

// whether mouse wheel scrolling hides the toolbar
export const toolbarHideOnScroll = persisted<boolean>('toolbarHideOnScroll', true, {
  onchange: (enabled) => {
    invoke('set_toolbar_hide_on_scroll', { enabled });
  }
});

// popup corner radius in pixels
export const popupCornerRadius = persisted<number>('popupCornerRadius', POPUP_CORNER_RADIUS.default);

// popup background opacity percentage
export const popupOpacity = persisted<number>('popupOpacity', POPUP_OPACITY.default);

// popup font size in pixels
export const popupFontSize = persisted<number>('popupFontSize', POPUP_FONT_SIZE.default);

// whether to wrap long lines in non-AI popup results
export const popupLineWrapping = persisted<boolean>('popupLineWrapping', false);

// whether the popup window is pinned
export const popupPinned = persisted<boolean>('popupPinned', false);

// remember the popup window size across app restarts
export const popupWindowSize = persisted<WindowSize>('popupWindowSize', DEFAULT_POPUP_WINDOW_SIZE);

// number of history records to retain
export const historySize = persisted<number>('historySize', 5);

// whether to copy mouse-triggered selections to the clipboard
export const copyOnSelect = persisted<boolean>('copyOnSelect', false, {
  onchange: (enabled) => {
    invoke('set_copy_on_select', { enabled });
  }
});

// whether to enable clipboard fallback for text selection
export const forceGetSelection = persisted<boolean>('forceGetSelection', true, {
  onchange: (enabled) => {
    invoke('set_force_get_selection', { enabled });
  }
});

// copy key combination (macOS: 'command_c'; Windows: 'ctrl_insert' | 'ctrl_c')
export const copyKey = persisted<string>('copyKey', type() === 'macos' ? 'command_c' : 'ctrl_insert', {
  onchange: (key) => {
    invoke('set_copy_key', { key });
  }
});

// whether to enable long press trigger
export const longPress = persisted<boolean>('longPress', false, {
  onchange: (enabled) => {
    invoke('set_long_press_enabled', { enabled });
  }
});

// duration threshold for long press trigger
export const longPressDuration = persisted<number>('longPressDuration', 1000, {
  onchange: (duration) => {
    invoke('set_long_press_duration', { duration });
  }
});

// whether to check the mouse pointer shape during text selection
export const iBeamCursor = persisted<boolean>('iBeamCursor', true, {
  onchange: (enabled) => {
    invoke('set_ibeam_cursor_enabled', { enabled });
  }
});

// shortcut trigger records
export const entries = persisted<Entry[]>('entries', []);

// classification models
export const models = persisted<Model[]>('models', []);

// regular expressions
export const regexps = persisted<Regexp[]>('regexps', []);

// JavaScript predicates
export const predicates = persisted<Predicate[]>('predicates', []);

// scripts
export const scripts = persisted<Script[]>('scripts', []);

// prompts
export const prompts = persisted<Prompt[]>('prompts', []);

// searchers
export const searchers = persisted<Searcher[]>('searchers', []);

// Node.js path
export const nodePath = persisted<string>('nodePath', '');

// Deno path
export const denoPath = persisted<string>('denoPath', '');

// Python path
export const pythonPath = persisted<string>('pythonPath', '');

// Ollama service address
export const ollamaHost = persisted<string>('ollamaHost', '');

// LM Studio service address
export const lmstudioHost = persisted<string>('lmstudioHost', '');

// load the models of changed screenshot OCR settings before the next capture needs them; waits for
// the choice to settle, as Apple Vision takes seconds to load them for every language
const preloadOcrEngine = debounce(() => {
  if (getCurrentWindow().label === 'main') {
    invoke('preload_ocr_engine').catch((error) => console.error(`Failed to preload OCR engine: ${error}`));
  }
}, 1000);

// screenshot OCR engine
export const ocrEngine = persisted<OcrEngine>('ocrEngine', 'system', { onchange: preloadOcrEngine });

// language the system OCR engine reads as a BCP-47 tag; empty uses the user's profile languages
// on Windows and detects the language on macOS
export const ocrLanguage = persisted<string>('ocrLanguage', '', { onchange: preloadOcrEngine });

// Apple Vision recognition level; fast reads Latin-script languages only
export const ocrRecognitionLevel = persisted<'accurate' | 'fast'>('ocrRecognitionLevel', 'accurate', {
  onchange: preloadOcrEngine
});

// write the lines of each recognized paragraph on one line instead of keeping every line break
export const ocrMergeLines = persisted<boolean>('ocrMergeLines', false);

// recognize screenshots as soon as they are taken instead of waiting for the OCR button
export const ocrAutoRecognize = persisted<boolean>('ocrAutoRecognize', true);

// screenshot annotation color and stroke width in CSS pixels
export const annotationColor = persisted<string>('annotationColor', '#ef4444');
export const annotationWidth = persisted<number>('annotationWidth', 4);

// API keys for Cloud LLM providers
export const openrouterApiKey = persisted<string>('openrouterApiKey', '', { encrypt, decrypt });
export const openaiApiKey = persisted<string>('openaiApiKey', '', { encrypt, decrypt });
export const anthropicApiKey = persisted<string>('anthropicApiKey', '', { encrypt, decrypt });
export const geminiApiKey = persisted<string>('geminiApiKey', '', { encrypt, decrypt });
export const xaiApiKey = persisted<string>('xaiApiKey', '', { encrypt, decrypt });
export const deepseekApiKey = persisted<string>('deepseekApiKey', '', { encrypt, decrypt });

// Custom LLM providers
export const providers = persisted<CustomLLMProvider[]>('providers', [], {
  encrypt: (providers) => providers.map((p) => ({ ...p, apiKey: encrypt(p.apiKey) })),
  decrypt: (providers) => providers.map((p) => ({ ...p, apiKey: decrypt(p.apiKey) }))
});

// rename stored custom providers that collide with built-in ones (DeepSeek became built-in in v1.2.0),
// once in the main window so other windows pick up the result through the usual store sync
if (getCurrentWindow().label === 'main') {
  const apiKeyStores: Record<string, { current: string; ready: Promise<void> }> = {
    openrouterApiKey,
    openaiApiKey,
    anthropicApiKey,
    geminiApiKey,
    xaiApiKey,
    deepseekApiKey
  };
  Promise.all([providers.ready, prompts.ready, entries.ready, ...Object.values(apiKeyStores).map((s) => s.ready)])
    .then(() => {
      const resolved = resolveProviderConflicts(
        {
          providers: $state.snapshot(providers.current),
          prompts: $state.snapshot(prompts.current),
          entries: $state.snapshot(entries.current)
        },
        (provider) => {
          const setting = PROVIDER_API_KEY_SETTINGS[provider];
          return !setting || Boolean(apiKeyStores[setting]?.current.trim());
        }
      );
      if (resolved.providers) {
        providers.current = resolved.providers as CustomLLMProvider[];
        console.info('Renamed custom LLM providers that conflict with built-in or other providers.');
      }
      if (resolved.prompts) {
        prompts.current = resolved.prompts as Prompt[];
      }
      if (resolved.entries) {
        entries.current = resolved.entries as Entry[];
      }
    })
    .catch((error) => console.error(`Failed to resolve custom LLM provider names: ${error}`));
}
