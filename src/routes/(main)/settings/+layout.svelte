<script lang="ts">
  import { goto } from '$app/navigation';
  import { resolve } from '$app/paths';
  import { navigating, page } from '$app/state';
  import { alert } from '$lib/components/Alert.svelte';
  import Button from '$lib/components/Button.svelte';
  import { confirm } from '$lib/components/Confirm.svelte';
  import Title from '$lib/components/Title.svelte';
  import Updater from '$lib/components/Updater.svelte';
  import { Extensions, GitHub } from '$lib/icons';
  import { m } from '$lib/paraglide/messages';
  import { deLocalizeHref, getLocale } from '$lib/paraglide/runtime';
  import { PROVIDER_API_KEY_SETTINGS, resolveProviderConflicts } from '$lib/providers';
  import { settings as settingsStore } from '$lib/stores.svelte';
  import { decrypt } from '$lib/utils';
  import { getName, getVersion } from '@tauri-apps/api/app';
  import { open, save } from '@tauri-apps/plugin-dialog';
  import { readTextFile, writeTextFile } from '@tauri-apps/plugin-fs';
  import { openUrl } from '@tauri-apps/plugin-opener';
  import { type as getOsType } from '@tauri-apps/plugin-os';
  import { relaunch } from '@tauri-apps/plugin-process';
  import type { IconComponentProps } from 'phosphor-svelte';
  import ArrowLeftIcon from 'phosphor-svelte/lib/ArrowLeftIcon';
  import CodeIcon from 'phosphor-svelte/lib/CodeIcon';
  import DownloadIcon from 'phosphor-svelte/lib/DownloadIcon';
  import FileJsIcon from 'phosphor-svelte/lib/FileJsIcon';
  import GearIcon from 'phosphor-svelte/lib/GearIcon';
  import GearSixIcon from 'phosphor-svelte/lib/GearSixIcon';
  import MagnifyingGlassIcon from 'phosphor-svelte/lib/MagnifyingGlassIcon';
  import MouseLeftClickIcon from 'phosphor-svelte/lib/MouseLeftClickIcon';
  import PaletteIcon from 'phosphor-svelte/lib/PaletteIcon';
  import RobotIcon from 'phosphor-svelte/lib/RobotIcon';
  import ScanIcon from 'phosphor-svelte/lib/ScanIcon';
  import ScrollIcon from 'phosphor-svelte/lib/ScrollIcon';
  import SphereIcon from 'phosphor-svelte/lib/SphereIcon';
  import UploadIcon from 'phosphor-svelte/lib/UploadIcon';
  import { onMount, untrack, type Component, type Snippet } from 'svelte';

  let { children }: { children: Snippet } = $props();

  // sidebar width
  const SIDEBAR_WIDTH = '13rem';

  // active settings path, updated immediately when switching between settings pages
  const activePath = $derived.by(() => {
    const targetPath = navigating.to?.url ? deLocalizeHref(navigating.to.url.pathname) : null;
    if (targetPath?.startsWith('/settings/')) {
      return targetPath;
    }
    return deLocalizeHref(page.url.pathname);
  });

  // sliding selection indicator for sidebar menu
  let menuList: HTMLUListElement | undefined = $state();
  let indicator = $state({ top: 0, left: 0, width: 0, height: 0, visible: false, ready: false });
  let rafId: number | undefined;

  function cancelIndicatorRaf() {
    if (rafId !== undefined) {
      cancelAnimationFrame(rafId);
      rafId = undefined;
    }
  }

  function updateIndicator() {
    if (!menuList) {
      return;
    }
    const activeItem = menuList.querySelector<HTMLElement>('a[data-active]');
    if (!activeItem) {
      cancelIndicatorRaf();
      indicator.visible = false;
      indicator.ready = false;
      return;
    }
    const listRect = menuList.getBoundingClientRect();
    const itemRect = activeItem.getBoundingClientRect();
    indicator.top = itemRect.top - listRect.top;
    indicator.left = itemRect.left - listRect.left;
    indicator.width = itemRect.width;
    indicator.height = itemRect.height;
    if (!untrack(() => indicator.visible)) {
      indicator.visible = true;
      cancelIndicatorRaf();
      rafId = requestAnimationFrame(() => {
        rafId = requestAnimationFrame(() => {
          rafId = undefined;
          if (indicator.visible) {
            indicator.ready = true;
          }
        });
      });
    }
  }

  $effect(() => {
    void activePath;
    updateIndicator();
  });

  onMount(() => {
    if (!menuList) {
      return;
    }
    const observer = new ResizeObserver(() => {
      updateIndicator();
    });
    observer.observe(menuList);
    return () => {
      observer.disconnect();
      cancelIndicatorRaf();
    };
  });

  // configuration transfer
  const JSON_FILTER = [{ name: 'JSON', extensions: ['json'] }];
  type Settings = Record<string, unknown>;
  type Config = { appVersion: string; osType: string; settings: Settings };

  /**
   * Check whether a value is a non-array object.
   *
   * @param value - value to check
   * @returns whether the value is a non-array object
   */
  function isObject(value: unknown): value is Settings {
    return value !== null && typeof value === 'object' && !Array.isArray(value);
  }

  /**
   * Clean imported settings when moving between operating systems.
   *
   * @param settings - imported settings
   * @param sourceOsType - operating system recorded in the import file
   * @param targetOsType - current operating system
   * @param currentSettings - settings that belong to the current machine
   * @returns settings ready to import
   */
  function cleanImportedSettings(
    settings: Settings,
    sourceOsType: string,
    targetOsType: string,
    currentSettings: Settings
  ): Settings {
    if (sourceOsType === targetOsType) {
      return settings;
    }

    const cleaned = { ...settings };
    cleaned.copyKey = targetOsType === 'macos' ? 'command_c' : 'ctrl_insert';
    cleaned.nodePath = '';
    cleaned.denoPath = '';
    cleaned.pythonPath = '';
    delete cleaned.popupWindowSize;
    // OCR languages are installed per Windows system, and Apple Vision's options apply to macOS only
    for (const key of ['ocrLanguage', 'ocrRecognitionLevel']) {
      delete cleaned[key];
    }

    for (const key of ['autoStart', 'accessibility']) {
      if (Object.hasOwn(currentSettings, key)) {
        cleaned[key] = currentSettings[key];
      } else {
        delete cleaned[key];
      }
    }

    if (Array.isArray(settings.searchers)) {
      cleaned.searchers = settings.searchers.map((value) => {
        if (!isObject(value)) {
          return value;
        }
        const searcher = { ...value };
        delete searcher.browser;
        return searcher;
      });
    }

    cleaned.blacklist = Array.isArray(settings.blacklist)
      ? settings.blacklist.filter((value) => typeof value === 'string' && /^https?:\/\//i.test(value))
      : [];

    const ignoredActions: string[] = [];
    if (Array.isArray(settings.scripts)) {
      cleaned.scripts = settings.scripts.filter((value) => {
        if (!isObject(value) || (value.lang !== 'shell' && value.lang !== 'powershell')) {
          return true;
        }
        if (typeof value.id === 'string') {
          ignoredActions.push(`script-${value.id}`);
        }
        return false;
      });
    }

    if (ignoredActions.length > 0 && isObject(settings.shortcuts)) {
      cleaned.shortcuts = Object.fromEntries(
        Object.entries(settings.shortcuts).map(([shortcut, value]) => {
          if (!isObject(value) || !Array.isArray(value.rules)) {
            return [shortcut, value];
          }
          const rules = value.rules.filter(
            (rule) => !isObject(rule) || typeof rule.action !== 'string' || !ignoredActions.includes(rule.action)
          );
          return [shortcut, { ...value, rules }];
        })
      );
    }

    return cleaned;
  }

  /**
   * Rename imported custom providers whose names are empty, repeated or taken by a built-in provider,
   * moving prompts and history to the renamed provider when the built-in one has no API key.
   *
   * @param settings - imported settings, with API keys still encrypted as stored
   * @returns settings ready to import
   */
  function cleanImportedProviders(settings: Settings): Settings {
    const resolved = resolveProviderConflicts(settings, (provider) => {
      const setting = PROVIDER_API_KEY_SETTINGS[provider];
      const apiKey = setting ? settings[setting] : undefined;
      return !setting || (typeof apiKey === 'string' && Boolean(decrypt(apiKey).trim()));
    });
    return { ...settings, ...resolved };
  }

  /**
   * Check whether settings contain a non-empty API key.
   *
   * @param settings - settings to inspect
   * @returns whether the exported data contains sensitive information
   */
  function hasSensitiveSettings(settings: Settings): boolean {
    return (
      Object.entries(settings).some(
        ([key, value]) => key.endsWith('ApiKey') && typeof value === 'string' && value.length > 0
      ) ||
      (Array.isArray(settings.providers) &&
        settings.providers.some(
          (provider) => isObject(provider) && typeof provider.apiKey === 'string' && provider.apiKey.length > 0
        ))
    );
  }

  /**
   * Parse and validate exported configuration content.
   *
   * @param contents - JSON configuration file content
   * @returns validated configuration data
   */
  async function parseConfig(contents: string): Promise<Config> {
    const config: unknown = JSON.parse(contents);
    const appName = await getName();
    if (
      !isObject(config) ||
      config.appName !== appName ||
      typeof config.appVersion !== 'string' ||
      typeof config.osType !== 'string' ||
      !isObject(config.settings)
    ) {
      throw new Error('Invalid or unsupported TextGO configuration file.');
    }
    return { appVersion: config.appVersion, osType: config.osType, settings: config.settings };
  }

  /**
   * Replace all persisted settings with the provided data.
   *
   * @param settings - settings to persist
   */
  async function writeSettings(settings: Settings) {
    await settingsStore.clear();
    for (const [key, value] of Object.entries(settings)) {
      await settingsStore.set(key, value);
    }
    await settingsStore.save();
  }

  /**
   * Replace current settings and restore their backup if writing fails.
   *
   * @param settings - settings to import
   * @param backup - current settings to restore if writing fails
   */
  async function replaceSettings(settings: Settings, backup: Settings) {
    try {
      await writeSettings(settings);
    } catch (error) {
      try {
        await writeSettings(backup);
      } catch (rollbackError) {
        throw new AggregateError([error, rollbackError], 'Failed to import and restore configuration.', {
          cause: rollbackError
        });
      }
      throw error;
    }
  }

  /**
   * Select a destination and export all settings with app metadata.
   *
   * @param settings - settings to export
   */
  async function exportConfig(settings: Settings) {
    try {
      const [appName, appVersion] = await Promise.all([getName(), getVersion()]);
      const osType = getOsType();
      // format local date as YYYYMMDD
      const exportDate = new Intl.DateTimeFormat('sv-SE').format(new Date()).replaceAll('-', '');
      const path = await save({
        defaultPath: `${appName}_${appVersion}_${osType}_${exportDate}.json`,
        filters: JSON_FILTER
      });
      if (!path) {
        return;
      }

      await writeTextFile(path, `${JSON.stringify({ appName, appVersion, osType, settings }, null, 2)}\n`);
      alert(m.export_success());
    } catch (error) {
      console.error('Failed to export configuration:', error);
      alert({ level: 'error', message: m.export_failed() });
    }
  }

  /**
   * Read current settings and request confirmation when they contain API keys.
   */
  async function handleExport() {
    try {
      const settings = Object.fromEntries(await settingsStore.entries<unknown>());
      if (hasSensitiveSettings(settings)) {
        confirm({
          title: m.export_all_settings(),
          message: m.export_sensitive_message(),
          onconfirm: () => void exportConfig(settings)
        });
        return;
      }

      await exportConfig(settings);
    } catch (error) {
      console.error('Failed to read configuration for export:', error);
      alert({ level: 'error', message: m.export_failed() });
    }
  }

  /**
   * Replace current settings and relaunch the app after a successful import.
   *
   * @param config - validated configuration to import
   */
  async function importConfig(config: Config) {
    try {
      const backup = Object.fromEntries(await settingsStore.entries<unknown>());
      const settings = cleanImportedProviders(
        cleanImportedSettings(config.settings, config.osType, getOsType(), backup)
      );
      await replaceSettings(settings, backup);
    } catch (error) {
      console.error('Failed to import configuration:', error);
      alert({
        level: 'error',
        message: error instanceof AggregateError ? m.import_restore_failed() : m.import_failed()
      });
      return;
    }

    try {
      await relaunch();
    } catch (error) {
      console.error('Failed to relaunch after importing configuration:', error);
      alert({ level: 'error', message: m.import_restart_failed(), timeout: 5000 });
    }
  }

  /**
   * Select, validate, and confirm a configuration file for import.
   */
  async function handleImport() {
    let contents: string;
    try {
      const path = await open({
        multiple: false,
        directory: false,
        filters: JSON_FILTER
      });
      if (!path) {
        return;
      }
      contents = await readTextFile(path);
    } catch (error) {
      console.error('Failed to read configuration file:', error);
      alert({ level: 'error', message: m.import_failed() });
      return;
    }

    let config: Config;
    try {
      config = await parseConfig(contents);
    } catch (error) {
      console.error('Invalid configuration file:', error);
      alert({ level: 'error', message: m.import_file_invalid() });
      return;
    }

    confirm({
      title: `${m.import_all_settings()} [${config.osType}/v${config.appVersion}]`,
      message: m.import_overwrite_message(),
      onconfirm: () => void importConfig(config)
    });
  }
</script>

<Title>
  <Button
    size="md"
    icon={ArrowLeftIcon}
    class="border-none gradient bg-base-300"
    onclick={() => goto(resolve('/(main)/shortcuts'))}
  />
  <div class="pointer-events-none mx-auto flex items-center gap-1 pl-28.75">
    <GearSixIcon class="size-5 opacity-80" />
    <span class="tracking-wider">{m.settings()}</span>
  </div>
  <div class="flex items-center gap-2">
    <Button
      size="sm"
      icon={UploadIcon}
      iconClass="opacity-80"
      text={m.export_all_settings()}
      onclick={() => handleExport()}
    />
    <Button
      size="sm"
      icon={DownloadIcon}
      iconClass="opacity-80"
      text={m.import_all_settings()}
      onclick={() => handleImport()}
    />
    <div class="divider mx-0 my-auto divider-horizontal h-5 w-2 opacity-50"></div>
    <button
      class="cursor-pointer opacity-50 transition-opacity hover:opacity-100"
      onclick={() => {
        const locale = getLocale();
        openUrl(`https://textgo.xylitol.top${locale === 'en' ? '' : `/${locale}`}/extensions`);
      }}
    >
      <Extensions class="size-5" />
    </button>
    <button
      class="cursor-pointer opacity-50 transition-opacity hover:opacity-100"
      onclick={() => openUrl('https://github.com/C5H12O5/TextGO')}
    >
      <GitHub class="size-5" />
    </button>
  </div>
</Title>

{#snippet menu(icon: Component<IconComponentProps>, text: string, href: string)}
  {@const Icon = icon}
  {@const active = activePath === href}
  <li>
    <!-- eslint-disable svelte/no-navigation-without-resolve -->
    <a
      {href}
      data-active={active ? '' : undefined}
      class="relative z-1 gap-2 rounded-field transition-colors duration-200 active:bg-none {active
        ? 'text-neutral-content hover:bg-transparent hover:shadow-none active:bg-transparent active:text-neutral-content windows:text-base-content windows:active:text-base-content'
        : 'active:bg-base-content/5 active:text-inherit'}"
    >
      <Icon class="size-5 opacity-80" />
      <span class="truncate">{text}</span>
    </a>
    <!-- eslint-enable svelte/no-navigation-without-resolve -->
  </li>
{/snippet}

<div class="h-(--app-h)">
  <div class="fixed top-10.5 bottom-2 flex flex-col overflow-y-auto rounded-container p-0" style:width={SIDEBAR_WIDTH}>
    <ul class="menu relative w-full gap-1" bind:this={menuList}>
      {#if indicator.visible}
        <div
          aria-hidden="true"
          class="pointer-events-none absolute! top-0 left-0 z-0 rounded-field menu-emphasis {indicator.ready
            ? 'motion-safe:transition-[transform,height] motion-safe:duration-200 motion-safe:ease-[cubic-bezier(0.22,1,0.36,1)]'
            : ''}"
          style:width="{indicator.width}px"
          style:height="{indicator.height}px"
          style:transform="translate3d({indicator.left}px, {indicator.top}px, 0)"
        ></div>
      {/if}
      <li class="menu-title pl-1 text-xs">{m.custom_recognitions()}</li>
      {@render menu(SphereIcon, m.model(), resolve('/(main)/settings/model'))}
      {@render menu(ScrollIcon, m.regexp(), resolve('/(main)/settings/regexp'))}
      {@render menu(FileJsIcon, m.predicate(), resolve('/(main)/settings/predicate'))}
      <div class="divider my-0 opacity-50"></div>
      <li class="menu-title pl-1 text-xs">{m.custom_actions()}</li>
      {@render menu(RobotIcon, m.ai_conversation(), resolve('/(main)/settings/prompt'))}
      {@render menu(CodeIcon, m.script_execution(), resolve('/(main)/settings/script'))}
      {@render menu(MagnifyingGlassIcon, m.web_search(), resolve('/(main)/settings/searcher'))}
      <div class="divider my-0 opacity-50"></div>
      {@render menu(PaletteIcon, m.display_settings(), resolve('/(main)/settings/display'))}
      {@render menu(MouseLeftClickIcon, m.mouse_settings(), resolve('/(main)/settings/mouse'))}
      {@render menu(ScanIcon, m.screenshot_ocr(), resolve('/(main)/settings/ocr'))}
      {@render menu(GearIcon, m.general_settings(), resolve('/(main)/settings/general'))}
    </ul>
    <Updater />
  </div>
  <div class="overflow-y-auto p-2 pt-0 pr-0" style:margin-left={SIDEBAR_WIDTH}>
    {@render children()}
  </div>
</div>
