<script lang="ts">
  import logs from '../../api/endpoints/logs'
  import Badge from '../../lib/ui/Badge.svelte'
  import Button from '../../lib/ui/Button.svelte'
  import Card from '../../lib/ui/Card.svelte'
  import Skeleton from '../Skeleton.svelte'
  import ConfirmModal from '../../lib/ui/ConfirmModal.svelte'
  import Toggle from '../../lib/ui/Toggle.svelte'
  import { costIn } from '../../lib/currency.svelte'
  import { notifications } from '../../lib/notifications'
  import Drawer from './Drawer.svelte'
  import RequestDetail from './RequestDetail.svelte'
  import { filterQuery, formatMs, highlightParts, readFilters, relTime, slowness } from './filters'
  import KeyAndDurationFilters from './KeyAndDurationFilters.svelte'
  import { FIELD, goTo, poll } from './ui'
  import type { KeyChoice, RequestLogItem, RequestLogSettings } from './types'

  const PAGE_SIZE = 50

  let items = $state.raw<RequestLogItem[]>([])
  let pagination = $state({ page: 1, totalPages: 1, totalItems: 0 })
  let settings = $state.raw<RequestLogSettings | null>(null)
  let providers = $state.raw<string[]>([])
  let apiKeys = $state.raw<KeyChoice[]>([])
  let loaded = $state(false)
  let loading = $state(false)
  let showSkeleton = $state(false)
  let error = $state('')
  let page = $state(1)
  const initial = readFilters(window.location.search)
  let search = $state(initial.q)
  let query = $state(initial.q.trim())
  let provider = $state(initial.provider)
  let status = $state(initial.status)
  let apiKey = $state(initial.apiKey)
  let minMs = $state(initial.minMs)
  let sort = $state(initial.sort)
  let openId = $state('')
  let confirming = $state(false)
  let busy = $state(false)
  let reload = $state(0)
  let requestGeneration = 0
  const filters = $derived({ q: query, provider, status, apiKey, minMs, sort })
  const providerChoices = $derived(!provider || providers.includes(provider) ? providers : [...providers, provider])
  const filtered = $derived(!!(search || provider || status || apiKey || minMs || sort))
  const timelineHref = $derived(`/dashboard/console-log/timeline${filterQuery({ provider, status, apiKey, minMs })}`)
  const BAR = { danger: 'bg-danger', warning: 'bg-warning' }
  const TONE = { danger: 'font-semibold text-danger', warning: 'font-semibold text-warning' }
  const maxDuration = $derived(items.reduce((max, item) => Math.max(max, item.durationMs), 0))

  $effect(() => {
    const value = search.trim()
    const timer = setTimeout(() => {
      if (value !== query) {
        query = value
        page = 1
      }
    }, 300)
    return () => clearTimeout(timer)
  })

  $effect(() => {
    window.history.replaceState(window.history.state, '', `${window.location.pathname}${filterQuery(filters)}`)
  })

  function clearFilters() {
    search = query = provider = status = apiKey = sort = ''
    minMs = 0
    page = 1
  }

  $effect(() => {
    void reload
    const params = new URLSearchParams(filterQuery(filters))
    params.set('page', String(page))
    params.set('pageSize', String(PAGE_SIZE))
    const mine = ++requestGeneration
    loading = true
    let firstAttempt = true
    const timer = loaded ? undefined : setTimeout(() => (showSkeleton = true), 150)
    return poll(async (signal) => {
      try {
        const data = await logs.requestLog(params, signal)
        if (mine !== requestGeneration) return
        items = data.items
        pagination = data.pagination
        settings = data.observability
        providers = data.providers
        apiKeys = data.apiKeys
        loaded = true
        error = ''
      } catch (err) {
        if (!signal.aborted && mine === requestGeneration) error = (err as Error).message
      }
      if (firstAttempt) {
        firstAttempt = false
        loading = false
        showSkeleton = false
        if (timer !== undefined) clearTimeout(timer)
      }
    }, 5000)
  })

  async function save(update: Partial<RequestLogSettings>) {
    busy = true
    try {
      settings = await logs.setRequestLog(update)
    } catch (err) {
      notifications.error(`Failed to save logging settings: ${(err as Error).message}`)
      reload++ // put the controls back on what the server holds
    } finally {
      busy = false
    }
  }

  async function clearAll() {
    busy = true
    try {
      await logs.clearRequestLog()
      confirming = false
      page = 1
      reload++
    } catch (err) {
      notifications.error(`Failed to clear the request log: ${(err as Error).message}`)
    } finally {
      busy = false
    }
  }
</script>

<div class="flex flex-col gap-3">
  {#if settings}
    <Card padding="sm">
      <div class="flex flex-wrap items-center gap-x-4 gap-y-2 text-xs text-text-muted">
        <div class="flex items-center gap-2">
          <Toggle checked={settings.enabled} label="Store prompts and replies" disabled={busy || settings.lockedByEnv} onChange={(enabled) => save({ enabled })} />
          <span class="text-sm font-medium text-text-main">Store prompts and replies</span>
        </div>
        <label class="flex items-center gap-1">
          Max records
          <input class="{FIELD} w-20" type="number" min="50" max="5000" step="50" value={settings.maxRecords} disabled={busy}
            onchange={(e) => save({ maxRecords: Number(e.currentTarget.value) })} />
        </label>
        <label class="flex items-center gap-1">
          Max KB per payload
          <input class="{FIELD} w-20" type="number" min="4" max="1024" step="4" value={settings.maxJsonKB || ''} placeholder="uncut" disabled={busy}
            onchange={(e) => e.currentTarget.value && save({ maxJsonKB: Number(e.currentTarget.value) })} />
        </label>
        <span>{settings.total} stored</span>
        {#if settings.lockedByEnv}<span class="text-warning">The switch is set by ENABLE_REQUEST_LOGS.</span>{/if}
        <Button size="sm" variant="outline" icon="delete" class="sm:ml-auto" disabled={busy || !settings.total} onclick={() => (confirming = true)}>Clear all</Button>
      </div>
      <p class="mt-2 text-xs text-text-muted">
        When on, this server keeps the messages and replies of every request, client accounts included, with pasted credentials masked.
      </p>
    </Card>
  {/if}

  <Card padding="sm">
    <div class="flex flex-wrap items-center gap-2">
      <input class="{FIELD} w-full sm:w-56" type="search" bind:value={search} placeholder="Search messages, model, key..." aria-label="Search requests" />
      <select class={FIELD} bind:value={provider} onchange={() => (page = 1)} aria-label="Provider">
        <option value="">All providers</option>
        {#each providerChoices as name (name)}<option value={name}>{name}</option>{/each}
      </select>
      <KeyAndDurationFilters bind:apiKey bind:minMs keys={apiKeys} onchange={() => (page = 1)} />
      <select class={FIELD} bind:value={sort} onchange={() => (page = 1)} aria-label="Sort">
        <option value="">Newest first</option>
        <option value="slowest">Slowest first</option>
      </select>
      <select class={FIELD} bind:value={status} onchange={() => (page = 1)} aria-label="Status">
        <option value="">All status</option>
        <option value="success">Success</option>
        <option value="error">Error</option>
      </select>
      <Button size="sm" variant="outline" icon="refresh" loading={loading && loaded} disabled={loading} onclick={() => reload++}>Refresh</Button>
      {#if filtered}<Button size="sm" variant="ghost" icon="filter_off" onclick={clearFilters}>Clear filters</Button>{/if}
      <a
        class="inline-flex h-10 items-center rounded-[8px] px-2 text-xs font-medium text-text-main underline underline-offset-2 sm:h-7"
        href={timelineHref}
        onclick={(e) => goTo(e, timelineHref)}
        title="Live chart of requests with the same key, provider, duration and error filters"
      >Open live timeline chart</a>
      <div class="ml-auto flex items-center gap-2 text-xs text-text-muted">
        <Button size="sm" variant="ghost" icon="chevron_left" title="Previous page" disabled={page <= 1} onclick={() => page--}><span class="sr-only">Previous page</span></Button>
        <span>page {pagination.page} of {pagination.totalPages || 1}, {pagination.totalItems} requests</span>
        <Button size="sm" variant="ghost" icon="chevron_right" title="Next page" disabled={page >= pagination.totalPages} onclick={() => page++}><span class="sr-only">Next page</span></Button>
      </div>
    </div>
    {#if apiKey}<p class="mt-2 text-xs text-text-muted">Requests stored before the caller was recorded show "unknown key" and match no key choice.</p>{/if}
    {#if error}<p class="mt-2 text-xs text-danger" role="alert">{error} <button type="button" class="underline" disabled={loading} onclick={() => reload++}>Retry</button></p>{/if}
  </Card>

  <Card padding="none">
    <div class="overflow-x-auto">
      <table class="w-full text-xs">
        <thead>
          <tr class="text-left text-text-muted">
            {#each ['Time', 'Status', 'Provider / Model', 'Tokens (in / out)', 'Cost', 'Duration', 'Preview'] as heading (heading)}
              <th class="px-3 py-2 font-medium">{heading}</th>
            {/each}
          </tr>
        </thead>
        <tbody>
          {#if !items.length && error}
            <tr><td colspan="7" class="px-3 py-10 text-center text-danger"><span role="alert">Failed to load requests. {error} <button type="button" class="underline" disabled={loading} onclick={() => reload++}>Retry</button></span></td></tr>
          {:else if !items.length && !loaded && showSkeleton}
            <tr><td colspan="7" class="p-3"><Skeleton variant="table" rows={5} /></td></tr>
          {:else if !items.length && !loaded && loading}
            <tr><td colspan="7" class="h-28"></td></tr>
          {:else if items.length > 0}
            {#each items as item (item.id)}
            <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions: the time button is the keyboard path -->
            <tr class="cursor-pointer border-t border-border-subtle hover:bg-surface-2/60" onclick={() => (openId = item.id)}>
              <td class="whitespace-nowrap px-3 py-1.5">
                <button type="button" class="block text-left font-mono text-text-main underline-offset-2 hover:underline" aria-label="Open request {item.model} from {new Date(item.ts).toLocaleTimeString()}">
                  {new Date(item.ts).toLocaleTimeString([], { hour12: false })}
                </button>
                <span class="text-2xs text-text-muted">{relTime(item.ts)}</span>
              </td>
              <td class="px-3 py-1.5"><Badge tone={item.status === 'success' ? 'success' : 'danger'} size="sm">{item.status || '?'}</Badge></td>
              <td class="px-3 py-1.5">
                <div class="font-mono text-text-main">{item.model}</div>
                <div class="text-2xs text-text-muted">{item.provider}</div>
                <div class="text-2xs text-text-muted">
                  {item.keyName === null ? 'unknown key' : item.keyName ? `key: ${item.keyName}` : 'no key'}
                </div>
              </td>
              <td class="whitespace-nowrap px-3 py-1.5 font-mono text-text-main">
                {item.promptTokens.toLocaleString()} / {item.completionTokens.toLocaleString()}
                {#if item.cachedTokens > 0}<div class="text-2xs text-text-muted">{item.cachedTokens.toLocaleString()} cached</div>{/if}
              </td>
              <td class="whitespace-nowrap px-3 py-1.5 font-mono text-text-main">{item.unpriced ? 'No price' : costIn(item.cost, 6)}</td>
              <td class="min-w-[110px] px-3 py-1.5">
                <div class="whitespace-nowrap font-mono text-text-main">
                  <span class={TONE[slowness(item.durationMs) as keyof typeof TONE] ?? ''}>{formatMs(item.durationMs)}</span>
                  {#if item.ttftMs != null}<span class="ml-1 text-2xs text-text-muted">TTFB {formatMs(item.ttftMs)}</span>{/if}
                </div>
                <div class="mt-0.5 h-1 rounded bg-surface-2">
                  <div class="h-1 rounded {item.status !== 'success' ? 'bg-danger/70' : (BAR[slowness(item.durationMs) as keyof typeof BAR] ?? 'bg-success/70')}" style:width="{maxDuration ? Math.max(2, (item.durationMs / maxDuration) * 100) : 0}%"></div>
                </div>
              </td>
              <td class="max-w-[280px] truncate px-3 py-1.5 text-text-muted" title={item.snippet || item.preview}>
                {#if !item.hasPayload}
                  No payload stored
                {:else}
                  {#each highlightParts(item.snippet || item.preview, query) as part, i (i)}{#if part.hit}<mark class="rounded-sm bg-warning/30 text-text-main">{part.text}</mark>{:else}{part.text}{/if}{/each}
                {/if}
              </td>
            </tr>
            {/each}
          {:else}
            <tr><td colspan="7" class="px-3 py-10 text-center text-text-muted">{filtered ? 'No requests match these filters.' : 'No requests logged.'}</td></tr>
          {/if}
        </tbody>
      </table>
    </div>
  </Card>
</div>

<Drawer isOpen={!!openId} onClose={() => (openId = '')} title="Request">
  {#key openId}<RequestDetail id={openId} maxJsonKB={settings?.maxJsonKB} />{/key}
</Drawer>

<ConfirmModal
  isOpen={confirming}
  onClose={() => (confirming = false)}
  onConfirm={clearAll}
  title="Clear request log"
  message="Delete all stored requests and their payloads? This cannot be undone."
  confirmText="Delete all"
  loading={busy}
/>
