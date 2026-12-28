<script lang="ts">
  import logs from '../../api/endpoints/logs'
  import Button from '../../lib/ui/Button.svelte'
  import Card from '../../lib/ui/Card.svelte'
  import Skeleton from '../Skeleton.svelte'
  import ConfirmModal from '../../lib/ui/ConfirmModal.svelte'
  import { notifications } from '../../lib/notifications'
  import { groupByDay, relTime, searchActivity } from './filters'
  import { FIELD, poll } from './ui'
  import type { ActivityEvent } from './types'

  const FILTERS = [
    ['', 'All'], ['key', 'Keys'], ['provider', 'Providers'], ['combo', 'Combos'], ['settings', 'Settings'],
    ['proxy-pool', 'Proxy pools'], ['auth', 'Auth'], ['account', 'Cooldowns'], ['request', 'Errors'],
  ]

  let events = $state.raw<ActivityEvent[]>([])
  let hasMore = $state(false)
  let type = $state('')
  let search = $state('')
  let loading = $state(false)
  let loaded = $state(false)
  let showSkeleton = $state(false)
  let error = $state('')
  let confirming = $state(false)
  let busy = $state(false)
  let reload = $state(0)
  // The loaded pages, and the filter run that owns them: a late answer for an old filter is dropped.
  let held: ActivityEvent[] = []
  let generation = 0
  const RENDERED = 300
  let windowStart = $state(0)
  let heldType = ''

  const shown = $derived(searchActivity(events, search))
  const rendered = $derived(shown.slice(windowStart, windowStart + RENDERED))
  const days = $derived(groupByDay(rendered))

  $effect(() => {
    void search
    windowStart = 0
  })

  /** Merged by id, newest first, so older pages survive a refresh of the first. */
  function adopt(incoming: ActivityEvent[]) {
    if (incoming.length === 0) return
    const byId = new Map(held.map((e) => [e.id, e]))
    for (const event of incoming) byId.set(event.id, event)
    held = [...byId.values()].sort((a, b) => b.id - a.id)
    events = held
  }

  function params(beforeId?: number) {
    const query = new URLSearchParams({ limit: '200', type })
    if (beforeId !== undefined) query.set('beforeId', String(beforeId))
    return query
  }

  $effect(() => {
    void reload
    const query = params()
    const mine = ++generation
    if (heldType !== type) {
      held = []
      events = []
      heldType = type
      loaded = false
      error = ''
      windowStart = 0
    }
    hasMore = false
    loading = true
    let firstAttempt = true
    const timer = loaded ? undefined : setTimeout(() => (showSkeleton = true), 150)
    return poll(async (signal) => {
      try {
        const data = await logs.activity(query, signal)
        if (mine !== generation) return
        if (!held.length) hasMore = data.hasMore
        adopt(data.events)
        loaded = true
        error = ''
      } catch (err) {
        if (!signal.aborted) {
          error = (err as Error).message
        }
      }
      loading = false
      if (firstAttempt) {
        firstAttempt = false
        if (timer !== undefined) clearTimeout(timer)
        showSkeleton = false
      }
    }, 10_000)
  })

  async function loadMore() {
    const mine = generation
    busy = true
    try {
      const data = await logs.activity(params(held[held.length - 1]?.id))
      if (mine === generation) {
        adopt(data.events)
        loaded = true
        hasMore = data.hasMore
        error = ''
      }
    } catch (err) {
      error = (err as Error).message
    } finally {
      busy = false
    }
  }

  async function clear() {
    busy = true
    try {
      await logs.clearActivity()
      confirming = false
      reload++
    } catch (err) {
      notifications.error(`Failed to clear activity: ${(err as Error).message}`)
    } finally {
      busy = false
    }
  }
</script>

<div class="flex flex-col gap-3">
  <Card padding="sm">
    <div class="flex flex-wrap items-center gap-2">
      <div class="flex flex-wrap gap-1" role="group" aria-label="Event type">
        {#each FILTERS as [value, label] (value)}
          <Button size="sm" variant={type === value ? 'secondary' : 'ghost'} onclick={() => (type = value)}>{label}</Button>
        {/each}
      </div>
      <input class="{FIELD} w-full sm:w-56" type="search" bind:value={search} placeholder="Search loaded events..." aria-label="Search loaded events" />
      <Button size="sm" variant="outline" icon="delete" disabled={!events.length} onclick={() => (confirming = true)}>Clear history</Button>
      <span class="ml-auto text-xs text-text-muted">{rendered.length} shown · {events.length} loaded</span>
    </div>
    {#if error}<p class="mt-2 text-xs text-danger" role="alert">{error} <button type="button" class="underline" disabled={busy || loading} onclick={() => (reload += 1)}>Retry</button></p>{/if}
  </Card>

  <Card padding="none">
    {#if !events.length && !loaded && showSkeleton}
      <div class="p-4"><Skeleton variant="lines" rows={6} /></div>
    {:else if !events.length && !loaded && loading}
      <div class="min-h-24"></div>
    {:else if error && !events.length}
      <div class="p-3 text-center text-xs text-danger" role="alert">Failed to load activity. <button type="button" class="underline" disabled={busy || loading} onclick={() => (reload += 1)}>Retry</button></div>
    {:else if days.length > 0}
      {#each days as day (day.key)}
      <section aria-label={day.label}>
        <h3 class="border-b border-border-subtle px-4 py-1.5 text-xs font-semibold text-text-muted">{day.label} · {day.items.length}</h3>
        <ul>
          {#each day.items as event (event.id)}
            {@const meta = Object.entries(event.meta ?? {}).filter(([, v]) => v != null)}
            <li class="border-b border-border-subtle px-4 py-2.5 last:border-b-0 [content-visibility:auto] [contain-intrinsic-size:auto_52px]">
              <div class="flex items-start gap-3">
                <div class="min-w-0 flex-1">
                  <div class="flex flex-wrap items-center gap-x-2 gap-y-1">
                    <span class="break-words text-sm text-text-main">{event.summary}</span>
                    <span class="rounded border border-border-subtle bg-surface-2 px-1.5 text-2xs text-text-muted">{event.actor}</span>
                  </div>
                  <div class="mt-0.5 flex flex-wrap gap-x-2 text-2xs text-text-muted">
                    <span class="font-mono {event.type === 'request.error' || event.type === 'auth.login_failed' ? 'text-danger' : ''}">{event.type}</span>
                    {#if event.target}<span class="break-all font-mono">{event.target}</span>{/if}
                  </div>
                  {#if meta.length}
                    <details class="mt-1">
                      <summary class="cursor-pointer text-2xs text-text-muted">Details</summary>
                      <div class="mt-1 flex flex-wrap gap-1.5">
                        {#each meta as [name, value] (name)}
                          {@const text = typeof value === 'object' ? JSON.stringify(value) : String(value)}
                          <span class="break-all rounded-md border border-border-subtle bg-surface-2 px-2 py-0.5 text-2xs text-text-muted">
                            {name}: <span class="text-text-main">{text.length > 200 ? `${text.slice(0, 200)}…` : text}</span>
                          </span>
                        {/each}
                      </div>
                    </details>
                  {/if}
                </div>
                <time class="shrink-0 text-2xs text-text-muted" datetime={new Date(event.ts).toISOString()} title={new Date(event.ts).toLocaleString()}>{relTime(event.ts)}</time>
              </div>
            </li>
          {/each}
        </ul>
      </section>
    {/each}
    {:else}
      <p class="px-3 py-10 text-center text-sm text-text-muted">
        {events.length ? 'No events match the search.' : 'No activity yet.'}
      </p>
    {/if}
    {#if windowStart > 0 || windowStart + rendered.length < shown.length}
      <div class="flex justify-center gap-2 p-3">
        {#if windowStart > 0}<Button size="sm" variant="outline" onclick={() => (windowStart = Math.max(0, windowStart - RENDERED))}>Newer events</Button>{/if}
        {#if windowStart + rendered.length < shown.length}<Button size="sm" variant="outline" onclick={() => (windowStart = Math.min(shown.length - 1, windowStart + RENDERED))}>Older events</Button>{/if}
      </div>
    {/if}
    {#if hasMore}
      <div class="flex justify-center p-3"><Button size="sm" variant="outline" loading={busy} onclick={loadMore}>Load more</Button></div>
    {/if}
  </Card>
</div>

<ConfirmModal
  isOpen={confirming}
  onClose={() => (confirming = false)}
  onConfirm={clear}
  title="Clear activity"
  message="Delete the whole activity history? This cannot be undone."
  confirmText="Delete history"
  loading={busy}
/>
