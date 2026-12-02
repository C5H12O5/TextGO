<script lang="ts">
  import Button from '$lib/components/Button.svelte';
  import Label from '$lib/components/Label.svelte';
  import Select from '$lib/components/Select.svelte';
  import Setting from '$lib/components/Setting.svelte';
  import ThemeEditor from '$lib/components/ThemeEditor.svelte';
  import Toggle from '$lib/components/Toggle.svelte';
  import { setupTray } from '$lib/helpers';
  import { m } from '$lib/paraglide/messages';
  import { getLocale, setLocale, type Locale } from '$lib/paraglide/runtime';
  import { accessibility, autoStart, autoUpdate, historySize, minimizeToTray, theme } from '$lib/stores.svelte';
  import { invoke } from '@tauri-apps/api/core';
  import { getCurrentWindow } from '@tauri-apps/api/window';
  import { disable, enable, isEnabled } from '@tauri-apps/plugin-autostart';
  import { type } from '@tauri-apps/plugin-os';
  import CheckCircleIcon from 'phosphor-svelte/lib/CheckCircleIcon';
  import ClockCounterClockwiseIcon from 'phosphor-svelte/lib/ClockCounterClockwiseIcon';
  import MonitorIcon from 'phosphor-svelte/lib/MonitorIcon';
  import ShieldCheckIcon from 'phosphor-svelte/lib/ShieldCheckIcon';
  import WarningCircleIcon from 'phosphor-svelte/lib/WarningCircleIcon';
  import { onMount } from 'svelte';

  // operating system type
  const osType = type();

  // current language
  let locale: Locale = $state(getLocale());

  // screen recording permission for screenshot OCR, null until checked
  let screenRecording: boolean | null = $state(null);

  /**
   * Toggle auto start status.
   *
   * @param enabled - whether to enable auto start
   */
  async function toggleAutoStart(enabled: boolean) {
    try {
      if (enabled) {
        await enable();
      } else {
        await disable();
      }
      autoStart.current = enabled;
    } catch (error) {
      console.error(`Failed to toggle auto start status: ${error}`);
      // revert the status on error
      autoStart.current = !enabled;
    }
  }

  // check auto start and permission status on mount
  onMount(() => {
    let active = true;
    let accessibilityTimer: ReturnType<typeof setInterval> | null = null;

    const stopAccessibilityPolling = () => {
      if (accessibilityTimer) {
        clearInterval(accessibilityTimer);
        accessibilityTimer = null;
      }
    };

    const syncAccessibility = async () => {
      try {
        await accessibility.ready.catch(() => {});
        const granted = await invoke<boolean>('check_accessibility');
        if (!active) {
          return;
        }
        accessibility.current = granted;
        if (granted) {
          stopAccessibilityPolling();
        } else if (!accessibilityTimer) {
          accessibilityTimer = setInterval(() => {
            void syncAccessibility();
          }, 1000);
        }
      } catch (error) {
        console.error(`Failed to check accessibility status: ${error}`);
      }
    };

    // macOS only reports a new grant after a restart, so there is no point polling
    const syncScreenRecording = async () => {
      try {
        const granted = await invoke<boolean>('check_screen_recording');
        if (active) {
          screenRecording = granted;
        }
      } catch (error) {
        console.error(`Failed to check screen recording status: ${error}`);
      }
    };

    isEnabled()
      .then((enabled) => {
        if (active) {
          autoStart.current = enabled;
        }
      })
      .catch((error) => {
        console.error(`Failed to check auto start status: ${error}`);
      });

    if (osType === 'macos') {
      void syncAccessibility();
      void syncScreenRecording();
    }

    const unlistenFocus =
      osType === 'macos'
        ? getCurrentWindow().onFocusChanged(({ payload: focused }) => {
            if (focused) {
              void syncAccessibility();
              void syncScreenRecording();
            }
          })
        : null;

    return () => {
      active = false;
      stopAccessibilityPolling();
      unlistenFocus?.then((unlisten) => unlisten());
    };
  });
</script>

{#snippet permissionStatus(granted: boolean, request: () => Promise<unknown>)}
  {#if granted}
    <div class="badge bg-base-200 text-emphasis">
      <CheckCircleIcon class="size-4" />
      <span class="text-sm">{m.permission_granted()}</span>
    </div>
  {:else}
    <Button
      icon={WarningCircleIcon}
      text={m.request_permission()}
      square={false}
      class="border-emphasis/30 bg-base-200 text-emphasis"
      onclick={() => {
        request().catch((error) => console.error(`Failed to open permission settings: ${error}`));
      }}
    />
  {/if}
{/snippet}

<div class="flex flex-col gap-2">
  <Setting icon={MonitorIcon} title={m.appearance_settings()}>
    <fieldset class="flex items-center justify-between gap-1">
      <Label inline>{m.language_settings()}</Label>
      <Select
        value={locale}
        options={[
          { value: 'en', label: 'English' },
          { value: 'zh-CN', label: '简体中文' }
        ]}
        class="w-36 select-sm"
        onchange={async (event) => {
          const target = event.currentTarget;
          locale = target.value as Locale;
          await setupTray(locale);
          setLocale(locale);
        }}
      />
    </fieldset>
    <div class="divider my-0 opacity-60"></div>
    <fieldset class="flex items-center justify-between gap-1">
      <Label inline>{m.theme_settings()}</Label>
      <Select
        options={[
          { value: 'light', label: m.light_theme() },
          { value: 'dark', label: m.dark_theme() },
          { value: 'system', label: m.system_theme() },
          { value: 'system-inverse', label: m.system_inverse_theme() }
        ]}
        bind:value={theme.current}
        class="w-36 select-sm"
      />
    </fieldset>
    <div class="divider my-0 opacity-60"></div>
    <ThemeEditor />
  </Setting>
  <Setting icon={ClockCounterClockwiseIcon} title={m.history()}>
    <fieldset class="flex items-center justify-between gap-1">
      <Label inline>{m.history_limit()}</Label>
      <Select
        options={[
          { value: 0, label: m.history_none() },
          { value: 3, label: m.history_limit_3() },
          { value: 5, label: m.history_limit_5() },
          { value: 10, label: m.history_limit_10() },
          { value: 20, label: m.history_limit_20() }
        ]}
        bind:value={historySize.current}
        class="w-36 select-sm"
      />
    </fieldset>
  </Setting>
  <Setting icon={ShieldCheckIcon} title={m.behavior_settings()}>
    {#if osType === 'macos'}
      <fieldset class="flex items-center justify-between gap-1">
        <Label tip={m.accessibility_explain()} tipPlacement="duplex">{m.accessibility()}</Label>
        {@render permissionStatus(accessibility.current, () => invoke('open_accessibility'))}
      </fieldset>
      <div class="divider my-0 opacity-60"></div>
      <fieldset class="flex items-center justify-between gap-1">
        <Label tip={m.screen_recording_explain()} tipPlacement="duplex">{m.screen_recording()}</Label>
        {#if screenRecording !== null}
          {@render permissionStatus(screenRecording, () => invoke('open_screen_recording'))}
        {/if}
      </fieldset>
      <div class="divider my-0 opacity-60"></div>
    {/if}
    <fieldset class="flex items-center justify-between gap-1">
      <Label>{m.auto_update()}</Label>
      <Toggle bind:value={autoUpdate.current} />
    </fieldset>
    <div class="divider my-0 opacity-60"></div>
    <fieldset class="flex items-center justify-between gap-1">
      <Label>{m.auto_start()}</Label>
      <Toggle value={autoStart.current} onchange={(event) => toggleAutoStart(event.currentTarget.checked)} />
    </fieldset>
    <div class="divider my-0 opacity-60"></div>
    <fieldset class="flex items-center justify-between gap-1">
      <Label>{m.minimize_to_tray()}</Label>
      <Toggle bind:value={minimizeToTray.current} />
    </fieldset>
  </Setting>
</div>
