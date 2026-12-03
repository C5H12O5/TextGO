<script lang="ts" module>
  /**
   * Icons of the screenshot OCR toolbar.
   */
  export type CaptureIconName =
    'grip' | 'rectangle' | 'arrow' | 'brush' | 'undo' | 'copy-image' | 'recognize' | 'copy-text' | 'warning';
</script>

<script lang="ts">
  // one 24px grid, stroke width and line style keep the set visually consistent
  const { name, class: _class }: { name: CaptureIconName; class?: string } = $props();
</script>

<svg
  class={_class}
  xmlns="http://www.w3.org/2000/svg"
  viewBox="0 0 24 24"
  fill="none"
  stroke="currentColor"
  stroke-width="1.75"
  stroke-linecap="round"
  stroke-linejoin="round"
  aria-hidden="true"
>
  {#if name === 'grip'}
    <g fill="currentColor" stroke="none">
      <circle cx="9" cy="6" r="1.5" />
      <circle cx="15" cy="6" r="1.5" />
      <circle cx="9" cy="12" r="1.5" />
      <circle cx="15" cy="12" r="1.5" />
      <circle cx="9" cy="18" r="1.5" />
      <circle cx="15" cy="18" r="1.5" />
    </g>
  {:else if name === 'rectangle'}
    <rect x="3" y="5" width="18" height="14" rx="2.5" />
  {:else if name === 'arrow'}
    <path d="M5.5 18.5 18.5 5.5" />
    <path d="M9 5.5h9.5V15" />
  {:else if name === 'brush'}
    <!-- a pencil and the freehand line it draws -->
    <path d="M16.5 3.5a2.12 2.12 0 0 1 3 3L8 18l-4 1 1-4Z" />
    <path d="m14.5 5.5 3 3" />
    <path d="M12 20.25c1.25-1.5 2.5-1.5 3.5 0s2.5 1.5 3.75 0" />
  {:else if name === 'undo'}
    <path d="M8.5 4.5 4 9l4.5 4.5" />
    <path d="M4 9h10.5a5.5 5.5 0 0 1 0 11H10" />
  {:else if name === 'copy-image' || name === 'copy-text'}
    <!-- the sheet behind marks a copy; the front card says what is copied -->
    <path d="M16 5a2 2 0 0 0-2-2H5a2 2 0 0 0-2 2v9a2 2 0 0 0 2 2" />
    <rect x="8" y="8" width="13" height="13" rx="2" />
    {#if name === 'copy-image'}
      <path d="M21 17l-3.5-3.5L10 21" />
      <circle cx="12.5" cy="12.5" r="1.6" fill="currentColor" stroke="none" />
    {:else}
      <path d="M11.5 11.5h6" />
      <path d="M14.5 11.5v6" />
    {/if}
  {:else if name === 'recognize'}
    <!-- viewfinder corners around lines of text -->
    <path d="M3 8V5.5A2.5 2.5 0 0 1 5.5 3H8" />
    <path d="M16 3h2.5A2.5 2.5 0 0 1 21 5.5V8" />
    <path d="M21 16v2.5a2.5 2.5 0 0 1-2.5 2.5H16" />
    <path d="M8 21H5.5A2.5 2.5 0 0 1 3 18.5V16" />
    <path d="M7.5 8.5h9" />
    <path d="M7.5 12h9" />
    <path d="M7.5 15.5h5" />
  {:else if name === 'warning'}
    <circle cx="12" cy="12" r="9" />
    <path d="M12 7.5V13" />
    <circle cx="12" cy="16.5" r="1.1" fill="currentColor" stroke="none" />
  {/if}
</svg>
