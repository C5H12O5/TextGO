<script lang="ts">
  import Label from '$lib/components/Label.svelte';
  import Select from '$lib/components/Select.svelte';
  import Setting from '$lib/components/Setting.svelte';
  import Toggle from '$lib/components/Toggle.svelte';
  import { m } from '$lib/paraglide/messages';
  import { ocrAutoRecognize, ocrEngine, ocrLanguage } from '$lib/stores.svelte';
  import type { Option } from '$lib/types';
  import { invoke } from '@tauri-apps/api/core';
  import { type } from '@tauri-apps/plugin-os';
  import ScanIcon from 'phosphor-svelte/lib/ScanIcon';
  import { onMount } from 'svelte';

  const osType = type();

  // option value standing for the user's profile languages, stored as an empty tag
  const DEFAULT_LANGUAGE = 'default';

  // languages Windows OCR can read on this system
  let languages: { tag: string; name: string }[] = $state([]);

  const languageOptions = $derived.by(() => {
    const options: Option[] = [
      { value: DEFAULT_LANGUAGE, label: m.ocr_language_default() },
      ...languages.map(({ tag, name }) => ({ value: tag, label: name }))
    ];
    // a chosen language that was uninstalled stays listed; recognition falls back to the default
    const chosen = ocrLanguage.current;
    if (chosen && !languages.some(({ tag }) => tag === chosen)) {
      options.push({ value: chosen, label: chosen });
    }
    return options;
  });

  onMount(() => {
    if (osType !== 'windows') {
      return;
    }
    let active = true;
    invoke<{ tag: string; name: string }[]>('get_ocr_languages')
      .then((list) => {
        if (active) {
          languages = list;
        }
      })
      .catch((error) => console.error(`Failed to list OCR languages: ${error}`));
    return () => {
      active = false;
    };
  });
</script>

<div class="flex flex-col gap-2">
  <Setting icon={ScanIcon} title={m.screenshot_ocr()}>
    <fieldset class="flex min-w-0 items-center justify-between gap-1">
      <Label inline tip={m.ocr_engine_explain()} tipPlacement="duplex">{m.ocr_engine()}</Label>
      <Select
        options={[
          { value: 'system', label: osType === 'macos' ? m.ocr_engine_vision() : m.ocr_engine_windows() },
          { value: 'paddle_builtin', label: m.ocr_engine_paddle() }
        ]}
        bind:value={ocrEngine.current}
        class="w-36 select-sm"
      />
    </fieldset>
    {#if osType === 'windows' && ocrEngine.current === 'system'}
      <div class="divider my-0 opacity-60"></div>
      <fieldset class="flex min-w-0 items-center justify-between gap-1">
        <Label inline tip={m.ocr_language_explain()} tipPlacement="duplex">{m.ocr_language()}</Label>
        <Select
          options={languageOptions}
          bind:value={
            () => ocrLanguage.current || DEFAULT_LANGUAGE,
            (value) => (ocrLanguage.current = value === DEFAULT_LANGUAGE ? '' : String(value ?? ''))
          }
          class="w-36 select-sm"
        />
      </fieldset>
    {/if}
    <div class="divider my-0 opacity-60"></div>
    <fieldset class="flex items-center justify-between gap-1">
      <Label inline tip={m.ocr_auto_recognize_explain()} tipPlacement="duplex">{m.ocr_auto_recognize()}</Label>
      <Toggle bind:value={ocrAutoRecognize.current} />
    </fieldset>
  </Setting>
</div>
