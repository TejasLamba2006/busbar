<script lang="ts">
  // Port of decolua/9router src/shared/components/Button.js
  import type { Snippet } from 'svelte'

  type Variant = 'primary' | 'secondary' | 'outline' | 'ghost' | 'danger' | 'success'
  type Size = 'sm' | 'md' | 'lg'

  let {
    variant = 'primary',
    size = 'md',
    type = 'button',
    icon = '',
    iconRight = '',
    disabled = false,
    loading = false,
    fullWidth = false,
    title = '',
    class: klass = '',
    onclick,
    children
  }: {
    title?: string
    variant?: Variant
    size?: Size
    type?: 'button' | 'submit' | 'reset'
    icon?: string
    iconRight?: string
    disabled?: boolean
    loading?: boolean
    fullWidth?: boolean
    class?: string
    onclick?: (e: MouseEvent) => void
    children?: Snippet
  } = $props()
  const variants: Record<Variant, string> = {
    primary: 'bg-brand-500 text-white hover:bg-brand-600',
    secondary: 'bg-surface-2 text-text-main hover:bg-surface-3',
    outline: 'border border-border text-text-main hover:border-text-subtle hover:bg-surface-2',
    ghost: 'text-text-muted hover:bg-surface-2 hover:text-text-main',
    danger: 'bg-danger text-white hover:brightness-90',
    success: 'bg-success text-white hover:brightness-90',
  }

  const sizes: Record<Size, string> = {
    // A phone gets the thumb-sized control, a desktop the compact one.
    sm: 'h-10 px-3 text-xs sm:h-8',
    md: 'h-10 px-4 text-sm sm:h-9',
    lg: 'h-11 px-6 text-sm',
  }
</script>

<button
  {type}
  {title}
  class="inline-flex cursor-pointer items-center justify-center gap-2 whitespace-nowrap rounded-control font-semibold transition-colors duration-150 active:translate-y-px disabled:translate-y-0 disabled:cursor-not-allowed disabled:opacity-50 {variants[variant]} {sizes[size]} {fullWidth ? 'w-full' : ''} {klass}"
  disabled={disabled || loading}
  {onclick}
>
  {#if loading}
    <span class="material-symbols-outlined animate-spin text-[18px]" aria-hidden="true">progress_activity</span>
  {:else if icon}
    <span class="material-symbols-outlined text-[18px]" aria-hidden="true">{icon}</span>
  {/if}
  {@render children?.()}
  {#if iconRight && !loading}
    <span class="material-symbols-outlined text-[18px]" aria-hidden="true">{iconRight}</span>
  {/if}
</button>
