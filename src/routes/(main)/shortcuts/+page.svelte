<script lang="ts">
  import { alert } from '$lib/components/Alert.svelte';
  import Binder from '$lib/components/Binder.svelte';
  import Button from '$lib/components/Button.svelte';
  import BWList from '$lib/components/BWList.svelte';
  import { confirm } from '$lib/components/Confirm.svelte';
  import Icon from '$lib/components/Icon.svelte';
  import List from '$lib/components/List.svelte';
  import Recorder from '$lib/components/Recorder.svelte';
  import Shortcut from '$lib/components/Shortcut.svelte';
  import Toggle from '$lib/components/Toggle.svelte';
  import {
    DBCLICK_SHORTCUT,
    DRAG_SHORTCUT,
    OCR_EXCLUDED_ACTIONS,
    SHIFT_CLICK_SHORTCUT,
    TRIPLE_CLICK_SHORTCUT
  } from '$lib/constants';
  import { formatShortcut, isMouseShortcut, tooltip } from '$lib/helpers';
  import { KeyboardMouse, NoData } from '$lib/icons';
  import { m } from '$lib/paraglide/messages';
  import { manager } from '$lib/shortcut';
  import { blacklist, longPress, shortcuts } from '$lib/stores.svelte';
  import ArrowArcRightIcon from 'phosphor-svelte/lib/ArrowArcRightIcon';
  import ArrowCircleRightIcon from 'phosphor-svelte/lib/ArrowCircleRightIcon';
  import ArrowFatLineRightIcon from 'phosphor-svelte/lib/ArrowFatLineRightIcon';
  import ArrowFatUpIcon from 'phosphor-svelte/lib/ArrowFatUpIcon';
  import ArrowsClockwiseIcon from 'phosphor-svelte/lib/ArrowsClockwiseIcon';
  import ArrowsHorizontalIcon from 'phosphor-svelte/lib/ArrowsHorizontalIcon';
  import BrowserIcon from 'phosphor-svelte/lib/BrowserIcon';
  import CopySimpleIcon from 'phosphor-svelte/lib/CopySimpleIcon';
  import CursorClickIcon from 'phosphor-svelte/lib/CursorClickIcon';
  import GearSixIcon from 'phosphor-svelte/lib/GearSixIcon';
  import KeyboardIcon from 'phosphor-svelte/lib/KeyboardIcon';
  import MouseLeftClickIcon from 'phosphor-svelte/lib/MouseLeftClickIcon';
  import NumberThreeIcon from 'phosphor-svelte/lib/NumberThreeIcon';
  import PowerIcon from 'phosphor-svelte/lib/PowerIcon';
  import ProhibitIcon from 'phosphor-svelte/lib/ProhibitIcon';
  import ProhibitInsetIcon from 'phosphor-svelte/lib/ProhibitInsetIcon';
  import ScanIcon from 'phosphor-svelte/lib/ScanIcon';
  import SparkleIcon from 'phosphor-svelte/lib/SparkleIcon';
  import TrashIcon from 'phosphor-svelte/lib/TrashIcon';
  import WarningIcon from 'phosphor-svelte/lib/WarningIcon';
  import { onMount, tick } from 'svelte';
  import { fly } from 'svelte/transition';

  // the mode explain appears only once the pointer rests on the badge, not while passing over or clicking it
  const MODE_EXPLAIN_DELAY = 600;

  // shortcut recorder
  let recorder: Recorder;

  // rule binder
  let ruleBinder: Binder | null = $state(null);

  // rule updater
  let ruleUpdater: Binder | null = $state(null);

  // blacklist manager
  let blacklistManager: BWList;

  // open dropdown: null for closed, empty string for registration, or the shortcut to copy
  let dropdownOpen: string | null = $state(null);

  // source shortcut for the shared keyboard recorder
  let recordingSource = '';

  // whether the shared keyboard recorder registers a screenshot OCR shortcut
  let recordingOcr = false;

  /**
   * Record a new shortcut, optionally copying rules from another group.
   *
   * @param source - source shortcut to copy
   * @param ocr - whether the recorded keys start a screenshot OCR selection
   */
  function showRecorder(source = '', ocr = false) {
    recordingSource = source;
    recordingOcr = ocr;
    dropdownOpen = null;
    recorder.showModal(ocr ? m.screenshot_ocr_shortcut() : undefined);
  }

  /**
   * Toggle the shortcut picker.
   *
   * @param source - source shortcut to copy
   */
  function toggleDropdown(source = '') {
    dropdownOpen = dropdownOpen === source ? null : source;
  }

  /**
   * Format a shortcut group for titles, marking screenshot OCR shortcuts.
   *
   * @param shortcut - shortcut string
   */
  function formatGroup(shortcut: string) {
    const formatted = formatShortcut(shortcut);
    return shortcuts.current[shortcut]?.ocr ? `${m.screenshot_ocr()} ${formatted}` : formatted;
  }

  /**
   * Register new shortcut.
   *
   * @param shortcut - shortcut string to register
   * @param source - source shortcut whose rules should be copied
   * @param ocr - whether the keyboard shortcut starts a screenshot OCR selection
   */
  async function register(shortcut: string, source = '', ocr = false) {
    dropdownOpen = null;
    if (!shortcut || (source && !shortcuts.current[source])) {
      return;
    }

    // check duplicate
    if (shortcuts.current[shortcut]) {
      alert({ level: 'error', message: m.shortcut_already_registered() });
      return;
    }

    // a screenshot OCR shortcut leaves out the actions it does not offer
    const rules = (shortcuts.current[source]?.rules ?? [])
      .filter((rule) => !ocr || !OCR_EXCLUDED_ACTIONS.has(rule.action))
      .map((rule) => ({
        ...rule,
        id: crypto.randomUUID(),
        shortcut
      }));

    // register new shortcut; OCR results are shown in the toolbar by default
    shortcuts.current[shortcut] = {
      mode: isMouseShortcut(shortcut) || ocr ? 'toolbar' : 'quiet',
      rules,
      ...(ocr ? { ocr: true } : {})
    };

    try {
      // one rule is enough to register the whole shortcut group with the backend;
      // screenshot OCR works without rules, so its keys are registered right away
      if (rules.length > 0) {
        await manager.register(rules[0]);
      } else if (ocr) {
        await manager.registerKeys(shortcut);
      }
    } catch (error) {
      delete shortcuts.current[shortcut];
      alert({ level: 'error', message: String(error) });
      return;
    }

    // wait for DOM update then scroll to newly registered shortcut position
    await tick();
    const element = document.querySelector(`[data-shortcut="${shortcut}"]`);
    if (element) {
      element.scrollIntoView({ behavior: 'smooth', block: 'center' });
    }
  }

  /**
   * Compare two shortcut strings for sorting.
   *
   * @param a - first shortcut string
   * @param b - second shortcut string
   */
  function compareShortcut(a: string, b: string) {
    if (a === DRAG_SHORTCUT) return -1;
    if (b === DRAG_SHORTCUT) return 1;
    if (a === DBCLICK_SHORTCUT) return -1;
    if (b === DBCLICK_SHORTCUT) return 1;
    if (a === TRIPLE_CLICK_SHORTCUT) return -1;
    if (b === TRIPLE_CLICK_SHORTCUT) return 1;
    if (a === SHIFT_CLICK_SHORTCUT) return -1;
    if (b === SHIFT_CLICK_SHORTCUT) return 1;
    return a.localeCompare(b);
  }

  /**
   * Get shortcut hint text.
   *
   * @param shortcut - shortcut string
   */
  function shortcutHint(shortcut: string) {
    if (shortcuts.current[shortcut]?.ocr) return m.screenshot_ocr_hint();
    if (shortcut === DRAG_SHORTCUT) return m.mouse_drag_hint();
    if (shortcut === DBCLICK_SHORTCUT) return m.mouse_dbclick_hint();
    if (shortcut === TRIPLE_CLICK_SHORTCUT) return m.mouse_triple_click_hint();
    if (shortcut === SHIFT_CLICK_SHORTCUT) return m.mouse_shift_click_hint();
    return m.keyboard_shortcut_hint();
  }

  // control display delay when no data to avoid flickering
  let showNoData = $state(false);
  onMount(() => {
    setTimeout(() => {
      showNoData = true;
    }, 100);
  });
</script>

<svelte:window
  onclick={(event) => {
    // close the dropdown when clicking outside of it
    if (event.target instanceof Element && !event.target.closest('[data-shortcut-dropdown]')) {
      dropdownOpen = null;
    }
  }}
/>

{#snippet shortcutMenu(source = '')}
  <ul
    class="overlay-surface dropdown-content menu z-1 mt-1 min-w-42 gap-1 rounded-box border bg-base-100 p-1 shadow-lg"
  >
    <!-- mouse drag-select option -->
    <li class={shortcuts.current[DRAG_SHORTCUT] ? 'hidden' : ''}>
      <button class="btn px-1 btn-sm" onclick={() => register(DRAG_SHORTCUT, source)}>
        <span class="flex">
          <MouseLeftClickIcon class="size-4" />
          <ArrowsHorizontalIcon class="size-4" />
        </span>
        <span class="mx-auto tracking-wider">{m.mouse_drag()}</span>
      </button>
    </li>
    <!-- mouse double-click option -->
    <li class={shortcuts.current[DBCLICK_SHORTCUT] ? 'hidden' : ''}>
      <button class="btn px-1 btn-sm" onclick={() => register(DBCLICK_SHORTCUT, source)}>
        <span class="flex">
          <MouseLeftClickIcon class="size-4" />
          <MouseLeftClickIcon class="size-4" />
        </span>
        <span class="mx-auto tracking-wider">{m.mouse_dbclick()}</span>
      </button>
    </li>
    <!-- mouse triple-click option -->
    <li class={shortcuts.current[TRIPLE_CLICK_SHORTCUT] ? 'hidden' : ''}>
      <button class="btn px-1 btn-sm" onclick={() => register(TRIPLE_CLICK_SHORTCUT, source)}>
        <span class="flex">
          <MouseLeftClickIcon class="size-4" />
          <NumberThreeIcon class="size-4" />
        </span>
        <span class="mx-auto tracking-wider">{m.mouse_triple_click()}</span>
      </button>
    </li>
    <!-- mouse shift-click option -->
    <li class={shortcuts.current[SHIFT_CLICK_SHORTCUT] ? 'hidden' : ''}>
      <button class="btn px-1 btn-sm" onclick={() => register(SHIFT_CLICK_SHORTCUT, source)}>
        <span class="flex">
          <ArrowFatUpIcon class="size-4" />
          <MouseLeftClickIcon class="size-4" />
        </span>
        <span class="mx-auto tracking-wider">{m.mouse_shift_click()}</span>
      </button>
    </li>
    <!-- keyboard shortcut option -->
    <li>
      <button class="btn px-1 btn-sm" onclick={() => showRecorder(source)}>
        <KeyboardIcon class="mx-1.75 size-4.5" />
        <span class="mx-auto tracking-wider">{m.keyboard_keys()}</span>
      </button>
    </li>
    <!-- screenshot OCR shortcut option -->
    <li>
      <button class="btn px-1 btn-sm" onclick={() => showRecorder(source, true)}>
        <ScanIcon class="mx-1.75 size-4.5" />
        <span class="mx-auto tracking-wider">{m.screenshot_ocr()}</span>
      </button>
    </li>
  </ul>
{/snippet}

<div class="relative min-h-(--app-h) rounded-container">
  <div class="flex items-center gap-2">
    <div class="flex flex-col gap-0.5">
      <Toggle
        bind:value={longPress.current}
        icon={CursorClickIcon}
        iconClass="size-4.5"
        label={m.long_press_enabled()}
        labelClass="text-sm"
        toggleClass="toggle-xs"
      />
      <span class="text-xs opacity-50">{m.long_press_explain()}</span>
    </div>
    <button class="btn ml-auto btn-soft btn-sm" onclick={() => blacklistManager.showModal()}>
      <ProhibitIcon class="size-5 rotate-90" />
      <span class="text-sm font-normal">{m.blacklist()}</span>
    </button>
    <details class="dropdown dropdown-end text-nowrap" data-shortcut-dropdown open={dropdownOpen === ''}>
      <summary
        class="btn text-sm btn-sm btn-submit"
        onclick={(event) => {
          event.preventDefault();
          toggleDropdown();
        }}
      >
        <KeyboardMouse class="size-5" />{m.register_shortcut()}
      </summary>
      {@render shortcutMenu()}
    </details>
  </div>
  {#if showNoData && Object.keys(shortcuts.current).length === 0}
    <div class="pointer-events-none absolute inset-0 flex items-center justify-center">
      <NoData class="m-auto size-64 pl-4 opacity-10" />
    </div>
  {/if}
  {#each Object.keys(shortcuts.current).sort(compareShortcut) as shortcut (shortcut)}
    {@const mode = shortcuts.current[shortcut].mode}
    {@const rules = shortcuts.current[shortcut].rules}
    {@const disabled = shortcuts.current[shortcut].disabled}
    {@const ocr = !!shortcuts.current[shortcut].ocr}
    {@const modeExplain =
      mode === 'toolbar'
        ? ocr
          ? m.ocr_pin_mode_explain()
          : m.toolbar_mode_explain()
        : ocr
          ? m.ocr_quick_mode_explain()
          : m.quiet_mode_explain()}
    <div data-shortcut={shortcut} in:fly={{ x: -15, duration: 150 }} out:fly={{ x: 15, duration: 150 }}>
      <div class="mt-4 flex items-center border-t border-dashed pt-4 pb-2">
        <Shortcut {shortcut} class={disabled ? 'text-inactive/50' : 'text-shortcut'} />
        <!-- screenshot OCR groups switch modes like the others, shown as pin mode (toolbar) and quick mode (quiet) -->
        <button
          class="group ml-4 badge cursor-pointer bg-base-200 transition-all hover:opacity-100"
          class:opacity-50={disabled}
          class:opacity-80={!disabled}
          class:border={mode === 'toolbar'}
          class:gradient={mode === 'toolbar'}
          class:shadow-sm={mode === 'toolbar'}
          class:text-inactive={mode !== 'toolbar'}
          use:tooltip={{ content: modeExplain, followCursor: true, delay: [MODE_EXPLAIN_DELAY, 0] }}
          onclick={() => {
            // swap shortcut execution mode
            const s = shortcuts.current[shortcut];
            s.mode = s.mode === 'toolbar' ? 'quiet' : 'toolbar';
          }}
        >
          <label class="swap swap-rotate group-hover:swap-active">
            <ArrowsClockwiseIcon weight="bold" class="swap-on size-4" />
            {#if ocr}
              <ScanIcon weight="bold" class="swap-off size-4" />
            {:else}
              <ArrowCircleRightIcon weight="bold" class="swap-off size-4" />
            {/if}
          </label>
          <span class="text-sm">
            {#if ocr}
              {mode === 'toolbar' ? m.ocr_pin_mode() : m.ocr_quick_mode()}
            {:else if mode === 'toolbar'}
              {m.toolbar_mode()}
            {:else}
              {m.quiet_mode()}
            {/if}
          </span>
        </button>
        <!-- Power's visible bounds sit 4 units below center in its 256-unit SVG viewBox. -->
        <Button
          icon={disabled ? PowerIcon : ProhibitInsetIcon}
          size="sm"
          class="ml-auto {disabled ? 'text-inactive' : 'text-emphasis'}"
          iconClass={disabled ? '-translate-y-[calc(1.25rem/64)]' : 'rotate-90'}
          text={disabled ? m.enable_shortcut() : m.disable_shortcut()}
          onclick={async () => {
            try {
              await manager.setEnabled(shortcut, !!disabled);
            } catch (error) {
              console.error(`Failed to update shortcut state: ${error}`);
            }
          }}
        />
        <div
          class="dropdown dropdown-end dropdown-bottom ml-1 flex"
          class:dropdown-open={dropdownOpen === shortcut}
          data-shortcut-dropdown
        >
          <Button
            icon={CopySimpleIcon}
            size="sm"
            class={disabled ? 'text-inactive' : 'text-emphasis'}
            text={m.copy_shortcut()}
            onclick={() => toggleDropdown(shortcut)}
          />
          {#if dropdownOpen === shortcut}
            {@render shortcutMenu(shortcut)}
          {/if}
        </div>
        <!-- Trash's visible bounds sit 8 units above center in its 256-unit SVG viewBox. -->
        <Button
          icon={TrashIcon}
          size="sm"
          class="ml-1 {disabled ? 'text-inactive' : 'text-emphasis'}"
          iconClass="translate-y-[calc(1.25rem/32)]"
          text={m.delete_shortcut()}
          onclick={() => {
            const clear = () => ruleBinder?.clear(shortcut);
            // delete directly if rule is empty, otherwise need confirmation
            if (rules.length > 0) {
              confirm({
                title: m.delete_shortcut_title({ shortcut: formatGroup(shortcut) }),
                message: m.delete_confirm_message(),
                onconfirm: clear
              });
            } else {
              clear();
            }
          }}
        />
      </div>
      <List
        name={m.rule()}
        hint={shortcutHint(shortcut)}
        bind:data={shortcuts.current[shortcut].rules}
        bind:collapsed={shortcuts.current[shortcut].collapsed}
        collapsible
        oncreate={() => ruleBinder?.showModal(shortcut)}
        ondelete={(item) => ruleBinder?.unbind(item)}
      >
        {#snippet title()}
          <SparkleIcon class="mx-1 size-4 opacity-60" />
          <span class="text-sm tracking-wide opacity-60">
            {#if rules.length > 0}
              {m.rule_count({ count: rules.length })}
            {:else}
              {m.rule_empty()}
            {/if}
          </span>
        {/snippet}
        {#snippet row(item)}
          {@const { label: caseLabel, icon: caseIcon } = ruleBinder?.getCaseOption(item.case) ?? {}}
          {@const { label: actionLabel, icon: actionIcon } = ruleBinder?.getActionOption(item.action) ?? {}}
          <div class="list-col-grow grid grid-cols-12 items-center gap-4 pl-4">
            <div class="col-span-5 flex items-center gap-1.5" title={caseLabel}>
              {#if item.case === ''}
                <!-- default type -->
                <ArrowArcRightIcon class="size-5 shrink-0 opacity-30" />
                <span class="truncate opacity-30">{caseLabel}</span>
              {:else if !caseLabel}
                <!-- invalid type -->
                <WarningIcon class="size-5 shrink-0 opacity-50" />
                <span class="truncate line-through opacity-50">
                  {item.case.substring(item.case.indexOf('-') + 1)}
                </span>
              {:else}
                <!-- valid type -->
                {#if caseIcon}
                  <Icon icon={caseIcon} class="size-5 shrink-0" />
                {/if}
                <span class="truncate opacity-80">{caseLabel}</span>
              {/if}
            </div>
            <div class="col-span-1 flex items-center justify-center">
              <ArrowFatLineRightIcon class="size-5 shrink-0 opacity-15" />
            </div>
            <div class="col-span-6 flex items-center gap-1.5" title={actionLabel}>
              {#if item.action === ''}
                <!-- default action -->
                <BrowserIcon class="size-5 shrink-0 opacity-30" />
                <span class="truncate opacity-30">{actionLabel}</span>
              {:else if !actionLabel}
                <!-- invalid action -->
                <WarningIcon class="size-5 shrink-0 opacity-50" />
                <span class="truncate line-through opacity-50">
                  {item.action.substring(item.action.indexOf('-') + 1)}
                </span>
              {:else}
                <!-- valid action -->
                {#if actionIcon}
                  <Icon icon={actionIcon} class="size-5 shrink-0" />
                {/if}
                <span class="truncate opacity-80">{actionLabel}</span>
              {/if}
            </div>
          </div>
          <Button
            icon={GearSixIcon}
            iconWeight="fill"
            onclick={(event) => {
              event.stopPropagation();
              ruleUpdater?.showModal(shortcut, item.id);
            }}
          />
        {/snippet}
      </List>
    </div>
  {/each}
</div>

<Recorder bind:this={recorder} onrecord={(shortcut) => register(shortcut, recordingSource, recordingOcr)} />

<Binder bind:this={ruleBinder} />

<Binder bind:this={ruleUpdater} />

<BWList bind:this={blacklistManager} bind:list={blacklist.current} />
