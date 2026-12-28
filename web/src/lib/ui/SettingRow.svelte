<script lang="ts">
  // One setting: its name and what it does on the left, the control on the right.
  import type { Snippet } from 'svelte'

  interface Props {
    label: string
    /** Id of the control, so the name is its label. A switch names itself. */
    for?: string
    help?: string | Snippet
    /** `switch` keeps the control beside the name on a phone, `block` puts it underneath at every width. */
    layout?: 'field' | 'switch' | 'block'
    children?: Snippet
  }

  let { label, for: control, help, layout = 'field', children }: Props = $props()

  const LAYOUTS = {
    field: 'grid gap-x-10 gap-y-2 md:grid-cols-[minmax(0,1fr)_minmax(0,20rem)] md:items-start',
    switch: 'flex items-start justify-between gap-x-10',
    block: 'grid gap-y-3',
  }
</script>

<div class="border-t border-border-subtle py-4 {LAYOUTS[layout]}">
  <div class="min-w-0">
    {#if control}
      <label for={control} class="text-sm font-medium text-text-main">{label}</label>
    {:else}
      <p class="text-sm font-medium text-text-main">{label}</p>
    {/if}
    {#if help}
      <p class="mt-0.5 max-w-prose text-xs text-text-muted">
        {#if typeof help === 'string'}{help}{:else}{@render help()}{/if}
      </p>
    {/if}
  </div>
  <div class="min-w-0 {layout === 'switch' ? 'shrink-0 pt-0.5' : ''}">{@render children?.()}</div>
</div>
