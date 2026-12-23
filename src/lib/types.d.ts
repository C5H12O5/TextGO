import { LLM_PROVIDERS } from '$lib/constants';
import type { LogicalPosition, LogicalSize } from '@tauri-apps/api/dpi';
import type { IconComponentProps } from 'phosphor-svelte';
import type { Component } from 'svelte';

/**
 * Type representing window placement information.
 */
export type WindowPlacement = {
  screenSize?: LogicalSize;
  screenPosition?: LogicalPosition;
  windowPosition: LogicalPosition;
};

/**
 * Window size in logical pixels.
 */
export type WindowSize = {
  width: number;
  height: number;
};

/**
 * Convert all properties in type T to nullable.
 */
export type Optional<T> = {
  [P in keyof T]?: T[P] | null;
};

/**
 * Convert type T itself to nullable.
 */
type Nullable<T> = T | null | undefined;

/**
 * Type of option value.
 */
export type OptionValue = string | number | boolean | null | undefined;

/**
 * Type of selectable option.
 */
export type Option = {
  /** Option value. */
  value: OptionValue;
  /** Option label. */
  label: string;
  /** Option icon. */
  icon?: Component<IconComponentProps> | string;
  /** Regular expression. */
  pattern?: RegExp;
  /** Whether disabled. */
  disabled?: boolean;
};

/**
 * Type of action option.
 */
type ActOption = Option & {
  /** Whether built-in action. */
  builtIn?: boolean;
  /** Whether no result action. */
  noResult?: boolean;
  /** Whether AI conversation action. */
  promptMode?: boolean;
};

/**
 * Type of text processor.
 */
type Processor = ActOption & {
  /** Text processing function. */
  process: (selection: string) => string;
};

/**
 * Execution mode for shortcut.
 */
export type ExecutionMode = 'quiet' | 'toolbar';

/**
 * Output mode for execution result.
 */
export type OutputMode = 'replace' | 'popup';

/**
 * Display mode for action in toolbar.
 */
export type DisplayMode = 'icon' | 'label' | 'both';

/**
 * Action type.
 */
export type ActionType = 'builtin' | 'script' | 'prompt' | 'searcher';

/**
 * Script language.
 */
export type ScriptLang = 'javascript' | 'python' | 'shell' | 'powershell';

/**
 * Large Language Model provider.
 */
export type LLMProvider = (typeof LLM_PROVIDERS)[number];

/**
 * Custom LLM provider.
 */
export type CustomLLMProvider = {
  /** Provider name. */
  name: string;
  /** Base URL. */
  baseUrl: string;
  /** API key. */
  apiKey: string;
};

/**
 * Chat options for AI conversation.
 */
export type ChatOptions = {
  /** System prompt. */
  systemPrompt?: string;
  /** Maximum tokens for response generation. */
  maxTokens?: number;
  /** Temperature for response generation. */
  temperature?: number;
  /** Top-p (nucleus sampling) for response generation. */
  topP?: number;
  /** Custom JSON parameters merged last into the chat request body. */
  customParams?: Record<string, unknown>;
};

/**
 * Translation prompt data used to regenerate a popup response.
 */
export type TranslationPrompt = {
  /** Original prompt template. */
  prompt: string;
  /** Original system prompt template. */
  systemPrompt?: string;
  /** Initial target language ISO 639-1 code. */
  targetLanguage: string;
};

/**
 * Type of shortcut-triggered record.
 */
export type Entry = {
  /** Record ID. */
  id: string;
  /** Shortcut string. */
  shortcut: string;
  /** Trigger time. */
  datetime: string;
  /** Clipboard text. */
  clipboard: string;
  /** Selected text. */
  selection: string;
  /** Text type label. */
  caseLabel?: string;
  /** Action type. */
  actionType?: ActionType;
  /** Action label. */
  actionLabel?: string;
  /** Execution result (script return value / prompt content). */
  result?: string;
  /** Whether to copy result to clipboard on popup. */
  copyOnPopup?: boolean;
  /** Script language. */
  scriptLang?: ScriptLang;
  /** Model provider. */
  provider?: string;
  /** Model name. */
  model?: string;
  /** Response content. */
  response?: string;
  /** Translation prompt data. */
  translation?: TranslationPrompt;
} & ChatOptions;

/**
 * Type of rule within a shortcut.
 */
export type Rule = {
  /** Rule ID. */
  id: string;
  /** Bound shortcut string. */
  shortcut: string;
  /** Bound text type. */
  case: string;
  /** Text type label. */
  caseLabel?: string;
  /** Bound action ID. */
  action: string;
  /** Action label. */
  actionLabel?: string;
  /** How to display the action in toolbar. */
  displayMode?: DisplayMode;
  /** How to output execution result. */
  outputMode?: OutputMode;
  /** Whether to preview execution result in toolbar. */
  preview?: boolean;
  /** Whether to save execution result to history. */
  history?: boolean;
  /** Whether to copy execution result to clipboard. */
  clipboard?: boolean;
};

/**
 * Mouse or keyboard shortcut type.
 */
export type Shortcut = {
  /** Execution mode. */
  mode: ExecutionMode;
  /** List of rules. */
  rules: Rule[];
  /** Whether the shortcut is disabled. */
  disabled?: boolean;
  /** Whether the rules are collapsed in the UI. */
  collapsed?: boolean;
  /** Whether the keyboard shortcut starts a screenshot OCR selection. */
  ocr?: boolean;
};

/**
 * Screenshot OCR engine.
 */
export type OcrEngine = 'system' | 'paddle_builtin';

/**
 * Recognized text line in captured image pixels.
 *
 * The box is unrotated; `angle` rotates it clockwise in degrees around its center.
 */
export type OcrLine = {
  text: string;
  x: number;
  y: number;
  width: number;
  height: number;
  angle: number;
  /**
   * What follows the line in the recognized text: a space or nothing within a row, tabs between table
   * cells, and a line break after a row, with tabs for empty cells at the start of the next one.
   */
  separator: string;
};

/**
 * Screenshot annotation tool.
 */
export type AnnotationTool = 'rectangle' | 'arrow' | 'brush';

/**
 * Screenshot OCR result.
 */
export type OcrResult = {
  text: string;
  lines: OcrLine[];
  /** Whether the built-in engine read the capture because the system engine is unavailable. */
  fallback?: boolean;
};

/**
 * Classification model type.
 */
export type Model = {
  /** Model ID. */
  id: string;
  /** Model icon. */
  icon?: string;
  /** Training sample. */
  sample: string;
  /** Confidence threshold. */
  threshold: number;
  /** Whether model is trained. */
  modelTrained?: boolean;
};

/**
 * Regular expression type.
 */
export type Regexp = {
  /** Regex ID. */
  id: string;
  /** Regex icon. */
  icon?: string;
  /** Regex pattern. */
  pattern: string;
  /** Regex flags. */
  flags?: string;
};

/**
 * Input to a JavaScript predicate function.
 */
export type PredicateData = {
  /** Selected text, without trimming. */
  selection: string;
  /** Source application ID from the blacklist lookup; empty when unavailable. */
  appId: string;
};

/**
 * JavaScript predicate, executed in the WebView.
 */
export type Predicate = {
  /** Predicate ID. */
  id: string;
  /** Predicate icon. */
  icon?: string;
  /** JavaScript defining matches(data), which returns a boolean. */
  script: string;
};

/**
 * Script action.
 */
export type Script = {
  /** Action ID. */
  id: string;
  /** Action icon. */
  icon?: string;
  /** Script language. */
  lang: ScriptLang;
  /** Script content. */
  script: string;
};

/**
 * AI conversation action.
 */
export type Prompt = {
  /** Action ID. */
  id: string;
  /** Action icon. */
  icon?: string;
  /** Model provider. */
  provider: string;
  /** Model name. */
  model: string;
  /** Prompt content. */
  prompt: string;
  /** Target language ISO 639-1 code. */
  targetLanguage?: string;
} & ChatOptions;

/**
 * Web search action.
 */
export type Searcher = {
  /** Action ID. */
  id: string;
  /** Action icon. */
  icon?: string;
  /** Browser to use. */
  browser?: string;
  /** Search URLs. */
  url: string;
};
