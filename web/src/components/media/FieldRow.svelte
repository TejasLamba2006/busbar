<script lang="ts">
  // One labelled row of a speech card: name on the left, control on the right.
  import type { Snippet } from 'svelte'

  let {
    label,
    id,
    help = '',
    error = '',
    children,
  }: {
    label: string
    /** The control's id. Without it the row only shows a value. */
    id?: string
    help?: string
    error?: string
    children: Snippet
  } = $props()
</script>

<div class="flex min-w-0 flex-col gap-1.5 sm:flex-row sm:gap-4">
  {#if id}
    <label for={id} class="text-xs font-medium text-text-muted sm:w-32 sm:shrink-0 sm:pt-2">{label}</label>
  {:else}
    <span class="text-xs font-medium text-text-muted sm:w-32 sm:shrink-0 sm:pt-2">{label}</span>
  {/if}
  <div class="min-w-0 flex-1">
    {@render children()}
    {#if error}
      <p id={id ? `${id}-note` : undefined} class="mt-1 text-xs text-danger">{error}</p>
    {:else if help}
      <p id={id ? `${id}-note` : undefined} class="mt-1 text-xs text-text-muted">{help}</p>
    {/if}
  </div>
</div>
