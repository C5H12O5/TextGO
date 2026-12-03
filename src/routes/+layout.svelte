<script lang="ts">
  import { dev } from '$app/env';
  import Alert from '$lib/components/Alert.svelte';
  import Confirm from '$lib/components/Confirm.svelte';
  import { getLocale, localStorageKey } from '$lib/paraglide/runtime';
  import { customThemes, theme } from '$lib/stores.svelte';
  import { buildRuntimeStyles, isSystemTheme, resolveTheme } from '$lib/theme';
  import { getCurrentWindow } from '@tauri-apps/api/window';
  import { platform } from '@tauri-apps/plugin-os';
  import type { Snippet } from 'svelte';
  import { onMount } from 'svelte';
  import { MediaQuery } from 'svelte/reactivity';
  // import fonts
  import '@fontsource-variable/noto-sans';
  import '@fontsource-variable/noto-sans-sc';
  // import styles
  import 'tippy.js/animations/scale.css';
  import 'tippy.js/dist/tippy.css';
  import '../app.css';

  let { children }: { children: Snippet } = $props();

  // runtime custom theme style element
  let customThemeStyle: HTMLStyleElement | null = $state(null);

  // apply custom theme styles to the current window
  $effect(() => {
    if (!customThemeStyle) {
      return;
    }
    try {
      customThemeStyle.textContent = buildRuntimeStyles(customThemes.current);
    } catch {
      customThemeStyle.textContent = '';
    }
  });

  // auto switch theme when system theme changes
  const prefersDark = new MediaQuery('(prefers-color-scheme: dark)');
  $effect(() => {
    if (isSystemTheme(theme.current)) {
      const root = document.documentElement;
      root.setAttribute('data-theme', resolveTheme(theme.current, prefersDark.current));
    }
  });

  // disable right-click menu
  if (!dev) {
    onMount(() => {
      const disableContextMenu = (event: MouseEvent) => {
        event.preventDefault();
        return false;
      };
      document.addEventListener('contextmenu', disableContextMenu);
      return () => {
        document.removeEventListener('contextmenu', disableContextMenu);
      };
    });
  }

  // follow language changes made in the main window, which reloads itself; the other windows
  // stay loaded in the background and would otherwise keep the old language until restart
  onMount(() => {
    const currentWindow = getCurrentWindow();
    if (currentWindow.label === 'main') {
      return;
    }
    // getLocale() reads the shared storage, so it already returns the new language when the
    // storage event arrives; compare with the language this page was rendered in instead
    const renderedLocale = getLocale();
    let active = true;
    let waitingForHide = false;
    const reloadWhenHidden = () => {
      if (document.visibilityState === 'hidden') {
        location.reload();
      }
    };
    const followLocale = async (event: StorageEvent) => {
      if (event.key !== localStorageKey || !event.newValue || event.newValue === renderedLocale) {
        return;
      }
      // reload a hidden window now; one on screen (a pinned screenshot, a popup reply)
      // keeps its content until it is hidden
      const visible = await currentWindow.isVisible().catch(() => false);
      if (!active) {
        return;
      }
      if (!visible) {
        location.reload();
      } else if (!waitingForHide) {
        waitingForHide = true;
        document.addEventListener('visibilitychange', reloadWhenHidden);
      }
    };
    window.addEventListener('storage', followLocale);
    return () => {
      active = false;
      window.removeEventListener('storage', followLocale);
      document.removeEventListener('visibilitychange', reloadWhenHidden);
    };
  });

  // set platform data attribute
  onMount(() => {
    const platformName = platform();
    document.documentElement.setAttribute('data-tauri-platform', platformName);
  });

  // create a style element for runtime custom themes
  onMount(() => {
    customThemeStyle = document.createElement('style');
    document.head.appendChild(customThemeStyle);
    return () => customThemeStyle?.remove();
  });
</script>

<svelte:window
  onkeydown={(event) => {
    // prevent backspace from navigating back
    if (event.key === 'Backspace') {
      // check if the target is not an input or textarea
      const target = event.target as HTMLElement;
      if (target?.tagName !== 'INPUT' && target?.tagName !== 'TEXTAREA' && !target?.isContentEditable) {
        event.preventDefault();
      }
    }
  }}
/>

{@render children()}

<!-- global alert component -->
<Alert />

<!-- global confirm component -->
<Confirm />
