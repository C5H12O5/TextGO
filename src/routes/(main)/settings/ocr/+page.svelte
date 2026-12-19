<script lang="ts">
  import Label from '$lib/components/Label.svelte';
  import Select from '$lib/components/Select.svelte';
  import Setting from '$lib/components/Setting.svelte';
  import Toggle from '$lib/components/Toggle.svelte';
  import { m } from '$lib/paraglide/messages';
  import { getLocale } from '$lib/paraglide/runtime';
  import { ocrAutoRecognize, ocrEngine, ocrLanguage, ocrMergeLines, ocrRecognitionLevel } from '$lib/stores.svelte';
  import type { Option } from '$lib/types';
  import { invoke } from '@tauri-apps/api/core';
  import { type } from '@tauri-apps/plugin-os';
  import ScanIcon from 'phosphor-svelte/lib/ScanIcon';

  const osType = type();

  // option value standing for no chosen language, stored as an empty tag: Windows OCR reads the
  // user's profile languages and Apple Vision detects the language
  const DEFAULT_LANGUAGE = 'default';

  // the system engine's options; Apple Vision also has a recognition speed
  const systemEngine = $derived(ocrEngine.current === 'system' && (osType === 'windows' || osType === 'macos'));
  const visionEngine = $derived(osType === 'macos' && ocrEngine.current === 'system');

  // languages the system engine can read: those installed for Windows OCR, or those Apple Vision
  // reads at the chosen speed, which it names by their tags
  let languages: { tag: string; name: string }[] = $state([]);

  let displayNames: Intl.DisplayNames | null = null;
  try {
    displayNames = new Intl.DisplayNames([getLocale()], { type: 'language' });
  } catch (error) {
    console.error(`Failed to name OCR languages: ${error}`);
  }

  /**
   * Name a language in the interface language, unless the engine already named it.
   *
   * @param tag - BCP-47 tag
   * @param name - name given by the engine, or the tag itself
   * @returns name to show
   */
  function languageName(tag: string, name = tag): string {
    if (name !== tag) {
      return name;
    }
    try {
      return displayNames?.of(tag) ?? tag;
    } catch {
      return tag;
    }
  }

  const languageOptions = $derived.by(() => {
    const options: Option[] = [
      { value: DEFAULT_LANGUAGE, label: osType === 'macos' ? m.ocr_language_auto() : m.ocr_language_default() },
      ...languages.map(({ tag, name }) => ({ value: tag, label: languageName(tag, name) }))
    ];
    // a chosen language that can no longer be read stays listed; recognition falls back to the default
    const chosen = ocrLanguage.current;
    if (chosen && !languages.some(({ tag }) => tag === chosen)) {
      options.push({ value: chosen, label: languageName(chosen) });
    }
    return options;
  });

  $effect(() => {
    if (osType !== 'windows' && osType !== 'macos') {
      return;
    }
    // Apple Vision reads fewer languages at the fast level
    const fast = osType === 'macos' && ocrRecognitionLevel.current === 'fast';
    let active = true;
    invoke<{ tag: string; name: string }[]>('get_ocr_languages', { fast })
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
    {#if visionEngine}
      <div class="divider my-0 opacity-60"></div>
      <fieldset class="flex min-w-0 items-center justify-between gap-1">
        <Label inline tip={m.ocr_level_explain()} tipPlacement="duplex">{m.ocr_level()}</Label>
        <Select
          options={[
            { value: 'accurate', label: m.ocr_level_accurate() },
            { value: 'fast', label: m.ocr_level_fast() }
          ]}
          bind:value={ocrRecognitionLevel.current}
          class="w-36 select-sm"
        />
      </fieldset>
    {/if}
    {#if systemEngine}
      <div class="divider my-0 opacity-60"></div>
      <fieldset class="flex min-w-0 items-center justify-between gap-1">
        <Label
          inline
          tip={osType === 'macos' ? m.ocr_language_vision_explain() : m.ocr_language_explain()}
          tipPlacement="duplex"
        >
          {m.ocr_language()}
        </Label>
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
      <Label inline tip={m.ocr_merge_lines_explain()} tipPlacement="duplex">{m.ocr_merge_lines()}</Label>
      <Toggle bind:value={ocrMergeLines.current} />
    </fieldset>
    <div class="divider my-0 opacity-60"></div>
    <fieldset class="flex items-center justify-between gap-1">
      <Label inline tip={m.ocr_auto_recognize_explain()} tipPlacement="duplex">{m.ocr_auto_recognize()}</Label>
      <Toggle bind:value={ocrAutoRecognize.current} />
    </fieldset>
  </Setting>
</div>
