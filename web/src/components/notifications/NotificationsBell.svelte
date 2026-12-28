<script lang="ts">
  // Only gateways without the endpoint hide the bell; other failures stay retryable.
  import { onMount } from 'svelte'
  import { api, ApiError, type ProviderNotification } from '../../api/client'
  import Skeleton from '../Skeleton.svelte'
  import { formatDay } from '../../lib/providerTier'
  import { pushEscapeHandler } from '../../lib/ui/escapeStack'

  let { onOpenProvider }: { onOpenProvider?: (id: string) => void } = $props()

  let items = $state<ProviderNotification[] | null>(null)
  let endpointMissing = $state(false)
  let readPending = $state(false)
  let lastLoadedAt = 0
  let unread = $state(0)
  let open = $state(false)
  let failed = $state(false)
  let loading = $state(false)
  let showSkeleton = $state(false)
  let trigger: HTMLButtonElement | undefined = $state()
  let panel: HTMLElement | undefined = $state()

  async function load() {
    if (loading || endpointMissing) return
    loading = true
    failed = false
    const timer = items === null ? setTimeout(() => (showSkeleton = true), 150) : undefined
    try {
      const res = await api.getNotifications()
      items = res.notifications ?? []
      unread = res.unread ?? 0
      lastLoadedAt = Date.now()
      failed = false
    } catch (err) {
      failed = !(err instanceof ApiError && err.status === 404)
      endpointMissing = !failed
    } finally {
      if (timer !== undefined) clearTimeout(timer)
      loading = false
      showSkeleton = false
    }
  }

  async function markRead(payload: { ids: string[] } | { all: true }) {
    if (readPending) return
    readPending = true
    try {
      const res = await api.markNotificationsRead(payload)
      unread = res.unread
      items = (items ?? []).map((n) =>
        'all' in payload || payload.ids.includes(n.id) ? { ...n, read: true } : n
      )
    } catch {
      return
    } finally {
      readPending = false
    }
  }

  function toggle() {
    open = !open
    if (open && (items === null || failed)) void load()
  }

  function openProvider(n: ProviderNotification) {
    if (!n.read) void markRead({ ids: [n.id] })
    open = false
    onOpenProvider?.(n.provider)
  }

  onMount(() => {
    void load()
    const refreshAfterLongAbsence = () => {
      if (!document.hidden && lastLoadedAt > 0 && Date.now() - lastLoadedAt >= 60 * 60 * 1000) {
        void load()
      }
    }
    document.addEventListener('visibilitychange', refreshAfterLongAbsence)
    return () => document.removeEventListener('visibilitychange', refreshAfterLongAbsence)
  })

  $effect(() => {
    if (!open) return
    panel?.focus()
    const stopEscape = pushEscapeHandler(() => {
      open = false
      trigger?.focus()
    })
    function onDocClick(event: MouseEvent) {
      const target = event.target as Node
      if (!trigger?.contains(target) && !panel?.contains(target)) open = false
    }
    document.addEventListener('click', onDocClick)
    return () => {
      stopEscape()
      document.removeEventListener('click', onDocClick)
    }
  })
</script>

{#if !endpointMissing}
  <div class="sm:relative">
    <button
      bind:this={trigger}
      type="button"
      onclick={toggle}
      aria-expanded={open}
      aria-label={failed ? 'Notifications unavailable' : unread > 0 ? `Notifications, ${unread} unread` : 'Notifications'}
      title="Notifications"
      class="tap-target relative flex size-9 cursor-pointer items-center justify-center rounded-control text-text-muted transition-colors hover:bg-surface-2 hover:text-text-main"
    >
      <span class="material-symbols-outlined text-[20px]" aria-hidden="true">notifications</span>
      {#if unread > 0}
        <span
          class="absolute right-0 top-0 min-w-4 rounded-sm bg-brand-500 px-1 text-center text-2xs font-semibold tabular-nums text-white"
          aria-hidden="true">{unread > 99 ? '99+' : unread}</span
        >
      {/if}
    </button>

    {#if open}
      <div
        bind:this={panel}
        role="dialog"
        aria-label="Notifications"
        tabindex="-1"
        class="absolute inset-x-2 top-14 z-30 flex max-h-[70dvh] flex-col rounded-panel border border-border bg-surface shadow-[var(--shadow-elev)] outline-none sm:inset-x-auto sm:right-0 sm:top-11 sm:w-96"
      >
        <div class="flex min-h-12 shrink-0 items-center justify-between gap-3 border-b border-border-subtle px-4">
          <h2 class="text-sm font-semibold text-text-main">Notifications</h2>
          {#if unread > 0}
            <button
              type="button"
              onclick={() => markRead({ all: true })}
              disabled={readPending}
              class="tap-target cursor-pointer text-xs font-medium text-primary hover:underline disabled:opacity-50"
            >
              Mark all as read
            </button>
          {/if}
        </div>
        {#if failed}
          <p class="px-4 py-3 text-xs text-danger" role="alert">
            The gateway did not answer. <button type="button" class="underline" disabled={loading} onclick={load}>Retry</button>
          </p>
        {/if}
        {#if showSkeleton && !items}
          <div class="p-4"><Skeleton variant="lines" rows={3} /></div>
        {:else if loading && !items}
          <div class="min-h-24"></div>
        {:else if items?.length === 0}
          <p class="px-4 py-6 text-sm text-text-muted">
            Nothing yet. New providers and promos that start or end are listed here.
          </p>
        {:else if items}
          <ul class="custom-scrollbar min-h-0 divide-y divide-border-subtle overflow-y-auto">
            {#each items as n (n.id)}
              <li>
                <button
                  type="button"
                  onclick={() => openProvider(n)}
                  class="grid w-full cursor-pointer grid-cols-[6px_minmax(0,1fr)] gap-3 py-3 pr-4 text-left transition-colors hover:bg-surface-2"
                >
                  <span class={n.read ? '' : 'my-0.5 bg-brand-400'}>
                    {#if !n.read}<span class="sr-only">Unread.</span>{/if}
                  </span>
                  <span class="min-w-0">
                    <span class="block text-sm text-text-main {n.read ? '' : 'font-semibold'}">{n.title}</span>
                    <span class="mt-0.5 block text-xs text-text-muted">{n.body}</span>
                    <span class="mt-1 block text-xs text-text-subtle">
                      {#if n.kind !== 'promo_ended' && n.endsAt}Ends {formatDay(n.endsAt)}{:else}{formatDay(
                          n.createdAt.slice(0, 10)
                        )}{/if}
                    </span>
                  </span>
                </button>
              </li>
            {/each}
          </ul>
        {/if}
      </div>
    {/if}
  </div>
{/if}
