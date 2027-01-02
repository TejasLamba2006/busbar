<script lang="ts">
  // One Filter button with the capability and status checkboxes behind it.
  import { pushEscapeHandler } from '../../lib/ui/escapeStack'
  import Button from '../../lib/ui/Button.svelte'
  import { EMPTY_MODEL_LIST_FILTER, type ModelListFilter } from './modelListFilter'

  type Cap = keyof ModelListFilter['caps']
  type Status = keyof ModelListFilter['status']

  interface Props {
    filter: ModelListFilter
    onChange: (next: ModelListFilter) => void
    /** A capability no row has is not offered: ticking it would empty the list. */
    availableCaps: Record<Cap, boolean>
    shown: number
  }
  let { filter, onChange, availableCaps, shown }: Props = $props()

  const CAPS: Array<[Cap, string]> = [
    ['thinking', 'Thinking'],
    ['vision', 'Images'],
    ['free', 'Free tier'],
    ['jailbreak', 'Uncensored'],
    ['search', 'Web search'],
  ]
  const STATUSES: Array<[Status, string]> = [
    ['available', 'Available'],
    ['disabled', 'Off'],
    ['error', 'Failed'],
    ['untested', 'Not tested'],
    ['unavailable', 'Unavailable'],
    ['deprecated', 'Retired'],
  ]

  let open = $state(false)
  let root: HTMLDivElement | undefined = $state()
  let trigger: HTMLButtonElement | undefined = $state()
  let active = $derived(Object.values(filter.caps).filter(Boolean).length + Object.values(filter.status).filter(Boolean).length)

  function close() {
    open = false
    trigger?.focus()
  }

  $effect(() => {
    if (!open) return
    const outside = (e: MouseEvent) => {
      if (!root?.contains(e.target as Node)) open = false
    }
    document.addEventListener('click', outside)
    const stopEscape = pushEscapeHandler(close)
    return () => {
      document.removeEventListener('click', outside)
      stopEscape()
    }
  })
</script>

<div class="relative shrink-0" bind:this={root}>
  <button
    bind:this={trigger}
    type="button"
    aria-expanded={open}
    aria-haspopup="dialog"
    aria-label={active ? `Filter, ${active} on` : 'Filter'}
    onclick={() => (open = !open)}
    class="inline-flex h-10 min-w-10 cursor-pointer items-center justify-center gap-1.5 rounded-control border border-field px-2.5 text-xs font-medium focus-visible:outline-2 focus-visible:outline-brand-500 md:h-8 {active ? 'bg-surface-2' : 'bg-surface'} text-text-main"
  >
    <span class="material-symbols-outlined text-[18px]" aria-hidden="true">filter_list</span>
    <span class="hidden md:inline">Filter{active ? `, ${active}` : ''}</span>
  </button>
  {#if open}
    <div role="dialog" aria-label="Filter models" class="absolute right-0 top-full z-40 mt-1 w-[min(20rem,calc(100vw-3rem))] rounded-panel border border-border bg-surface p-3 text-xs shadow-[var(--shadow-elev)]">
      <fieldset>
        <legend class="mb-1 text-text-muted">Can use</legend>
        <div class="flex flex-wrap gap-x-4">
          {#each CAPS.filter(([key]) => availableCaps[key]) as [key, label] (key)}
            <label class="flex min-h-10 cursor-pointer items-center gap-1.5 md:min-h-7">
              <input type="checkbox" class="accent-brand-500" checked={filter.caps[key]} onchange={() => onChange({ ...filter, caps: { ...filter.caps, [key]: !filter.caps[key] } })} />
              {label}
            </label>
          {/each}
        </div>
      </fieldset>
      <fieldset class="mt-2">
        <legend class="mb-1 text-text-muted">Status</legend>
        <div class="flex flex-wrap gap-x-4">
          {#each STATUSES as [key, label] (key)}
            <label class="flex min-h-10 cursor-pointer items-center gap-1.5 md:min-h-7">
              <input type="checkbox" class="accent-brand-500" checked={filter.status[key]} onchange={() => onChange({ ...filter, status: { ...filter.status, [key]: !filter.status[key] } })} />
              {label}
            </label>
          {/each}
        </div>
      </fieldset>
      <div class="mt-3 flex items-center justify-between border-t border-border-subtle pt-3">
        <Button size="sm" variant="ghost" onclick={() => onChange({ ...filter, caps: { ...EMPTY_MODEL_LIST_FILTER.caps }, status: { ...EMPTY_MODEL_LIST_FILTER.status } })}>Clear</Button>
        <Button size="sm" variant="secondary" onclick={close}>Show {shown} model{shown === 1 ? '' : 's'}</Button>
      </div>
    </div>
  {/if}
</div>
