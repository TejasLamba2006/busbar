<script lang="ts">
  import { untrack } from 'svelte'
  import { slide } from 'svelte/transition'
  import type { ProviderConnection } from '../../api/client'
  import Badge from '../../lib/ui/Badge.svelte'
  import Button from '../../lib/ui/Button.svelte'
  import PricingEditorModal from '../models/PricingEditorModal.svelte'
  import {
    AUTO_HIDE_LABELS,
    capabilityBadges,
    DEFAULT_AUTO_HIDE,
    getModelCapabilities,
    runModelBatch,
    type BatchResult,
    type CapabilityBadge,
    type ModelCapabilities,
  } from './modelToolsApi'

  interface Props {
    providerId: string
    connections: ProviderConnection[]
    noAuth: boolean
    /** The models listed on the page, and the ones ticked among them. */
    modelIds: string[]
    selectedIds: string[]
    /** A run hid at least one model, so the page reloads its list. */
    onHidden: () => void
  }

  let { providerId, connections, noAuth, modelIds, selectedIds, onHidden }: Props = $props()

  const BADGE_VARIANT: Record<CapabilityBadge['kind'], 'success' | 'neutral' | 'error' | 'warning'> = {
    verified: 'success',
    assumed: 'neutral',
    unsupported: 'error',
    unproven: 'warning',
  }
  const STOP_REASONS: Record<string, string> = { rate_limited: 'stopped after three rate limits in a row' }

  let accounts = $derived(
    noAuth
      ? [{ id: 'noauth', label: 'Public' }]
      : connections.filter((c) => c.isActive !== 0).map((c) => ({ id: c.id, label: c.name || c.email || c.id })),
  )
  let pickedConnection = $state('')
  let connectionId = $derived(accounts.some((a) => a.id === pickedConnection) ? pickedConnection : (accounts[0]?.id ?? ''))
  let delaySeconds = $state(5)
  let autoHide = $state<string[]>([...DEFAULT_AUTO_HIDE])
  let verify = $state(false)
  let running = $state<AbortController | null>(null)
  let progress = $state('')
  let runError = $state('')
  let results = $state<Record<string, BatchResult & { hidden: boolean }>>({})
  let capabilities = $state<Record<string, ModelCapabilities>>({})
  let showPricing = $state(false)
  let expanded = $state(false)

  let riskyHide = $derived(autoHide.some((c) => !DEFAULT_AUTO_HIDE.includes(c)))
  let delayValid = $derived(Number.isFinite(delaySeconds) && delaySeconds >= 0 && delaySeconds <= 60)
  let rows = $derived(
    [...new Set([...modelIds, ...Object.keys(results)])].map((id) => ({
      id,
      result: results[id],
      badges: capabilities[id] ? capabilityBadges(capabilities[id]) : [],
    })),
  )

  async function loadCapabilities(provider: string, connection: string) {
    if (!connection || connection === 'noauth') {
      capabilities = {}
      return
    }
    try {
      const data = await getModelCapabilities(provider, connection)
      if (provider === providerId && connection === connectionId) capabilities = data.models
    } catch (err) {
      runError = err instanceof Error ? err.message : String(err)
    }
  }

  // Switching provider drops the old run; switching account reloads its evidence.
  $effect(() => {
    void providerId
    return () => {
      untrack(() => running?.abort())
      results = {}
      progress = ''
      runError = ''
    }
  })
  $effect(() => {
    const provider = providerId
    const connection = connectionId
    untrack(() => void loadCapabilities(provider, connection))
  })

  async function run(ids: string[]) {
    if (running || !connectionId || ids.length === 0 || !delayValid) return
    const controller = new AbortController()
    running = controller
    runError = ''
    results = {}
    progress = `0 of ${ids.length}`
    let hidden = false
    try {
      await runModelBatch(
        {
          providerId,
          connectionId,
          modelIds: ids,
          cooldownMs: Math.round(delaySeconds * 1000),
          autoHideClassifications: autoHide,
          verifyCapabilities: verify,
        },
        controller.signal,
        (event) => {
          if (event.type === 'start') {
            progress = `0 of ${event.total}${event.skippedHidden ? `, ${event.skippedHidden} hidden skipped` : ''}`
          } else if (event.type === 'result') {
            results[event.result.modelId] = { ...event.result, hidden: event.hidden }
            hidden ||= event.hidden
            progress = `${event.done} of ${event.total}`
            if (event.hideFailed) runError = `Could not hide ${event.result.modelId}`
          } else if (event.type === 'wait') {
            progress = `${event.done} of ${event.total}, waiting ${Math.round(event.delayMs / 1000)} s`
          } else if (event.type === 'done') {
            const why = event.stopReason ? `, ${STOP_REASONS[event.stopReason] ?? event.stopReason}` : ''
            progress = `Finished ${event.done} of ${event.total}${why}`
          } else {
            runError = event.error
          }
        },
      )
    } catch (err) {
      if (controller.signal.aborted) progress = `Cancelled after ${Object.keys(results).length} models`
      else runError = err instanceof Error ? err.message : String(err)
    } finally {
      running = null
      if (hidden) onHidden()
      await loadCapabilities(providerId, connectionId)
    }
  }

  function toggleAutoHide(value: string) {
    autoHide = autoHide.includes(value) ? autoHide.filter((c) => c !== value) : [...autoHide, value]
  }

  const controlClass =
    'rounded-lg border border-border bg-background px-2 py-1.5 text-xs text-text-main focus:outline-none focus-visible:ring-2 focus-visible:ring-brand-500/40 disabled:opacity-50'
</script>

<section aria-labelledby="batch-test-title" class="mt-4 rounded-panel border border-border-subtle bg-surface p-4 sm:p-6">
  <h2 id="batch-test-title">
    <button
      type="button"
      class="flex w-full cursor-pointer items-center justify-between gap-3 text-left focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand-500/40"
      aria-expanded={expanded}
      aria-controls="batch-test-content"
      onclick={() => (expanded = !expanded)}
    >
      <span class="text-lg font-semibold">Batch model test</span>
      <span
        class="material-symbols-outlined text-xl text-text-muted transition-transform duration-200 ease-out {expanded ? 'rotate-180' : ''}"
        aria-hidden="true"
      >expand_more</span>
    </button>
  </h2>

  {#if expanded}
    <div id="batch-test-content" class="pt-4" transition:slide={{ duration: 200 }}>
      <div class="mb-3 flex justify-end">
        <Button size="sm" variant="secondary" icon="payments" disabled={modelIds.length === 0} onclick={() => (showPricing = true)}>Edit pricing</Button>
      </div>

      <div class="flex flex-wrap items-start gap-3 text-xs text-text-muted">
        <label class="flex flex-col gap-1">
          Connection
          <select class="{controlClass} max-w-[220px]" value={connectionId} disabled={!accounts.length || !!running} onchange={(e) => (pickedConnection = e.currentTarget.value)}>
            {#each accounts as account (account.id)}
              <option value={account.id}>{account.label}</option>
            {:else}
              <option value="">No active connection</option>
            {/each}
          </select>
        </label>
        <label class="flex flex-col gap-1">
          Delay between models (seconds)
          <input type="number" min="0" max="60" class="{controlClass} w-24" bind:value={delaySeconds} disabled={!!running} aria-invalid={!delayValid} />
        </label>
        <details class="mt-5">
          <summary class="{controlClass} cursor-pointer list-none">Auto-hide: {autoHide.length} ▾</summary>
          <fieldset class="mt-1 grid gap-x-4 gap-y-2 rounded-xl border border-border bg-surface p-3 sm:grid-cols-2" disabled={!!running}>
            <legend class="sr-only">Hide a model automatically when its test ends as</legend>
            {#each Object.entries(AUTO_HIDE_LABELS) as [value, label] (value)}
              <label class="flex items-center gap-2 text-text-main">
                <input type="checkbox" class="accent-brand-500" checked={autoHide.includes(value)} onchange={() => toggleAutoHide(value)} />
                {label}
              </label>
            {/each}
            {#if riskyHide}
              <p class="text-warning sm:col-span-2">Hidden models stay hidden until you unhide them. A temporary account or provider error can hide a working model.</p>
            {/if}
          </fieldset>
        </details>
        <label class="mt-5 flex items-center gap-2 py-1.5">
          <input type="checkbox" class="accent-brand-500" bind:checked={verify} disabled={!!running || noAuth} />
          Verify capabilities (up to 5 more requests per model)
        </label>
      </div>

      <div class="mt-3 flex flex-wrap items-center gap-2">
        <Button size="sm" variant="secondary" icon="science" disabled={!connectionId || !selectedIds.length || !!running || !delayValid} onclick={() => run(selectedIds)}>
          Test selected ({selectedIds.length})
        </Button>
        <Button size="sm" icon="playlist_play" disabled={!connectionId || !modelIds.length || !!running || !delayValid} onclick={() => run(modelIds)}>
          Test all ({modelIds.length})
        </Button>
        {#if running}
          <Button size="sm" variant="ghost" icon="stop" onclick={() => running?.abort()}>Cancel</Button>
        {/if}
        <span role="status" class="text-xs text-text-muted">{progress}</span>
      </div>
      {#if runError}
        <p role="alert" class="mt-2 text-xs text-red-500">{runError}</p>
      {/if}

      {#if rows.some((r) => r.result || r.badges.length)}
        <ul class="mt-3 flex max-h-96 flex-col divide-y divide-border-subtle overflow-y-auto custom-scrollbar" aria-label="Test results and capabilities">
          {#each rows as row (row.id)}
            <li class="flex flex-col gap-1 py-2 text-xs">
              <div class="flex flex-wrap items-center gap-2">
                <code class="min-w-0 break-all font-mono text-text-main">{row.id}</code>
                {#if row.result}
                  <Badge variant={row.result.ok ? 'success' : 'error'} size="sm" dot>
                    {row.result.ok ? 'Healthy' : (AUTO_HIDE_LABELS[row.result.classification] ?? row.result.classification)}
                  </Badge>
                  <span class="font-mono text-text-muted">{row.result.latencyMs} ms</span>
                  {#if row.result.hidden}<Badge variant="warning" size="sm">Hidden</Badge>{/if}
                {/if}
              </div>
              {#if row.result?.message}<p class="break-words text-red-500">{row.result.message}</p>{/if}
              {#if row.badges.length}
                <div class="flex flex-wrap gap-1">
                  {#each row.badges as badge (badge.capability)}
                    <span title={badge.title}><Badge variant={BADGE_VARIANT[badge.kind]} size="sm">{badge.text}</Badge></span>
                  {/each}
                </div>
              {/if}
            </li>
          {/each}
        </ul>
      {/if}
    </div>
  {/if}
</section>

<PricingEditorModal isOpen={showPricing} {providerId} {modelIds} onClose={() => (showPricing = false)} />
