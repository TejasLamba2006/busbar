<script lang="ts">
  // Port of decolua/9router src/shared/components/Badge.js
  import type { Snippet } from 'svelte'

  type Tone = 'default' | 'neutral' | 'primary' | 'success' | 'warning' | 'danger' | 'error' | 'info' | 'outline'

  let {
    tone,
    variant = 'default',
    size = 'md',
    dot = false,
    class: klass = '',
    children
  }: {
    tone?: Tone
    variant?: Tone
    size?: 'sm' | 'md' | 'lg'
    dot?: boolean
    class?: string
    children?: Snippet
  } = $props()

  const activeTone = $derived(tone || variant || 'default')

  const tones: Record<string, string> = {
    default: 'bg-surface-2 text-text-muted',
    neutral: 'bg-surface-2 text-text-muted',
    outline: 'text-text-muted border border-border',
    primary: 'bg-brand-100 text-primary',
    success: 'bg-emerald-100 text-success',
    warning: 'bg-amber-100 text-warning',
    danger: 'bg-red-100 text-danger',
    error: 'bg-red-100 text-danger',
    info: 'bg-blue-100 text-info',
  }

  const dotColors: Record<string, string> = {
    default: 'bg-text-muted',
    neutral: 'bg-text-muted',
    outline: 'bg-text-muted',
    primary: 'bg-brand-500',
    success: 'bg-emerald-500',
    warning: 'bg-amber-500',
    danger: 'bg-red-500',
    error: 'bg-red-500',
    info: 'bg-blue-500',
  }

  const sizeClasses: Record<string, string> = {
    sm: 'text-2xs px-1.5 py-0.5',
    md: 'text-xs px-2 py-0.5',
    lg: 'text-sm px-2.5 py-1',
  }
</script>

<span
  class="inline-flex items-center gap-1.5 whitespace-nowrap rounded-sm font-medium {sizeClasses[size] || sizeClasses.md} {tones[activeTone] || tones.default} {klass}"
>
  {#if dot}
    <span class="size-1.5 shrink-0 {dotColors[activeTone] || 'bg-current'}"></span>
  {/if}
  {@render children?.()}
</span>
