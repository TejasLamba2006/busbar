<script lang="ts">
  // Swimlanes over the last hour. Only the bars inside the window are in the DOM.
  import logs from '../../api/endpoints/logs'
  import Button from '../../lib/ui/Button.svelte'
  import Card from '../../lib/ui/Card.svelte'
  import Skeleton from '../Skeleton.svelte'
  import Drawer from './Drawer.svelte'
  import RequestDetail from './RequestDetail.svelte'
  import { filterQuery, formatMs, readFilters } from './filters'
  import KeyAndDurationFilters from './KeyAndDurationFilters.svelte'
  import { allocateLanes, axisTicks, formatTick, mergeRows, visibleRows, withRunning } from './timeline'
  import { FIELD, poll } from './ui'
  import type { KeyChoice, TimelineRow } from './types'

  const PRESETS = [[60_000, '1m'], [300_000, '5m'], [900_000, '15m'], [3_600_000, '1h']] as const
  const LANE = 22
  const COLOR: Record<string, string> = { ok: 'bg-success', error: 'bg-danger', running: 'bg-info animate-pulse motion-reduce:animate-none' }

  let rows = $state.raw<TimelineRow[]>([])
  let error = $state('')
  let loaded = $state(false)
  let loading = $state(false)
  let showSkeleton = $state(false)
  let retry = $state(0)
  let span = $state(300_000)
  let follow = $state(true)
  let now = $state(Date.now())
  let pausedEnd = $state(Date.now())
  const initial = readFilters(window.location.search)
  let provider = $state(initial.provider)
  let apiKey = $state(initial.apiKey)
  let minMs = $state(initial.minMs)
  let errorsOnly = $state(initial.status === 'error')
  let apiKeys = $state.raw<KeyChoice[]>([])
  let running = $state.raw<TimelineRow[]>([])
  // Running bars grow by the server's clock, not the browser's.
  let skew = 0
  let selectedId = $state('')
  let track = $state<HTMLDivElement>()
  let drag: { x: number; end: number; moved: boolean } | null = null
  let dragged = false
  let loadedRows: TimelineRow[] = []

  const end = $derived(follow ? now : pausedEnd)
  const start = $derived(end - span)
  const all = $derived(withRunning(rows, running, now + skew))
  const providers = $derived([...new Set([...all.flatMap((r) => r.provider ?? []), ...(provider ? [provider] : [])])].sort())
  const filtered = $derived(all.filter((r) =>
    (!provider || r.provider === provider) && (!errorsOnly || r.status === 'error') && r.durationMs >= minMs))
  const selected = $derived(all.find((r) => r.id === selectedId) ?? null)
  const anyFilter = $derived(!!(provider || apiKey || minMs || errorsOnly))
  // Lanes over every filtered row, so a bar keeps its lane while the window moves.
  const layout = $derived(allocateLanes(filtered))
  const visible = $derived(visibleRows(filtered, start, end))
  const axis = $derived(axisTicks(start, end))
  const percent = (t: number) => ((t - start) / span) * 100

  $effect(() => {
    const query = filterQuery({ provider, apiKey, minMs, status: errorsOnly ? 'error' : '' })
    window.history.replaceState(window.history.state, '', `${window.location.pathname}${query}`)
  })

  function clearFilters() {
    provider = apiKey = ''
    minMs = 0
    errorsOnly = false
  }

  $effect(() => {
    void retry
    // Key and duration are filtered by the server, so a change starts the window over.
    const server = { apiKey, minMs }
    loadedRows = []
    rows = []
    running = []
    loading = true
    let firstAttempt = true
    const timer = loaded ? undefined : setTimeout(() => (showSkeleton = true), 150)
    return poll(async (signal) => {
      const latest = loadedRows.reduce((max, r) => Math.max(max, r.ts + r.durationMs), 0)
      try {
        const params = new URLSearchParams(filterQuery(server))
        params.set('sinceMs', String(Math.floor(latest ? latest - 5000 : Date.now() - 3_600_000)))
        params.set('limit', '2000')
        const data = await logs.timeline(params, signal)
        if (signal.aborted) return
        skew = data.now - Date.now()
        running = data.running
        apiKeys = data.apiKeys
        if (data.rows.length > 0) {
          loadedRows = mergeRows(loadedRows, data.rows)
          rows = loadedRows
        }
        loaded = true
        error = ''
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

  $effect(() => {
    if (!follow) return
    now = Date.now()
    const timer = setInterval(() => !document.hidden && (now = Date.now()), 500)
    return () => clearInterval(timer)
  })

  function pause(at: number) {
    pausedEnd = at
    follow = false
  }

  /** `at` (0..1 across the track) stays under the pointer while the span changes. */
  function zoom(factor: number, at = 1) {
    const next = Math.min(6 * 3_600_000, Math.max(10_000, span * factor))
    if (!follow) pausedEnd = pausedEnd - (1 - at) * span + (1 - at) * next
    span = next
  }

  function onpointerdown(event: PointerEvent) {
    if (event.button !== 0) return
    dragged = false
    drag = { x: event.clientX, end, moved: false }
  }

  function onpointermove(event: PointerEvent) {
    if (!drag || !track) return
    const dx = event.clientX - drag.x
    if (!drag.moved && Math.abs(dx) < 3) return
    if (!drag.moved) track.setPointerCapture(event.pointerId)
    drag.moved = dragged = true
    pause(drag.end - (dx / track.clientWidth) * span)
  }

  function onwheel(event: WheelEvent) {
    if (!event.ctrlKey || !track) return
    event.preventDefault()
    const box = track.getBoundingClientRect()
    zoom(event.deltaY > 0 ? 1.25 : 0.8, (event.clientX - box.left) / box.width)
  }
</script>

<div class="flex flex-col gap-3">
  <Card padding="sm">
    <div class="flex flex-wrap items-center gap-2">
      <div class="flex gap-1" role="group" aria-label="Time span">
        {#each PRESETS as [ms, label] (ms)}
          <Button size="sm" variant={span === ms && follow ? 'secondary' : 'ghost'} onclick={() => { span = ms; follow = true }}>{label}</Button>
        {/each}
      </div>
      <Button size="sm" variant="outline" icon="chevron_left" title="Earlier" onclick={() => pause(end - span / 2)}><span class="sr-only">Earlier</span></Button>
      <Button size="sm" variant="outline" icon="chevron_right" title="Later" onclick={() => pause(end + span / 2)}><span class="sr-only">Later</span></Button>
      <Button size="sm" variant="outline" icon="remove" title="Zoom out" onclick={() => zoom(1.5)}><span class="sr-only">Zoom out</span></Button>
      <Button size="sm" variant="outline" icon="add" title="Zoom in" onclick={() => zoom(1 / 1.5)}><span class="sr-only">Zoom in</span></Button>
      <Button size="sm" variant={follow ? 'primary' : 'outline'} icon={follow ? 'pause' : 'play_arrow'} onclick={() => (follow ? pause(now) : (follow = true))}>
        {follow ? 'Live' : 'Follow live'}
      </Button>
      <select class={FIELD} bind:value={provider} aria-label="Provider">
        <option value="">All providers</option>
        {#each providers as name (name)}<option value={name}>{name}</option>{/each}
      </select>
      <KeyAndDurationFilters bind:apiKey bind:minMs keys={apiKeys} />
      <label class="flex items-center gap-1 text-xs text-text-main"><input type="checkbox" bind:checked={errorsOnly} />Errors only</label>
      {#if anyFilter}<Button size="sm" variant="ghost" icon="filter_off" onclick={clearFilters}>Clear filters</Button>{/if}
      <span class="ml-auto text-xs text-text-muted">{visible.length} shown / {all.length} loaded, <span class="text-info">{running.length} running</span> · darker part of a bar is time to first byte</span>
    </div>
    {#if error}<p class="mt-2 text-xs text-danger" role="alert">Timeline fetch failed: {error} <button type="button" class="underline" disabled={loading} onclick={() => (retry += 1)}>Retry</button></p>{/if}
  </Card>

  <Card padding="none" class="overflow-hidden">
    {#if !loaded && showSkeleton}
      <div class="p-3"><Skeleton variant="lines" rows={6} /></div>
    {:else if !loaded && loading}
      <div class="min-h-24"></div>
    {/if}
    <div class="relative h-6 select-none border-b border-border-subtle bg-surface-2 text-2xs text-text-muted" aria-hidden="true">
      {#each axis.ticks as tick (tick)}
        <span class="absolute top-1 -translate-x-1/2 font-mono" style:left="{percent(tick)}%">{formatTick(tick, axis.step)}</span>
      {/each}
    </div>
    <div class="h-[calc(100vh-360px)] min-h-[240px] overflow-y-auto overflow-x-hidden">
      <!-- svelte-ignore a11y_no_static_element_interactions: drag and ctrl+wheel duplicate the pan and zoom buttons -->
      <div
        bind:this={track}
        {onpointerdown}
        {onpointermove}
        onpointerup={() => (drag = null)}
        onpointercancel={() => (drag = null)}
        {onwheel}
        class="relative min-h-full w-full cursor-grab touch-pan-y select-none overflow-hidden active:cursor-grabbing"
        style:height="{Math.max(layout.laneCount, 1) * LANE + 8}px"
      >
        {#each axis.ticks as tick (tick)}
          <div class="absolute inset-y-0 w-px bg-border-subtle" style:left="{percent(tick)}%"></div>
        {/each}
        {#each visible as row (row.id)}
          {@const label = `${row.provider ?? '?'} / ${row.model ?? '?'}, ${row.status}, ${formatMs(row.durationMs)}${row.ttftMs != null ? `, TTFB ${formatMs(row.ttftMs)}` : ''}`}
          <button
            type="button"
            class="absolute h-4 min-w-[3px] overflow-hidden rounded-[3px] text-left {COLOR[row.status] ?? 'bg-text-muted'}"
            style:left="{percent(row.ts)}%"
            style:width="{(row.durationMs / span) * 100}%"
            style:top="{(layout.lanes.get(row.id) ?? 0) * LANE + 3}px"
            title={label}
            aria-label={label}
            onclick={() => !dragged && (selectedId = row.id)}
          >
            {#if row.ttftMs}<span class="absolute inset-y-0 left-0 bg-black/30" style:width="{(row.ttftMs / row.durationMs) * 100}%"></span>{/if}
            <span class="pointer-events-none relative block truncate px-1 text-2xs font-medium leading-4 text-white">{row.model ?? row.provider}</span>
          </button>
        {/each}
        {#if !visible.length}
          <p class="pointer-events-none absolute inset-0 flex items-center justify-center text-sm text-text-muted">
            {rows.length ? 'No requests in this window.' : 'No requests yet.'}
          </p>
        {/if}
      </div>
    </div>
  </Card>
</div>

<Drawer isOpen={!!selected} onClose={() => (selectedId = '')} title="Request">
  {#if selected}
    {#if selected.detailId}
      {#key selected.detailId}<RequestDetail id={selected.detailId} />{/key}
    {:else}
      <dl class="grid grid-cols-[100px_1fr] gap-y-1 text-sm">
        {#each [
          ['Started', new Date(selected.ts).toLocaleString()],
          ['Provider', selected.provider ?? '-'],
          ['Model', selected.model ?? '-'],
          ['Connection', selected.connectionId ?? '-'],
          ['Status', selected.status],
          ['API key', selected.keyName === undefined ? 'unknown' : selected.keyName || 'no key'],
          ['Duration', formatMs(selected.durationMs)],
          ['TTFB', formatMs(selected.ttftMs)],
          ['Tokens', `in ${selected.promptTokens} / out ${selected.completionTokens}`],
        ] as [name, value] (name)}
          <dt class="text-text-muted">{name}</dt>
          <dd class="break-all font-mono text-text-main">{value}</dd>
        {/each}
      </dl>
      <p class="mt-3 text-xs text-text-muted">{selected.status === 'running' ? 'Still running.' : 'No stored payload for this request.'}</p>
    {/if}
  {/if}
</Drawer>
