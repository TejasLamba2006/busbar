<script lang="ts">
  import Button from '../../lib/ui/Button.svelte'
  import Toggle from '../../lib/ui/Toggle.svelte'
  import type { CapacityAdapterState } from './types'

  interface Props {
    capacityAdapter: CapacityAdapterState
    isSavingAdapter: boolean
    onSaveAdapter: (next: CapacityAdapterState) => void
    onOpenModelPicker: (target: 'vision' | 'audio') => void
  }

  let {
    capacityAdapter,
    isSavingAdapter,
    onSaveAdapter,
    onOpenModelPicker,
  }: Props = $props()

  type Kind = 'vision' | 'audioInput'
  const adapters = [
    { type: 'vision', target: 'vision', name: 'Vision', hint: 'images (png, jpg, webp, …)' },
    { type: 'audioInput', target: 'audio', name: 'Audio', hint: 'audio input' },
  ] as const

  const iconButton = 'inline-flex size-10 items-center justify-center rounded-lg text-text-muted hover:text-text-main disabled:opacity-30 disabled:cursor-not-allowed sm:size-6'

  function save(type: Kind, patch: Partial<CapacityAdapterState[Kind]>) {
    onSaveAdapter({ ...capacityAdapter, [type]: { ...capacityAdapter[type], ...patch } })
  }

  function moveModel(type: Kind, index: number, delta: number) {
    const models = [...capacityAdapter[type].models]
    const target = index + delta
    if (target < 0 || target >= models.length) return
    ;[models[index], models[target]] = [models[target], models[index]]
    save(type, { models })
  }
</script>

<div class="flex flex-col gap-3">
  <div class="min-w-0">
    <p class="text-sm font-medium text-text-main">Vision Adapter</p>
    <p class="text-xs text-text-muted mt-0.5">
      When a model cannot read an image or audio, the request goes to one of these instead.
    </p>
  </div>

  <div class="divide-y divide-border-subtle rounded-panel border border-border-subtle bg-surface">
    {#each adapters as a (a.type)}
      {@const adapter = capacityAdapter[a.type]}
      <div class="flex min-w-0 flex-col gap-2 p-3 sm:flex-row sm:items-center {adapter.enabled ? '' : 'opacity-50'}">
        <div class="flex min-w-0 flex-1 items-start gap-3">
          <Toggle label="{a.name} adapter" checked={adapter.enabled} disabled={isSavingAdapter} onChange={(v) => save(a.type, { enabled: v })} />
          <div class="min-w-0 flex-1">
            <p class="text-sm font-semibold text-text-main">{a.name} <span class="text-2xs font-normal text-text-muted">{a.hint}</span></p>
            {#if adapter.models.length === 0}
              <p class="text-xs text-text-muted">No models</p>
            {:else}
              <ol class="flex min-w-0 flex-wrap gap-x-3 font-mono text-xs text-text-muted">
                {#each adapter.models as model, idx (idx)}
                  <li class="inline-flex min-w-0 max-w-full flex-wrap items-center">
                    <span class="min-w-0 wrap-anywhere">{idx + 1}. {model}</span>
                    <button type="button" class={iconButton} aria-label="Move {model} up" title="Move up" disabled={isSavingAdapter || idx === 0} onclick={() => moveModel(a.type, idx, -1)}>
                      <span class="material-symbols-outlined text-[14px]" aria-hidden="true">arrow_upward</span>
                    </button>
                    <button type="button" class={iconButton} aria-label="Move {model} down" title="Move down" disabled={isSavingAdapter || idx === adapter.models.length - 1} onclick={() => moveModel(a.type, idx, 1)}>
                      <span class="material-symbols-outlined text-[14px]" aria-hidden="true">arrow_downward</span>
                    </button>
                    <button type="button" class={iconButton} aria-label="Remove {model}" title="Remove model" disabled={isSavingAdapter} onclick={() => save(a.type, { models: adapter.models.filter((_, i) => i !== idx) })}>
                      <span class="material-symbols-outlined text-[14px]" aria-hidden="true">close</span>
                    </button>
                  </li>
                {/each}
              </ol>
            {/if}
          </div>
        </div>
        <div class="flex shrink-0 items-center gap-3">
          <span class="flex items-center gap-1.5 text-xs text-text-muted">
            <Toggle label="{a.name} round robin" checked={adapter.roundRobin} disabled={!adapter.enabled || isSavingAdapter} onChange={(v) => save(a.type, { roundRobin: v })} />
            <span aria-hidden="true">Round</span>
          </span>
          <Button icon="add" variant="ghost" size="sm" onclick={() => onOpenModelPicker(a.target)} disabled={!adapter.enabled || isSavingAdapter} title="Add {a.name} model">
            Add Model
          </Button>
        </div>
      </div>
    {/each}
  </div>
</div>
