<script lang="ts">
  // The strip over the table while rows are selected. Every action works on the
  // selected rows that the current search and filter show.
  interface Props {
    count: number
    busy: boolean
    canDisable: boolean
    canEnable: boolean
    canDelete: boolean
    onAll: () => void
    onTest: () => void
    onDisable: () => void
    onEnable: () => void
    onDelete: () => void
    onClear: () => void
  }
  let { count, busy, canDisable, canEnable, canDelete, onAll, onTest, onDisable, onEnable, onDelete, onClear }: Props = $props()

  const button =
    'min-h-10 cursor-pointer rounded px-2.5 font-semibold hover:bg-on-strip/10 focus-visible:outline-2 focus-visible:outline-brand-500 disabled:cursor-not-allowed disabled:opacity-50 md:min-h-7'
</script>

<div role="toolbar" aria-label="Selected models" class="flex flex-wrap items-center gap-1 rounded bg-strip px-2 py-1 text-xs text-on-strip">
  <span role="status" class="mr-2">{count} selected</span>
  <button type="button" class="{button} md:hidden" onclick={onAll}>All</button>
  <button type="button" class={button} disabled={busy || count === 0} onclick={onTest}>Test</button>
  <button type="button" class={button} disabled={!canDisable} onclick={onDisable}>Turn off</button>
  <button type="button" class={button} disabled={!canEnable} onclick={onEnable}>Turn on</button>
  {#if canDelete}
    <button type="button" class={button} disabled={busy} onclick={onDelete}>Delete</button>
  {/if}
  <button type="button" class={button} onclick={onClear}>Clear</button>
</div>
