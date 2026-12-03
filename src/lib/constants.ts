/**
 * Large Language Model providers.
 */
export const LLM_PROVIDERS = [
  'ollama',
  'lmstudio',
  'openrouter',
  'openai',
  'anthropic',
  'google',
  'xai',
  'deepseek'
] as const;

/**
 * Mouse drag shortcut.
 */
export const DRAG_SHORTCUT = 'MouseClick+MouseMove';

/**
 * Mouse double-click shortcut.
 */
export const DBCLICK_SHORTCUT = 'MouseClick+MouseClick';

/**
 * Mouse triple-click shortcut.
 */
export const TRIPLE_CLICK_SHORTCUT = 'MouseClick+MouseClick+MouseClick';

/**
 * Shift + Mouse click shortcut.
 */
export const SHIFT_CLICK_SHORTCUT = 'Shift+MouseClick';

/**
 * Long press shortcut.
 */
export const LONG_PRESS_SHORTCUT = 'LongPress';

/**
 * Classification model prefix.
 */
export const MODEL_MARK = 'model-';

/**
 * Regular expression prefix.
 */
export const REGEXP_MARK = 'regexp-';

/**
 * Predicate prefix.
 */
export const PREDICATE_MARK = 'predicate-';

/**
 * Script prefix.
 */
export const SCRIPT_MARK = 'script-';

/**
 * Prompt prefix.
 */
export const PROMPT_MARK = 'prompt-';

/**
 * Searcher prefix.
 */
export const SEARCHER_MARK = 'searcher-';

/**
 * Default actions left out of screenshot OCR shortcuts. Recognized text is not selected in any application, so cut
 * and paste would act on whatever the focused application has selected, and the OCR toolbar already copies the text.
 */
export const OCR_EXCLUDED_ACTIONS: ReadonlySet<string> = new Set(['copy', 'cut', 'paste']);

/**
 * Toolbar visible action count.
 */
export const TOOLBAR_ACTION_COUNT = {
  min: 0,
  default: 6,
  max: 12
};

/**
 * Additional toolbar position offset in logical pixels.
 */
export const TOOLBAR_POSITION_OFFSET = {
  min: -200,
  default: 0,
  max: 200,
  step: 1
};

/**
 * Toolbar appearance animation duration in milliseconds.
 */
export const TOOLBAR_ANIMATION_DURATION = {
  min: 50,
  default: 100,
  max: 300,
  step: 5
};

/**
 * Toolbar auto-hide delay in seconds.
 */
export const TOOLBAR_AUTO_HIDE_DELAY = {
  min: 1,
  default: 5,
  max: 10,
  step: 1
};

/**
 * Toolbar corner radius in pixels.
 */
export const TOOLBAR_CORNER_RADIUS = {
  min: 0,
  default: 8,
  max: 24,
  step: 1
};

/**
 * Toolbar background opacity percentage.
 */
export const TOOLBAR_OPACITY = {
  min: 50,
  default: 95,
  max: 100,
  step: 5
};

/**
 * Popup corner radius in pixels.
 */
export const POPUP_CORNER_RADIUS = {
  min: 0,
  default: 8,
  max: 18,
  step: 1
};

/**
 * Popup background opacity percentage.
 */
export const POPUP_OPACITY = {
  min: 80,
  default: 100,
  max: 100,
  step: 5
};

/**
 * Popup font size in pixels.
 */
export const POPUP_FONT_SIZE = {
  min: 12,
  default: 14,
  max: 18,
  step: 1
};

/**
 * Popup window default size.
 */
export const DEFAULT_POPUP_WINDOW_SIZE = {
  width: 400,
  height: 300
};

/**
 * Popup window minimum size.
 */
export const MIN_POPUP_WINDOW_SIZE = {
  width: 320,
  height: 220
};
