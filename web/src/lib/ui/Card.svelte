<script lang="ts">
  // Port of decolua/9router src/shared/components/Card.js
  import type { Snippet } from 'svelte'

  let {
    title,
    subtitle,
    icon,
    action,
    padding = 'md',
    hover = false,
    elev = false,
    stackAction = false,
    id,
    class: klass = '',
    children
  }: {
    title?: string
    subtitle?: string
    icon?: Snippet
    action?: Snippet
    padding?: 'none' | 'xs' | 'sm' | 'md' | 'lg'
    hover?: boolean
    elev?: boolean
    /** Puts a wide action under the title on a phone. */
    stackAction?: boolean
    id?: string
    class?: string
    children?: Snippet
  } = $props()

  const paddings = {
    none: '',
    xs: 'p-3',
    sm: 'p-4',
    md: 'p-4 sm:p-6',
    lg: 'p-8',
  }
</script>

<div
  {id}
  class="rounded-panel border border-border-subtle bg-surface {elev ? 'shadow-[var(--shadow-elev)]' : ''} {hover
    ? 'cursor-pointer transition-colors hover:border-text-subtle'
    : ''} {paddings[padding]} {klass}"
>
  {#if title || action}
    <div class="mb-4 flex items-start justify-between gap-4 {stackAction ? 'flex-col sm:flex-row' : ''}">
      <div class="flex min-w-0 items-start gap-2.5">
        {#if icon}
          <span class="mt-0.5 shrink-0 text-text-muted">{@render icon()}</span>
        {/if}
        <div class="min-w-0">
          {#if title}
            <h3 class="font-semibold text-text-main">{title}</h3>
          {/if}
          {#if subtitle}
            <p class="text-sm text-text-muted">{subtitle}</p>
          {/if}
        </div>
      </div>
      {#if action}
        <div class="shrink-0">{@render action()}</div>
      {/if}
    </div>
  {/if}
  {@render children?.()}
</div>
