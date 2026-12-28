<script lang="ts">
  // One titled part of a settings page. Its rows (SettingRow) carry the labels.
  import type { Snippet } from 'svelte'

  interface Props {
    /** What the page's SectionList jumps to. */
    id: string
    title: string
    help?: string
    /** Beside the title: the switch that turns the whole section on, or its state. */
    action?: Snippet
    children?: Snippet
  }

  let { id, title, help, action, children }: Props = $props()
</script>

<section {id} tabindex="-1" aria-labelledby="{id}-title" class="min-w-0 scroll-mt-20 border-t border-border py-7 outline-none">
  <div class="flex items-start justify-between gap-6 pb-4">
    <div class="min-w-0">
      <h2 id="{id}-title" class="text-base font-semibold text-text-main">{title}</h2>
      {#if help}<p class="mt-1 max-w-prose text-sm text-text-muted">{help}</p>{/if}
    </div>
    {#if action}<div class="flex shrink-0 items-center gap-2 pt-0.5">{@render action()}</div>{/if}
  </div>
  {@render children?.()}
</section>
