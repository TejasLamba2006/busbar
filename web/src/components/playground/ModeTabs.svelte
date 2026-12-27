<script lang="ts">
  import { MODES, type Mode } from './types'

  let { mode, onchange }: { mode: Mode; onchange: (mode: Mode) => void } = $props()

  function onkeydown(event: KeyboardEvent) {
    const step = event.key === 'ArrowRight' ? 1 : event.key === 'ArrowLeft' ? -1 : 0
    if (!step) return
    event.preventDefault()
    const next = MODES[(MODES.findIndex((m) => m.mode === mode) + step + MODES.length) % MODES.length].mode
    onchange(next)
    ;(event.currentTarget as HTMLElement).parentElement?.querySelector<HTMLElement>(`[data-mode="${next}"]`)?.focus()
  }
</script>

<div role="tablist" aria-label="Playground mode" class="flex flex-wrap gap-1 rounded-[12px] bg-surface-2 p-1">
  {#each MODES as tab (tab.mode)}
    <button
      type="button"
      role="tab"
      data-mode={tab.mode}
      aria-selected={tab.mode === mode}
      tabindex={tab.mode === mode ? 0 : -1}
      onclick={() => onchange(tab.mode)}
      {onkeydown}
      class="flex min-h-10 flex-1 cursor-pointer items-center justify-center gap-1.5 rounded-[9px] px-2.5 text-xs font-medium transition-colors sm:min-h-8 sm:flex-none {tab.mode ===
      mode
        ? 'bg-surface text-text-main shadow-sm'
        : 'text-text-muted hover:text-text-main'}"
    >
      <span class="material-symbols-outlined text-[18px]" aria-hidden="true">{tab.icon}</span>
      {tab.label}
    </button>
  {/each}
</div>
