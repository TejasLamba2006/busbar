<script lang="ts">
  import { untrack } from 'svelte'
  import Badge from '../../lib/ui/Badge.svelte'
  import Button from '../../lib/ui/Button.svelte'
  import Modal from '../../lib/ui/Modal.svelte'
  import {
    getModelPrices,
    PRICE_FIELDS,
    resetModelPrice,
    saveModelPrices,
    type PriceField,
    type Rates,
    type ResolvedPrice,
  } from '../connections/modelToolsApi'

  interface Props {
    isOpen: boolean
    providerId: string
    modelIds: string[]
    onClose: () => void
  }

  let { isOpen, providerId, modelIds, onClose }: Props = $props()

  const SHOWN = 50
  const FIELD_LABELS: Record<PriceField, string> = {
    input: 'Input',
    output: 'Output',
    cached: 'Cached',
    reasoning: 'Reasoning',
    cache_creation: 'Cache write',
  }

  let prices = $state<Record<string, ResolvedPrice | null>>({})
  let edits = $state<Record<string, Rates>>({})
  let query = $state('')
  let loading = $state(false)
  let saving = $state(false)
  let error = $state('')

  let matching = $derived(modelIds.filter((id) => id.toLowerCase().includes(query.trim().toLowerCase())))
  let dirty = $derived(Object.values(edits).some((rates) => Object.keys(rates).length > 0))

  async function load() {
    loading = true
    error = ''
    try {
      prices = await getModelPrices(providerId, modelIds)
    } catch (err) {
      error = err instanceof Error ? err.message : String(err)
    } finally {
      loading = false
    }
  }

  $effect(() => {
    if (!isOpen) return
    untrack(() => {
      edits = {}
      query = ''
      void load()
    })
  })

  function edit(model: string, field: PriceField, input: HTMLInputElement) {
    edits[model] ??= {}
    const rates = edits[model]
    if (input.value === '' || Number(input.value) < 0) delete rates[field]
    else rates[field] = Number(input.value)
  }

  async function save() {
    // A model with no price underneath needs both, or the gateway ignores what is stored.
    const partial = Object.entries(edits).find(
      ([model, rates]) => !prices[model] && Object.keys(rates).length && (rates.input === undefined || rates.output === undefined),
    )
    if (partial) {
      error = `${partial[0]} has no built-in price: enter both Input and Output.`
      return
    }
    saving = true
    error = ''
    try {
      await saveModelPrices(providerId, $state.snapshot(edits))
      edits = {}
      await load()
    } catch (err) {
      error = err instanceof Error ? err.message : String(err)
    } finally {
      saving = false
    }
  }

  async function reset(model: string) {
    error = ''
    try {
      await resetModelPrice(providerId, model)
      delete edits[model]
      await load()
    } catch (err) {
      error = err instanceof Error ? err.message : String(err)
    }
  }
</script>

<Modal {isOpen} {onClose} title="Model pricing" icon="payments" size="full">
  <p class="mb-3 text-xs text-text-muted">US dollars per million tokens. A price you save overrides the built-in one for this provider.</p>
  <label class="mb-3 block">
    <span class="sr-only">Search models</span>
    <input type="search" bind:value={query} placeholder="Search models..." class="w-full rounded-lg border border-border bg-background px-3 py-1.5 text-sm text-text-main focus:outline-none focus-visible:ring-2 focus-visible:ring-brand-500/40" />
  </label>
  {#if error}<p role="alert" class="mb-3 text-xs text-red-500">{error}</p>{/if}
  {#if loading && Object.keys(prices).length === 0}
    <p role="status" class="text-sm text-text-muted">Loading prices…</p>
  {:else}
    <ul class="flex flex-col gap-3">
      {#each matching.slice(0, SHOWN) as model (model)}
        {@const price = prices[model]}
        <li class="rounded-lg border border-border-subtle p-3">
          <div class="mb-2 flex flex-wrap items-center gap-2">
            <code class="min-w-0 break-all font-mono text-xs text-text-main">{model}</code>
            <Badge variant={price?.source === 'manual' ? 'primary' : 'neutral'} size="sm">
              {price ? (price.source === 'models.dev-provider' ? 'models.dev' : price.source) : 'no price'}
            </Badge>
            {#if price?.source === 'manual'}
              <button type="button" class="ml-auto rounded text-xs text-brand-500 hover:underline focus-visible:ring-2 focus-visible:ring-brand-500/40" onclick={() => reset(model)} aria-label="Reset price of {model}">Reset</button>
            {/if}
          </div>
          <div class="grid grid-cols-2 gap-2 sm:grid-cols-5">
            {#each PRICE_FIELDS as field (field)}
              <label class="flex flex-col gap-1 text-[11px] text-text-muted">
                {FIELD_LABELS[field]}
                <input
                  type="number"
                  min="0"
                  step="any"
                  placeholder="—"
                  value={edits[model]?.[field] ?? price?.rates[field] ?? ''}
                  oninput={(e) => edit(model, field, e.currentTarget)}
                  class="w-full rounded-lg border border-border bg-background px-2 py-1 text-right text-xs text-text-main focus:outline-none focus-visible:ring-2 focus-visible:ring-brand-500/40"
                />
              </label>
            {/each}
          </div>
        </li>
      {:else}
        <li class="text-sm text-text-muted">No models match.</li>
      {/each}
    </ul>
    {#if matching.length > SHOWN}
      <p class="mt-3 text-xs text-text-muted">Showing {SHOWN} of {matching.length}. Search to narrow the list.</p>
    {/if}
  {/if}
  {#snippet footer()}
    <Button variant="secondary" size="sm" onclick={onClose}>Close</Button>
    <Button size="sm" loading={saving} disabled={!dirty} onclick={save}>Save changes</Button>
  {/snippet}
</Modal>
