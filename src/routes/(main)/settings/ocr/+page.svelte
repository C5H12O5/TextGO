<script lang="ts">
  import Label from '$lib/components/Label.svelte';
  import Select from '$lib/components/Select.svelte';
  import Setting from '$lib/components/Setting.svelte';
  import Toggle from '$lib/components/Toggle.svelte';
  import { m } from '$lib/paraglide/messages';
  import { ocrAutoRecognize, ocrEngine } from '$lib/stores.svelte';
  import { type } from '@tauri-apps/plugin-os';
  import ScanIcon from 'phosphor-svelte/lib/ScanIcon';

  const osType = type();
</script>

<div class="flex flex-col gap-2">
  <Setting icon={ScanIcon} title={m.screenshot_ocr()}>
    <fieldset class="flex min-w-0 items-center justify-between gap-1">
      <Label inline tip={m.ocr_engine_explain()} tipPlacement="duplex">{m.ocr_engine()}</Label>
      <Select
        options={[
          { value: 'system', label: osType === 'macos' ? m.ocr_engine_vision() : m.ocr_engine_windows() },
          { value: 'paddle_builtin', label: m.ocr_engine_paddle_builtin() }
        ]}
        bind:value={ocrEngine.current}
        class="w-56 select-sm"
      />
    </fieldset>
    <div class="divider my-0 opacity-60"></div>
    <fieldset class="flex items-center justify-between gap-1">
      <Label inline tip={m.ocr_auto_recognize_explain()} tipPlacement="duplex">{m.ocr_auto_recognize()}</Label>
      <Toggle bind:value={ocrAutoRecognize.current} />
    </fieldset>
  </Setting>
</div>
