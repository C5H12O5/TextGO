<script lang="ts" module>
  import { buildFormSchema } from '$lib/constraint';
  import { m } from '$lib/paraglide/messages';
  import type { Prompt } from '$lib/types';

  /**
   * Prompt template variable explanation.
   */
  const PROMPT_PLACEHOLDER = `
${m.prompt_variables_tip()}
{{selection}} - ${m.selected_text()}
{{clipboard}} - ${m.clipboard_text()}
`.trimStart();

  const TRANSLATION_PLACEHOLDER = `{{sourceLanguage}} - ${m.source_language()}
{{targetLanguage}} - ${m.target_language()}
`;

  // form schema
  const schema = buildFormSchema(({ text, number, range }) => ({
    name: text().maxlength(64),
    modelName: text().maxlength(64),
    maxTokens: number().min(1).required(false),
    temperature: range().min(0).max(2).step(0.1).required(false),
    topP: range().min(0).max(1).step(0.1).required(false)
  }));

  // default values
  const DEFAULT_ICON = 'Robot';
  const DEFAULT_PROVIDER = 'ollama';
  const DEFAULT_TEMPERATURE = 1;
  const DEFAULT_TOP_P = 1;
  const MODEL_FETCH_TIMEOUT_MS = 5000;
</script>

<script lang="ts">
  import { enhance } from '$app/forms';
  import { alert } from '$lib/components/Alert.svelte';
  import CodeMirror from '$lib/components/CodeMirror.svelte';
  import IconSelector from '$lib/components/IconSelector.svelte';
  import Label from '$lib/components/Label.svelte';
  import Modal from '$lib/components/Modal.svelte';
  import Select from '$lib/components/Select.svelte';
  import { PROMPT_MARK } from '$lib/constants';
  import type { LLMClient } from '$lib/llm';
  import { NATURAL_CASES } from '$lib/matcher';
  import { selectableCustomProviders } from '$lib/providers';
  import { updateActionId } from '$lib/shortcut';
  import { Loading } from '$lib/states.svelte';
  import {
    anthropicApiKey,
    deepseekApiKey,
    geminiApiKey,
    lmstudioHost,
    ollamaHost,
    openaiApiKey,
    openrouterApiKey,
    providers,
    xaiApiKey
  } from '$lib/stores.svelte';
  import { json } from '@codemirror/lang-json';
  import { markdown } from '@codemirror/lang-markdown';
  import CubeIcon from 'phosphor-svelte/lib/CubeIcon';
  import SlidersHorizontalIcon from 'phosphor-svelte/lib/SlidersHorizontalIcon';
  import { onMount } from 'svelte';

  const { prompts }: { prompts: Prompt[] } = $props();
  const loading = new Loading();

  let promptId: string = $state('');
  let promptName: string = $state('');
  let promptIcon: string = $state(DEFAULT_ICON);
  let promptText: string = $state('');
  let systemPrompt: string = $state('');
  let modelProvider: string = $state(DEFAULT_PROVIDER);
  let modelName: string = $state('');
  let providerSelected = false;
  let translationMode: boolean = $state(false);
  let targetLanguage: string | null = $state(null);
  let maxTokens: number | undefined = $state(undefined);
  let temperature: number | undefined = $state(DEFAULT_TEMPERATURE);
  let topP: number | undefined = $state(DEFAULT_TOP_P);
  let customParamsJson = $state('{}');
  let customParamsEditor: CodeMirror;
  let promptPlaceholder = $derived(`${PROMPT_PLACEHOLDER}${translationMode ? TRANSLATION_PLACEHOLDER : ''}`);

  // fetched model list state
  let fetchedModels: string[] = $state([]);
  let modelsLoading: boolean = $state(false);
  let modelsRequestId = 0;
  let modelsAbortController: AbortController | null = null;
  let modelOptions = $derived(fetchedModels.map((id) => ({ value: id, label: id })));

  /**
   * Cancel any in-flight model list request and reset loading state.
   */
  function cancelModelFetch() {
    modelsRequestId += 1;
    if (modelsAbortController) {
      modelsAbortController.abort();
      modelsAbortController = null;
    }
    modelsLoading = false;
  }

  /**
   * Handle modal close by cancelling any pending model fetch.
   */
  function handleModalClose() {
    cancelModelFetch();
    fetchedModels = [];
  }

  /**
   * Fetch available model IDs for the selected provider.
   *
   * @param provider - provider ID or custom provider name
   * @param preserveCurrent - keep the existing model name in the option list when editing or installing
   */
  async function loadModels(provider: string, preserveCurrent = false) {
    cancelModelFetch();
    fetchedModels = [];

    if (!provider) {
      return;
    }

    const requestId = ++modelsRequestId;
    const controller = new AbortController();
    modelsAbortController = controller;
    modelsLoading = true;

    let client: LLMClient;
    try {
      const { createLLMClient } = await import('$lib/llm');
      if (requestId !== modelsRequestId) {
        return;
      }
      client = createLLMClient(provider);
    } catch {
      // Missing API key or unconfigured provider silently falls back to manual input.
      if (requestId === modelsRequestId) {
        modelsAbortController = null;
        modelsLoading = false;
      }
      return;
    }

    try {
      const models = await client.listModels({
        signal: controller.signal,
        timeoutMs: MODEL_FETCH_TIMEOUT_MS
      });
      if (requestId !== modelsRequestId) {
        return;
      }

      if (models.length > 0) {
        const current = modelName.trim();
        if (current && models.includes(current)) {
          fetchedModels = models;
        } else if (preserveCurrent && current) {
          fetchedModels = [current, ...models];
        } else {
          fetchedModels = models;
          modelName = models[0];
        }
      }
    } catch (error) {
      if (requestId !== modelsRequestId) {
        return;
      }
      if (error instanceof Error && error.name === 'AbortError') {
        return;
      }
      const isTimeout = error instanceof Error && error.name === 'TimeoutError';
      alert({
        level: 'warning',
        message: isTimeout ? m.model_list_fetch_timeout() : m.model_list_fetch_failed()
      });
    } finally {
      if (requestId === modelsRequestId) {
        modelsAbortController = null;
        modelsLoading = false;
      }
    }
  }

  onMount(() => {
    return () => {
      cancelModelFetch();
    };
  });

  // fill form fields
  const fillForm = (prompt: Prompt) => {
    promptName = prompt.id;
    promptIcon = prompt.icon || DEFAULT_ICON;
    promptText = prompt.prompt;
    systemPrompt = prompt.systemPrompt || '';
    modelProvider = prompt.provider;
    modelName = prompt.model;
    translationMode = Boolean(prompt.targetLanguage);
    targetLanguage = prompt.targetLanguage || null;
    maxTokens = prompt.maxTokens;
    temperature = prompt.temperature ?? DEFAULT_TEMPERATURE;
    topP = prompt.topP ?? DEFAULT_TOP_P;
    customParamsJson = prompt.customParams === undefined ? '{}' : JSON.stringify(prompt.customParams, null, 2);
  };

  /**
   * Wait for provider configuration stores to load.
   */
  async function waitForProviderStores() {
    await Promise.all([
      ollamaHost.ready,
      lmstudioHost.ready,
      openrouterApiKey.ready,
      openaiApiKey.ready,
      anthropicApiKey.ready,
      geminiApiKey.ready,
      xaiApiKey.ready,
      deepseekApiKey.ready,
      providers.ready
    ]);
  }

  // custom providers that fit in the dropdown next to built-in ones (option values must be unique)
  const customProviders = $derived(selectableCustomProviders(providers.current));

  /**
   * Pick the first configured provider in display order, falling back to Ollama when none are configured.
   *
   * @returns default provider ID or custom provider name
   */
  function getDefaultProvider(): string {
    const configured: Array<[string, string]> = [
      ['ollama', ollamaHost.current],
      ['lmstudio', lmstudioHost.current],
      ['openrouter', openrouterApiKey.current],
      ['openai', openaiApiKey.current],
      ['anthropic', anthropicApiKey.current],
      ['google', geminiApiKey.current],
      ['xai', xaiApiKey.current],
      ['deepseek', deepseekApiKey.current]
    ];
    for (const [provider, value] of configured) {
      if (value.trim()) {
        return provider;
      }
    }
    const firstCustom = customProviders.find((p) => p.baseUrl.trim() && p.apiKey.trim());
    return firstCustom ? firstCustom.name : DEFAULT_PROVIDER;
  }

  /**
   * Check whether a provider option is currently selectable in the dropdown.
   *
   * @param provider - provider ID or custom provider name
   * @returns whether the provider can be used
   */
  function isProviderSelectable(provider: string): boolean {
    switch (provider) {
      case 'ollama':
      case 'lmstudio':
        return true;
      case 'openrouter':
        return Boolean(openrouterApiKey.current.trim());
      case 'openai':
        return Boolean(openaiApiKey.current.trim());
      case 'anthropic':
        return Boolean(anthropicApiKey.current.trim());
      case 'google':
        return Boolean(geminiApiKey.current.trim());
      case 'xai':
        return Boolean(xaiApiKey.current.trim());
      case 'deepseek':
        return Boolean(deepseekApiKey.current.trim());
      default:
        return customProviders.some((p) => p.name === provider);
    }
  }

  // show modal dialog
  let modal: Modal;
  export const showModal = async (id?: string) => {
    await waitForProviderStores();
    if (id) {
      const prompt = prompts.find((p) => p.id === id);
      if (!prompt) {
        return;
      }
      promptId = id;
      fillForm(prompt);
    } else if (!providerSelected || !isProviderSelectable(modelProvider)) {
      const defaultProvider = getDefaultProvider();
      if (modelProvider !== defaultProvider) {
        modelProvider = defaultProvider;
        modelName = '';
      }
    }
    await modal.show();
    if (modal.isOpen()) {
      void loadModels(modelProvider, Boolean(id));
    }
  };

  // install from external source
  export const install = async (prompt: Prompt) => {
    if (modal.isOpen()) {
      return;
    }
    await waitForProviderStores();
    fillForm(prompt);
    await modal.show();
    if (modal.isOpen()) {
      void loadModels(modelProvider, true);
    }
  };

  /**
   * Save prompt to persistent storage.
   *
   * @param form - form element
   */
  function save(form: HTMLFormElement) {
    // validate inputs
    promptName = promptName.trim();
    if (!promptName) {
      alert({ level: 'error', message: m.name_empty() });
      form.querySelector<HTMLInputElement>('input[name="name"]')?.focus();
      return;
    }
    let prompt = prompts.find((p) => p.id === promptName);
    if (prompt && prompt.id !== promptId) {
      alert({ level: 'error', message: m.name_already_used() });
      const nameInput = form.querySelector('input[name="name"]');
      (nameInput as HTMLInputElement | null)?.focus();
      return;
    }
    modelName = modelName.trim();
    if (!modelName) {
      return;
    }
    if (!promptText || promptText.trim().length === 0) {
      alert({ level: 'error', message: m.prompt_content_empty() });
      return;
    }
    if (translationMode && !targetLanguage) {
      alert({ level: 'error', message: m.target_language_required() });
      const targetLanguageSelect = form.querySelector('.target-language');
      (targetLanguageSelect as HTMLSelectElement | null)?.focus();
      return;
    }

    let customParams: Record<string, unknown> | undefined;
    try {
      if (customParamsJson.trim()) {
        const parsed: unknown = JSON.parse(customParamsJson);
        if (parsed === null || typeof parsed !== 'object' || Array.isArray(parsed)) {
          throw new Error('Expected a JSON object');
        }
        if (Object.keys(parsed).length > 0) {
          customParams = parsed as Record<string, unknown>;
        }
      }
    } catch {
      alert({ level: 'error', message: m.custom_params_invalid() });
      customParamsEditor.focus();
      return;
    }

    // start saving
    loading.start();
    prompt = prompts.find((p) => p.id === promptId);
    if (prompt) {
      // update prompt
      if (prompt.id !== promptName) {
        prompt.id = promptName;
        updateActionId(PROMPT_MARK, promptId, promptName);
      }
      prompt.icon = promptIcon;
      prompt.prompt = promptText;
      prompt.systemPrompt = systemPrompt;
      prompt.provider = modelProvider;
      prompt.model = modelName;
      prompt.targetLanguage = translationMode ? targetLanguage || undefined : undefined;
      prompt.maxTokens = maxTokens;
      prompt.temperature = temperature;
      prompt.topP = topP;
      prompt.customParams = customParams;
      alert(m.prompt_updated_success());
    } else {
      // add new prompt
      prompts.push({
        id: promptName,
        icon: promptIcon,
        prompt: promptText,
        systemPrompt: systemPrompt,
        provider: modelProvider,
        model: modelName,
        targetLanguage: translationMode ? targetLanguage || undefined : undefined,
        maxTokens: maxTokens,
        temperature: temperature,
        topP: topP,
        customParams: customParams
      });
      // reset form
      promptName = '';
      promptIcon = DEFAULT_ICON;
      promptText = '';
      systemPrompt = '';
      modelProvider = getDefaultProvider();
      modelName = '';
      providerSelected = false;
      translationMode = false;
      targetLanguage = null;
      maxTokens = undefined;
      temperature = DEFAULT_TEMPERATURE;
      topP = DEFAULT_TOP_P;
      customParamsJson = '{}';
      alert(m.prompt_added_success());
    }
    modal.close();
    loading.end();
  }
</script>

<Modal title="{promptId ? m.update() : m.add()}{m.prompt_template()}" onclose={handleModalClose} bind:this={modal}>
  <form
    method="post"
    use:enhance={({ formElement, cancel }) => {
      cancel();
      save(formElement);
    }}
  >
    <fieldset class="fieldset">
      <Label required>{m.action_name()}</Label>
      <div class="flex items-center gap-2">
        <IconSelector bind:icon={promptIcon} />
        <input class="autofocus input grow input-sm" {...schema.name} bind:value={promptName} />
      </div>
      <div class="grid grid-cols-2 gap-2">
        <span>
          <Label required>{m.model_provider()}</Label>
          <Select
            bind:value={modelProvider}
            options={[
              { value: 'ollama', label: 'Ollama' },
              { value: 'lmstudio', label: 'LM Studio' },
              { value: 'openrouter', label: 'OpenRouter', disabled: !openrouterApiKey.current },
              { value: 'openai', label: 'OpenAI', disabled: !openaiApiKey.current },
              { value: 'anthropic', label: 'Anthropic', disabled: !anthropicApiKey.current },
              { value: 'google', label: 'Google', disabled: !geminiApiKey.current },
              { value: 'xai', label: 'xAI', disabled: !xaiApiKey.current },
              { value: 'deepseek', label: 'DeepSeek', disabled: !deepseekApiKey.current },
              ...customProviders.map((p) => ({ value: p.name, label: p.name }))
            ]}
            onchange={(event) => {
              const nextProvider = event.currentTarget.value;
              providerSelected = true;
              modelName = '';
              void loadModels(nextProvider, false);
            }}
            class="w-full select-sm"
          />
        </span>
        <span>
          <Label required>{m.model_name()}</Label>
          {#if modelsLoading}
            <label class="input w-full input-sm">
              <span class="loading size-4 loading-spinner opacity-50"></span>
              <input class="grow" {...schema.modelName} bind:value={modelName} disabled />
            </label>
          {:else if modelOptions.length > 0}
            <Select
              bind:value={modelName}
              options={modelOptions}
              placeholder={m.model_name()}
              class="w-full select-sm"
            />
          {:else}
            <label class="input w-full input-sm">
              <CubeIcon class="size-5 opacity-50" />
              <input class="grow" {...schema.modelName} bind:value={modelName} />
            </label>
          {/if}
        </span>
      </div>
      <Label required tip={m.prompt_tip()}>{m.prompt()}</Label>
      <div class="flex items-center gap-2">
        <label class="label mr-2 min-h-8 shrink-0 cursor-pointer justify-start gap-2">
          <input
            type="checkbox"
            class="checkbox checkbox-sm"
            bind:checked={translationMode}
            onchange={(event) => {
              if (event.currentTarget.checked && !promptId && !promptText.trim()) {
                promptText = m.translation_default_prompt({
                  targetLanguage: '{{targetLanguage}}',
                  selection: '{{selection}}'
                });
              }
            }}
          />
          <span>{m.translation_mode()}</span>
        </label>
        <Select
          bind:value={targetLanguage}
          options={NATURAL_CASES}
          placeholder={m.target_language()}
          disabled={!translationMode}
          class="target-language min-w-0 grow select-sm"
        />
      </div>
      <CodeMirror title={m.prompt()} language={markdown()} placeholder={promptPlaceholder} bind:document={promptText} />
      <div class="collapse-arrow collapse overflow-hidden border">
        <input type="checkbox" class="peer" />
        <div class="collapse-title border-b-transparent transition-all duration-200 peer-checked:border-b">
          <SlidersHorizontalIcon class="size-5" />
          {m.more_options()}
        </div>
        <div class="collapse-content flex flex-col gap-1.5">
          <!-- system prompt -->
          <Label>{m.system_prompt()}</Label>
          <CodeMirror title={m.system_prompt()} language={markdown()} bind:document={systemPrompt} />
          <!-- max tokens -->
          <Label tip={m.max_tokens_tip()}>{m.max_tokens()}</Label>
          <input class="input w-full input-sm" placeholder="0" {...schema.maxTokens} bind:value={maxTokens} />
          <!-- temperature -->
          <Label tip={m.temperature_tip()}>{m.temperature()}</Label>
          <label class="flex items-center gap-4">
            <div class="grow">
              <input class="range w-full text-emphasis range-xs" {...schema.temperature} bind:value={temperature} />
              <div class="mt-2 flex justify-between pl-1 text-xs opacity-70">
                <span>0</span>
                <span>0.5</span>
                <span>1.0</span>
                <span>1.5</span>
                <span>2.0</span>
              </div>
            </div>
            <span class="w-7 text-base font-light tracking-widest">{temperature?.toFixed(1)}</span>
          </label>
          <!-- top p -->
          <Label tip={m.top_p_tip()}>{m.top_p()}</Label>
          <label class="flex items-center gap-4">
            <div class="grow">
              <input class="range w-full text-emphasis range-xs" {...schema.topP} bind:value={topP} />
              <div class="mt-2 flex justify-between pl-1 text-xs opacity-70">
                <span>0</span>
                <span>0.5</span>
                <span>1.0</span>
              </div>
            </div>
            <span class="w-7 text-base font-light tracking-widest">{topP?.toFixed(1)}</span>
          </label>
          <!-- custom request parameters -->
          <Label tip={m.custom_params_tip()}>{m.custom_params()}</Label>
          <CodeMirror
            title={m.custom_params()}
            language={json()}
            tabSize={2}
            darkMode={true}
            bind:document={customParamsJson}
            bind:this={customParamsEditor}
          />
        </div>
      </div>
    </fieldset>
    <div class="modal-action">
      <button type="button" class="btn" onclick={() => modal.close()}>{m.cancel()}</button>
      <button type="submit" class="btn btn-submit" disabled={loading.started}>
        {m.confirm()}
        {#if loading.delayed}
          <span class="loading loading-xs loading-dots"></span>
        {/if}
      </button>
    </div>
  </form>
</Modal>
