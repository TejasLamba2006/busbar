<script lang="ts">
  import type { Snippet } from 'svelte'

  interface Props {
    label: string
    active: boolean
    menuLabel: string
    urlValue: string
    revealed: boolean
    menu: Snippet
    status?: Snippet
  }

  let { label, active, menuLabel, urlValue, revealed, menu, status }: Props = $props()

  function maskUrl(_url: string): string {
    return '•'.repeat(24)
  }
</script>

<!-- One endpoint row: its name and state, the URL, then its menu. Show, hide and
     copy live in the menu, so the address keeps the width on a phone. A row
     with no URL yet renders its status snippet in the same slot. -->
<div
  class="grid grid-cols-[minmax(0,1fr)_auto] items-center gap-x-4 border-t border-border-subtle py-2 sm:min-h-13 sm:grid-cols-[8rem_minmax(0,1fr)_auto]"
>
  <span class="flex items-center gap-2 text-sm font-medium {active ? 'text-text-main' : 'text-text-muted'}">
    <span class="size-2 shrink-0 {active ? 'bg-success' : 'border border-text-subtle'}"></span>
    {label}
    <span class="sr-only">{active ? 'reachable' : 'not reachable'}</span>
  </span>
  <div class="order-last col-span-2 min-w-0 sm:order-none sm:col-span-1">
    {#if urlValue}
      <input
        type="text"
        value={revealed ? `${urlValue}/v1` : maskUrl(`${urlValue}/v1`)}
        readonly
        aria-label="{menuLabel} URL"
        class="h-9 w-full min-w-0 border-0 bg-transparent font-mono text-sm text-text-main"
      />
    {:else}
      <div class="flex min-h-9 items-center gap-2 text-sm text-text-muted">
        {@render status?.()}
      </div>
    {/if}
  </div>
  {@render menu()}
</div>
