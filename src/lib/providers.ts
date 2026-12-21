import { LLM_PROVIDERS } from '$lib/constants';
import type { CustomLLMProvider, LLMProvider } from '$lib/types';

/**
 * Settings keys holding the API keys of built-in providers that need one.
 */
export const PROVIDER_API_KEY_SETTINGS: Partial<Record<LLMProvider, string>> = {
  openrouter: 'openrouterApiKey',
  openai: 'openaiApiKey',
  anthropic: 'anthropicApiKey',
  google: 'geminiApiKey',
  xai: 'xaiApiKey',
  deepseek: 'deepseekApiKey'
};

/**
 * Check whether a name belongs to a built-in provider.
 *
 * @param name - provider name
 * @returns whether the name is a built-in provider ID
 */
export function isBuiltinProvider(name: string): name is LLMProvider {
  return (LLM_PROVIDERS as readonly string[]).includes(name);
}

/**
 * Keep custom providers that can be listed next to built-in ones: named, not a built-in ID and not repeated.
 *
 * @param providers - custom providers
 * @returns custom providers with unique, non-conflicting names
 */
export function selectableCustomProviders(providers: CustomLLMProvider[]): CustomLLMProvider[] {
  const seen = new Set<string>();
  return providers.filter((p) => {
    if (!p.name.trim() || isBuiltinProvider(p.name) || seen.has(p.name)) {
      return false;
    }
    seen.add(p.name);
    return true;
  });
}

/**
 * Check whether a value is a non-array object.
 *
 * @param value - value to check
 * @returns whether the value is a non-array object
 */
function isObject(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === 'object' && !Array.isArray(value);
}

/**
 * Rename custom providers whose names are empty, repeated or taken by a built-in provider.
 * Built-in provider IDs became reserved over time (DeepSeek in v1.2.0), and imported settings are not validated,
 * so stored names can collide and break both the provider dropdown and request routing.
 *
 * @param list - stored custom providers
 * @returns normalized providers, the new name of each renamed built-in name, and whether anything changed
 */
function normalizeCustomProviders(list: unknown[]) {
  // names that may stay as they are, so a renamed provider never takes one of them
  const reserved = new Set<string>(LLM_PROVIDERS);
  for (const value of list) {
    if (isObject(value) && typeof value.name === 'string' && value.name.trim()) {
      reserved.add(value.name);
    }
  }

  const uniqueName = (base: string) => {
    let name = base;
    for (let i = 2; reserved.has(name); i++) {
      name = `${base}-${i}`;
    }
    reserved.add(name);
    return name;
  };

  const kept = new Set<string>();
  const renamed = new Map<string, string>();
  let changed = false;
  const providers: Record<string, unknown>[] = [];
  for (const value of list) {
    if (!isObject(value) || typeof value.name !== 'string') {
      changed = true;
      continue;
    }
    const provider = {
      ...value,
      baseUrl: typeof value.baseUrl === 'string' ? value.baseUrl : '',
      apiKey: typeof value.apiKey === 'string' ? value.apiKey : ''
    };
    if (provider.baseUrl !== value.baseUrl || provider.apiKey !== value.apiKey) {
      changed = true;
    }

    const name = value.name;
    if (name.trim() && !isBuiltinProvider(name) && !kept.has(name)) {
      kept.add(name);
      providers.push(provider);
      continue;
    }

    // a repeated custom name keeps its first entry, so only built-in names record where they moved
    const nextName = uniqueName(!name.trim() ? 'custom' : isBuiltinProvider(name) ? `${name}-custom` : name);
    if (isBuiltinProvider(name) && !renamed.has(name)) {
      renamed.set(name, nextName);
    }
    providers.push({ ...provider, name: nextName });
    changed = true;
  }
  return { providers, renamed, changed };
}

/**
 * Point provider references at renamed custom providers.
 *
 * @param list - stored prompts or history entries
 * @param redirects - new provider name by old name
 * @returns updated list, or undefined when nothing changed
 */
function redirectProviderRefs(list: unknown[], redirects: Map<string, string>): unknown[] | undefined {
  let changed = false;
  const result = list.map((value) => {
    if (!isObject(value) || typeof value.provider !== 'string' || !redirects.has(value.provider)) {
      return value;
    }
    changed = true;
    return { ...value, provider: redirects.get(value.provider) };
  });
  return changed ? result : undefined;
}

/**
 * Settings that reference custom providers by name.
 */
export type ProviderSettings = {
  providers?: unknown;
  prompts?: unknown;
  entries?: unknown;
};

/**
 * Resolve custom provider names that collide with built-in providers, with each other or are empty.
 * Prompts and history entries naming a built-in provider follow its renamed custom namesake only when the built-in
 * provider is not configured: otherwise they already ran on the built-in provider and keep doing so.
 *
 * @param settings - stored custom providers, prompts and history entries
 * @param isBuiltinConfigured - whether a built-in provider is usable (has its API key, or needs none)
 * @returns only the settings that changed
 */
export function resolveProviderConflicts(
  settings: ProviderSettings,
  isBuiltinConfigured: (provider: LLMProvider) => boolean
): ProviderSettings {
  if (!Array.isArray(settings.providers)) {
    return {};
  }
  const { providers, renamed, changed } = normalizeCustomProviders(settings.providers);
  if (!changed) {
    return {};
  }

  const redirects = new Map<string, string>();
  for (const [name, nextName] of renamed) {
    if (isBuiltinProvider(name) && !isBuiltinConfigured(name)) {
      redirects.set(name, nextName);
    }
  }

  const result: ProviderSettings = { providers };
  if (redirects.size > 0) {
    for (const key of ['prompts', 'entries'] as const) {
      const list = settings[key];
      const updated = Array.isArray(list) ? redirectProviderRefs(list, redirects) : undefined;
      if (updated) {
        result[key] = updated;
      }
    }
  }
  return result;
}
