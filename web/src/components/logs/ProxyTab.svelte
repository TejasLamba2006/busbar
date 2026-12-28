<script lang="ts">
  import logs from '../../api/endpoints/logs'
  import Badge from '../../lib/ui/Badge.svelte'
  import Button from '../../lib/ui/Button.svelte'
  import Card from '../../lib/ui/Card.svelte'
  import Skeleton from '../Skeleton.svelte'
  import ConfirmModal from '../../lib/ui/ConfirmModal.svelte'
  import Modal from '../../lib/ui/Modal.svelte'
  import { copyToClipboard } from '../../lib/clipboard'
  import { notifications } from '../../lib/notifications'
  import { filterProxy, formatMs, proxySummary } from './filters'
  import { FIELD, poll } from './ui'
  import type { ProxyEntry } from './types'

  const KEPT = 1000
  const RENDERED = 300

  let entries = $state.raw<ProxyEntry[]>([])
  let loaded = $state(false)
  let error = $state('')
  let loading = $state(false)
  let showSkeleton = $state(false)
  let retry = $state(0)
  let paused = $state(false)
  let search = $state('')
  let via = $state('all')
  let status = $state<'all' | 'ok' | 'failed'>('all')
  let proxy = $state<string | null>(null)
  let selected = $state.raw<ProxyEntry | null>(null)
  let confirming = $state(false)
  let clearing = $state(false)
  // Newest first; `lastId` asks the server only for what is new.
  let held: ProxyEntry[] = []
  let lastId = 0

  const summary = $derived(proxySummary(entries))
  const filtered = $derived(filterProxy(entries, { via, status, proxy, search }))
  const visible = $derived(filtered.slice(0, RENDERED))
  const maxLatency = $derived(visible.reduce((max, e) => Math.max(max, e.latencyMs), 0))

  $effect(() => {
    void retry
    if (paused) return
    loading = true
    let firstAttempt = true
    const timer = loaded ? undefined : setTimeout(() => (showSkeleton = true), 150)
    return poll(async (signal) => {
      try {
        const data = await logs.proxyLogs(lastId, signal)
        loaded = true
        error = ''
        if (!data.logs.length) return
        lastId = data.logs[data.logs.length - 1].id
        held = [...data.logs.reverse(), ...held].slice(0, KEPT)
        entries = held
      } catch (err) {
        if (!signal.aborted) error = (err as Error).message
      } finally {
        if (firstAttempt) {
          firstAttempt = false
          loading = false
          showSkeleton = false
          if (timer !== undefined) clearTimeout(timer)
        }
      }
    }, 3000)
  })

  async function clear() {
    if (clearing) return
    clearing = true
    try {
      await logs.clearProxyLogs()
      held = []
      entries = []
      proxy = null
      confirming = false
    } catch (err) {
      notifications.error(`Failed to clear the proxy log: ${(err as Error).message}`)
    } finally {
      clearing = false
    }
  }
</script>

<div class="flex flex-col gap-3">
  <Card padding="sm">
    <div class="flex flex-wrap items-center gap-2">
      <input class="{FIELD} w-full sm:w-56" type="search" bind:value={search} placeholder="Search proxy, host, error..." aria-label="Search proxy attempts" />
      <select class={FIELD} bind:value={via} aria-label="Route">
        <option value="all">All routes</option>
        <option value="connection">connection</option>
        <option value="env">env</option>
        <option value="relay">relay</option>
      </select>
      <select class={FIELD} bind:value={status} aria-label="Status">
        <option value="all">All status</option>
        <option value="ok">OK</option>
        <option value="failed">Failed</option>
      </select>
      <Button size="sm" variant={paused ? 'primary' : 'outline'} icon={paused ? 'play_arrow' : 'pause'} onclick={() => (paused = !paused)}>{paused ? 'Resume' : 'Pause'}</Button>
      <Button size="sm" variant="outline" icon="delete" disabled={!entries.length} onclick={() => (confirming = true)}>Clear</Button>
      <span class="ml-auto text-xs text-text-muted">{paused ? 'Paused' : 'Refreshes every 3s'} · kept in memory only</span>
    </div>
    {#if error}<p class="mt-2 text-xs text-danger" role="alert">{error} <button type="button" class="underline" disabled={loading} onclick={() => (retry += 1)}>Retry</button></p>{/if}
  </Card>

  <Card padding="sm">
    <div class="flex flex-wrap items-center gap-x-6 gap-y-2">
      {#each [['Total', summary.total], ['Success', `${summary.rate}%`], ['p50', formatMs(summary.p50)], ['p95', formatMs(summary.p95)]] as [label, value] (label)}
        <div class="flex flex-col">
          <span class="text-2xs text-text-muted">{label}</span>
          <span class="font-mono text-sm font-semibold text-text-main">{value}</span>
        </div>
      {/each}
      <div class="flex flex-wrap gap-1.5 sm:ml-auto">
        {#each summary.proxies as [name, count] (name)}
          <button type="button" aria-pressed={proxy === name} title="Filter by proxy" onclick={() => (proxy = proxy === name ? null : name)}
            class="break-all rounded border px-2 py-0.5 font-mono text-2xs {proxy === name ? 'border-strip bg-strip text-on-strip' : 'border-border-subtle bg-surface-2 text-text-muted'}">
            {name} · {count}
          </button>
        {/each}
      </div>
    </div>
  </Card>

  <Card padding="none">
    <div class="overflow-x-auto">
      <table class="w-full text-left text-xs">
        <thead class="text-text-muted">
          <tr>
            {#each ['Time', 'Status', 'Proxy', 'Host', 'Via', 'Latency', 'Error'] as heading (heading)}<th class="px-3 py-2 font-medium">{heading}</th>{/each}
          </tr>
        </thead>
        <tbody>
          {#if !loaded && error}
            <tr><td colspan="7" class="px-3 py-10 text-center text-danger"><span role="alert">Failed to load proxy attempts. {error} <button type="button" class="underline" disabled={loading} onclick={() => (retry += 1)}>Retry</button></span></td></tr>
          {:else if !loaded && showSkeleton}
            <tr><td colspan="7" class="px-3 py-2"><Skeleton variant="table" rows={4} /></td></tr>
          {:else if !loaded && loading}
            <tr><td colspan="7" class="h-28"></td></tr>
          {:else}
            {#each visible as entry (entry.id)}
            <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions: the time button is the keyboard path -->
            <tr class="cursor-pointer border-t border-border-subtle hover:bg-surface-2/60" onclick={() => (selected = entry)}>
              <td class="whitespace-nowrap px-3 py-1.5">
                <button type="button" class="font-mono text-text-muted underline-offset-2 hover:underline" aria-label="Open attempt {entry.id} to {entry.host}">
                  {new Date(entry.ts).toLocaleTimeString([], { hour12: false })}
                </button>
              </td>
              <td class="px-3 py-1.5"><Badge tone={entry.ok ? 'success' : 'danger'} size="sm">{entry.status ?? 'ERR'}</Badge></td>
              <td class="px-3 py-1.5 font-mono text-text-main">{entry.proxy}</td>
              <td class="px-3 py-1.5 font-mono text-text-main">{entry.host}</td>
              <td class="px-3 py-1.5"><Badge size="sm">{entry.via}</Badge></td>
              <td class="min-w-[90px] px-3 py-1.5">
                <div class="font-mono text-text-main">{formatMs(entry.latencyMs)}</div>
                <div class="mt-0.5 h-1 rounded bg-surface-2">
                  <div class="h-1 rounded {entry.ok ? 'bg-success/70' : 'bg-danger/70'}" style:width="{maxLatency ? Math.max(2, (entry.latencyMs / maxLatency) * 100) : 0}%"></div>
                </div>
              </td>
              <td class="max-w-[260px] truncate px-3 py-1.5 text-danger" title={entry.error ?? ''}>{entry.error ?? ''}</td>
            </tr>
            {:else}
              <tr><td colspan="7" class="px-3 py-10 text-center text-text-muted">{entries.length ? 'No attempts match the filter.' : 'No proxied requests yet.'}</td></tr>
            {/each}
          {/if}
        </tbody>
      </table>
    </div>
    {#if filtered.length > RENDERED}
      <p class="border-t border-border-subtle px-3 py-1.5 text-center text-2xs text-text-muted">Showing the latest {RENDERED} of {filtered.length}; narrow the filter to see more.</p>
    {/if}
  </Card>
</div>

<Modal isOpen={!!selected} onClose={() => (selected = null)} title="Proxy attempt" size="lg">
  {#if selected}
    <dl class="grid grid-cols-[100px_1fr] gap-y-1.5 text-xs">
      {#each [
        ['Time', new Date(selected.ts).toLocaleString()],
        ['Status', selected.status ?? 'ERR'],
        ['Proxy', selected.proxy],
        ['Host', selected.host],
        ['Via', selected.via],
        ['Latency', formatMs(selected.latencyMs)],
        ['Connection', selected.connectionId ?? '-'],
        ['Error', selected.error ?? '-'],
      ] as [name, value] (name)}
        <dt class="text-text-muted">{name}</dt>
        <dd class="break-all font-mono text-text-main">{value}</dd>
      {/each}
    </dl>
    <Button size="sm" variant="outline" icon="content_copy" class="mt-3" onclick={() => copyToClipboard(JSON.stringify(selected, null, 2))}>Copy JSON</Button>
  {/if}
</Modal>

<ConfirmModal
  isOpen={confirming}
  onClose={() => (confirming = false)}
  onConfirm={clear}
  title="Clear proxy log"
  message="Delete all recorded proxy attempts? This cannot be undone."
  confirmText="Delete all"
/>
