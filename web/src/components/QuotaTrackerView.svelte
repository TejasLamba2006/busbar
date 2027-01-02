<script lang="ts">
  // Quota tracker: loads the account page, owns filters, auto-refresh and the
  // account actions. Rows and reads live in ./quota.
  import { onMount, untrack } from 'svelte'
  import { api, type ProviderConnection } from '../api/client'
  import { providerCatalog } from '../lib/providers'
  import { emailPrivacy, formatEmailLabel } from '../lib/privacy'
  import { moveInList } from '../lib/orderList'
  import Button from '../lib/ui/Button.svelte'
  import ConfirmModal from '../lib/ui/ConfirmModal.svelte'
  import EditConnectionModal, { type ConnectionUpdate } from './connections/EditConnectionModal.svelte'
  import AccountsTable from './quota/AccountsTable.svelte'
  import AutoPingScheduleModal from './quota/AutoPingScheduleModal.svelte'
  import type { AutoPingSaveResult } from './quota/pingschedule'
  import QuotaPagination from './quota/QuotaPagination.svelte'
  import QuotaTrackerControls from './quota/QuotaTrackerControls.svelte'
  import AutoClawCreditsCard from './analytics/AutoClawCreditsCard.svelte'
  import QuotaResetModals from './QuotaResetModals.svelte'
  import Skeleton from './Skeleton.svelte'
  import { createAutoPing } from './quota/autoPing.svelte'
  import { createCheckins } from './quota/checkins.svelte'
  import { limitRows, percentLeft, sortByLeft } from './quota/limits'
  import {
    readCollapsed,
    readProviderOrder,
    readSortMode,
    saveCollapsed,
    saveProviderOrder,
    saveSortMode,
  } from './quota/providerPrefs'
  import { createQuotaReads } from './quota/quotaReads.svelte'
  import type { RowActions } from './quota/rowActions'
  import {
    isConnectionEligibleForBulkEnable,
    AUTO_REFRESH_STORAGE_KEY,
    CLAUDE_REFRESH_INTERVAL_MS,
    DEPLETED_QUOTA_THRESHOLD,
    REFRESH_INTERVAL_MS,
    getConnectionsEmptyMessage,
    getConnectionLabel,
    getQuotaCache,
    getQuotaVisibilityKey,
    getProviderOptions,
    getSafePagination,
    getSafeTotals,
    groupConnectionsByProvider,
    orderProviderGroups,
    shouldResetPage,
    sortVisibleConnections,
    type Pagination,
    type QuotaEntry,
    type QuotaVisibility,
    type Totals,
  } from './quota/types'

  const CONNECTIONS_PAGE_SIZE = 20

  interface Props {
    connectionsLoading?: boolean
    connectionsError?: string
    retryConnections?: () => void
  }

  let {
    connectionsLoading = true,
    connectionsError = '',
    retryConnections,
  }: Props = $props()

  // ─── State ─────────────────────────────────────────────────────────────────
  // The quota list comes from the filtered providers/client read, not the
  // dashboard's full connection list: seeding it with every connection made
  // untracked providers flash on screen until that read replaced them.
  let connections = $state<ProviderConnection[]>([])
  let hasLoadedConnections = $state(false)
  const reads = createQuotaReads()
  const autoPing = createAutoPing()
  const checkins = createCheckins()
  // Rows are ordered by the readings of the last full pass, so refreshing one
  // account never moves the others.
  let sortData = $state.raw<Record<string, QuotaEntry>>({})

  let autoRefresh = $state(true)
  let hasHydratedAutoRefresh = $state(false)
  let refreshingAll = $state(false)
  let countdown = $state(60)
  let connectionPageLoading = $state(false)
  let connectionPageError = $state('')
  // A page read succeeded; until then nothing can be called empty.
  let pageRead = $state(false)
  let showConnectionSkeleton = $state(false)
  let connectionLoadTimer: ReturnType<typeof setTimeout> | undefined
  let deletingId = $state<string | null>(null)
  let deleting = $state<ProviderConnection | null>(null)
  let bulk = $state<{ active: boolean; ids: string[] } | null>(null)
  let togglingId = $state<string | null>(null)
  let bulkToggling = $state(false)

  // Filters
  let providerFilter = $state('all')
  let providerOptions = $state<string[]>([])

  // Every account is listed by default: a used-up, limited or failing account
  // must not drop out of view until the operator picks a narrower filter.
  let accountFilter = $state('all')
  let sortMode = $state(readSortMode())
  let expiringFirst = $state(false)
  let search = $state('')


  // Pagination
  let page = $state(1)
  let pageSize = $state(CONNECTIONS_PAGE_SIZE)
  let pagination = $state<Pagination>({
    page: 1,
    pageSize: CONNECTIONS_PAGE_SIZE,
    total: 0,
    totalPages: 1,
  })
  let totals = $state<Totals>({ eligibleConnections: 0, providerFilteredConnections: 0 })

  let quotaVisibility = $state<QuotaVisibility>({})
  let providerOrder = $state<string[]>(readProviderOrder())
  let collapsed = $state<Record<string, boolean>>(readCollapsed())

  let autoPingEditing = $state<ProviderConnection | null>(null)
  // The browser's own zone for the schedule preview: the gateway may run in another.
  const localTimezone = Intl.DateTimeFormat().resolvedOptions().timeZone || 'UTC'

  let editingConnection = $state<ProviderConnection | null>(null)

  let resetRequest = $state<{ kind: 'codex' | 'glm' | 'zcode'; conn: ProviderConnection | null; n: number }>({
    kind: 'codex',
    conn: null,
    n: 0,
  })
  let resetCreditConsuming = $state(false)
  let glmResetCardConsuming = $state(false)
  let zcodeClaimConsuming = $state(false)

  // Timers
  let intervalTimer: ReturnType<typeof setInterval> | null = null
  let countdownTimer: ReturnType<typeof setInterval> | null = null
  let tickCount = 0
  let mounted = $state(false)

  // One controller covers both the connection list and its quota requests.
  let quotaCycleController: AbortController | null = null

  async function saveAutoPingSchedule(result: AutoPingSaveResult) {
    const conn = autoPingEditing
    autoPingEditing = null
    if (conn) await autoPing.save(conn, result)
  }

  async function saveEditingConnection(payload: ConnectionUpdate) {
    if (!editingConnection) return
    await api.updateConnection(editingConnection.id, payload)
    editingConnection = null
    await loadQuotaPage()
  }

  function providerLabel(providerId: string): string {
    const cat = providerCatalog().find((p) => p.id === providerId || p.alias === providerId)
    return cat?.name || providerId
  }
  const accountName = (conn: ProviderConnection) =>
    formatEmailLabel(getConnectionLabel(conn) || conn.id, $emailPrivacy)

  function isConnectionDepleted(conn: ProviderConnection): boolean {
    return limitRows(reads.data[conn.id]?.quotas ?? []).some((q) => {
      const left = percentLeft(q)
      return left !== null && left <= DEPLETED_QUOTA_THRESHOLD
    })
  }

  function isActiveConn(conn: ProviderConnection): boolean {
    return conn.isActive === 1
  }

  // ─── Data loading ──────────────────────────────────────────────────────────
  async function fetchConnections(targetPage: number, signal: AbortSignal): Promise<ProviderConnection[]> {
    try {
      const params = new URLSearchParams({
        page: String(targetPage),
        pageSize: String(pageSize),
        accountStatus: accountFilter,
        sort: 'priority',
      })
      if (providerFilter !== 'all') {
        params.set('provider', providerFilter)
      }
      const data = await api.getProvidersClientPage(params.toString(), signal)
      if (signal.aborted) return []
      connectionPageError = ''
      hasLoadedConnections = true
      pageRead = true
      const connectionList = data.connections || []
      if (!signal.aborted) connections = connectionList
      providerOptions = getProviderOptions(data.providerOptions)
      pagination = getSafePagination(data.pagination, pageSize)
      totals = getSafeTotals(data.totals, connectionList.length, pagination.total)
      page = data.pagination?.page || targetPage
      return connectionList
    } catch (error) {
      if (signal.aborted) return []
      console.error('Error fetching connections:', error)
      connectionPageError = error instanceof Error ? error.message : String(error)
      hasLoadedConnections = true
      return []
    }
  }

  async function fetchQuota(connectionId: string, provider: string): Promise<void> {
    await reads.one(connectionId, provider)
  }

  async function loadQuotaPage(
    force = false,
    shouldFetch?: (conn: ProviderConnection) => boolean,
  ): Promise<void> {
    quotaCycleController?.abort()
    const controller = new AbortController()
    quotaCycleController = controller
    const { signal } = controller

    if (!hasLoadedConnections && connections.length === 0 && !connectionsLoading && !connectionsError) {
      connectionPageLoading = true
      showConnectionSkeleton = false
      clearTimeout(connectionLoadTimer)
      connectionLoadTimer = setTimeout(() => (showConnectionSkeleton = true), 150)
    }
    try {
      const visible = await fetchConnections(page, signal)
      if (signal.aborted) return
      if (connectionPageError) throw new Error(connectionPageError)
      const targets = shouldFetch ? visible.filter(shouldFetch) : visible
      await reads.all(targets, visible, force, signal)
      if (!signal.aborted) sortData = { ...reads.data }
    } catch (error) {
      console.error('Error loading quota page:', error)
    } finally {
      if (quotaCycleController === controller) {
        quotaCycleController = null
        refreshingAll = false
        connectionPageLoading = false
        clearTimeout(connectionLoadTimer)
        showConnectionSkeleton = false
      }
    }
  }

  async function refreshAll(force = false): Promise<void> {
    if (refreshingAll || (!force && quotaCycleController)) return
    refreshingAll = true
    countdown = REFRESH_INTERVAL_MS / 1000

    // Throttle Claude: poll its quota every Nth auto-tick (manual force bypasses)
    const tick = ++tickCount
    const claudeEvery = Math.round(CLAUDE_REFRESH_INTERVAL_MS / REFRESH_INTERVAL_MS)
    await loadQuotaPage(force, (conn) =>
      force || conn.provider !== 'claude' || tick % claudeEvery === 0,
    )
  }

  // ─── Connection actions ────────────────────────────────────────────────────
  async function handleDeleteConnection(id: string): Promise<void> {
    deletingId = id
    try {
      await api.deleteConnection(id)
      const cache = getQuotaCache()
      if (cache[id]) {
        delete cache[id]
        try {
          window.localStorage.setItem('quotaCacheData', JSON.stringify(cache))
        } catch (e) {
          console.error('Error deleting cache entry:', e)
        }
      }
      // Reconcile page after delete (stay on page or move back if empty)
      await loadQuotaPage()
    } catch (error) {
      console.error('Error deleting connection:', error)
    } finally {
      deletingId = null
      deleting = null
    }
  }

  async function handleToggleConnectionActive(id: string, nextActive: boolean): Promise<void> {
    togglingId = id
    try {
      await api.updateConnection(id, { isActive: nextActive ? 1 : 0 })
      connections = connections.map((c) =>
        c.id === id ? { ...c, isActive: nextActive ? 1 : 0 } : c,
      )
      // A toggle changes what the row's quota means: a newly enabled account
      // has no reading yet, and a disabled one stops spending. Refetch this
      // row now instead of leaving it empty or stale until auto-refresh
      // (9router-pro v0.5.109-pro.16).
      const toggled = connections.find((c) => c.id === id)
      if (toggled) await fetchQuota(toggled.id, toggled.provider)
    } catch (error) {
      console.error('Error updating connection status:', error)
    } finally {
      togglingId = null
    }
  }

  async function bulkSetActive(targetIds: string[], nextActive: boolean): Promise<void> {
    if (!targetIds.length || bulkToggling) return
    bulkToggling = true
    try {
      await Promise.allSettled(
        targetIds.map((id) =>
          api.updateConnection(id, { isActive: nextActive ? 1 : 0 }).then(() => {
            connections = connections.map((c) =>
              c.id === id ? { ...c, isActive: nextActive ? 1 : 0 } : c,
            )
          }),
        ),
      )
      // Refetch every toggled row now: newly enabled rows used to stay
      // quota-empty until the auto-refresh tick (9router-pro
      // v0.5.109-pro.16).
      await Promise.all(
        targetIds.map(async (id) => {
          const conn = connections.find((c) => c.id === id)
          if (conn) await fetchQuota(conn.id, conn.provider)
        }),
      )
    } catch (error) {
      console.error('Error bulk toggling connections:', error)
    } finally {
      bulkToggling = false
    }
  }

  function handleDisableDepleted(): void {
    bulk = { active: false, ids: depletedIds }
  }

  // ─── Quota visibility ──────────────────────────────────────────────────────
  async function updateQuotaVisibility(
    nextVisibility: QuotaVisibility,
    previousVisibility: QuotaVisibility,
  ): Promise<void> {
    quotaVisibility = nextVisibility
    try {
      await api.patchSettings({ quotaVisibility: nextVisibility })
    } catch (error) {
      console.error('Error updating quota visibility:', error)
      quotaVisibility = previousVisibility
    }
  }

  function antigravityFamilyUnhide(hidden: Set<string>, key: string): void {
    // Hiding an antigravity family row unhides its member rows
    if (key === 'gemini') {
      for (const k of hidden) {
        if (k.startsWith('gemini-') && !k.includes('image')) hidden.delete(k)
      }
    } else if (key === 'claude') {
      for (const k of hidden) {
        if (k.startsWith('claude-')) hidden.delete(k)
      }
    }
  }

  function handleHideQuota(provider: string, quotaRow: { modelKey?: string; name?: string }): void {
    const key = getQuotaVisibilityKey(quotaRow)
    if (!provider || !key) return
    const previous = quotaVisibility
    const providerVisibility = previous[provider] || {}
    const hidden = new Set(providerVisibility.hidden || [])
    hidden.add(key)
    antigravityFamilyUnhide(hidden, key)
    const next: QuotaVisibility = {
      ...previous,
      [provider]: { ...providerVisibility, hidden: [...hidden] },
    }
    void updateQuotaVisibility(next, previous)
  }

  function handleShowQuota(provider: string, quotaRow: { modelKey?: string; name?: string }): void {
    const key = getQuotaVisibilityKey(quotaRow)
    if (!provider || !key) return
    const previous = quotaVisibility
    const providerVisibility = previous[provider] || {}
    const hidden = new Set(providerVisibility.hidden || [])
    hidden.delete(key)
    antigravityFamilyUnhide(hidden, key)
    const next: QuotaVisibility = {
      ...previous,
      [provider]: { ...providerVisibility, hidden: [...hidden] },
    }
    void updateQuotaVisibility(next, previous)
  }

  // ─── Derived ───────────────────────────────────────────────────────────────
  let shown = $derived.by(() => {
    const needle = search.trim().toLowerCase()
    if (!needle) return connections
    return connections.filter((conn) =>
      [accountName(conn), providerLabel(conn.provider), conn.provider].some((text) =>
        text.toLowerCase().includes(needle),
      ),
    )
  })
  const reorderable = $derived(sortMode === 'mine' && !expiringFirst)
  let groups = $derived.by(() => {
    const sorted = expiringFirst
      ? sortVisibleConnections(shown, sortData, true)
      : sortMode === 'mine'
        ? shown
        : sortByLeft(shown, (id) => limitRows(sortData[id]?.quotas ?? []), sortMode === 'most')
    const grouped = groupConnectionsByProvider(sorted)
    return reorderable ? orderProviderGroups(grouped, providerOrder) : grouped
  })

  // Bulk actions reach only the rows on screen.
  const onScreen = $derived(groups.filter((g) => !collapsed[g.provider]).flatMap((g) => g.connections))
  const depletedIds = $derived(
    onScreen.filter((c) => isActiveConn(c) && isConnectionDepleted(c)).map((c) => c.id),
  )
  const enableIds = $derived(
    onScreen.filter((c) => !isActiveConn(c) && isConnectionEligibleForBulkEnable(c, reads.data)).map((c) => c.id),
  )

  function toggleProviderGroup(provider: string): void {
    collapsed = { ...collapsed, [provider]: !collapsed[provider] }
    saveCollapsed(collapsed)
  }
  function reorderProviders(next: string[]): void {
    providerOrder = next
    saveProviderOrder(next)
  }

  const actions: RowActions = {
    refresh: (conn) => void fetchQuota(conn.id, conn.provider),
    edit: (conn) => (editingConnection = conn),
    remove: (conn) => (deleting = conn),
    setActive: (id, active) => void handleToggleConnectionActive(id, active),
    schedule: (conn) => (autoPingEditing = conn),
    redeem: (kind, conn) => (resetRequest = { kind, conn, n: resetRequest.n + 1 }),
    hide: (provider, row) => handleHideQuota(provider, row),
    show: (provider, row) => handleShowQuota(provider, row),
    move: (provider, delta) =>
      reorderProviders(moveInList(groups.map((g) => g.provider), provider, delta)),
  }

  let hasEligibleConnections = $derived(totals.eligibleConnections > 0)
  let emptyState = $derived(getConnectionsEmptyMessage(totals, providerFilter, accountFilter))
  let selectedProviderLabel = $derived(
    providerFilter === 'all' ? 'All providers' : providerLabel(providerFilter),
  )

  // ─── Auto-refresh lifecycle ────────────────────────────────────────────────
  function stopTimers(): void {
    if (intervalTimer) {
      clearInterval(intervalTimer)
      intervalTimer = null
    }
    if (countdownTimer) {
      clearInterval(countdownTimer)
      countdownTimer = null
    }
  }

  function startTimers(): void {
    stopTimers()
    intervalTimer = setInterval(() => {
      void refreshAll()
    }, REFRESH_INTERVAL_MS)
    countdownTimer = setInterval(() => {
      countdown = countdown <= 1 ? REFRESH_INTERVAL_MS / 1000 : countdown - 1
    }, 1000)
  }

  // Persist auto-refresh preference
  $effect(() => {
    if (!hasHydratedAutoRefresh) return
    window.localStorage.setItem(AUTO_REFRESH_STORAGE_KEY, String(autoRefresh))
  })

  // Start/stop timers on auto-refresh changes
  $effect(() => {
    if (!hasHydratedAutoRefresh) return
    if (autoRefresh) {
      startTimers()
    } else {
      stopTimers()
    }
    return () => stopTimers()
  })

  // Like upstream, load quotas for the visible accounts on mount and whenever
  // pagination or filters change.
  $effect(() => {
    if (!mounted) return
    void page
    void pageSize
    void accountFilter
    void providerFilter
    untrack(() => {
      void loadQuotaPage()
    })
  })

  // A filter is not navigation, so the URL is rewritten rather than pushed:
  // the back button must not walk through every provider the operator clicked
  // through. 'all' removes the parameter instead of pinning it.
  $effect(() => {
    void providerFilter
    if (!mounted) return
    const url = new URL(window.location.href)
    if (providerFilter && providerFilter !== 'all') {
      url.searchParams.set('provider', providerFilter)
    } else {
      url.searchParams.delete('provider')
    }
    if (url.href !== window.location.href) {
      window.history.replaceState(window.history.state, '', url)
    }
  })

  // An unknown provider yields an empty list and an empty dropdown, so the
  // deep link is released once the real option list is known.
  $effect(() => {
    if (!mounted || providerFilter === 'all') return
    if (providerOptions.length === 0) return
    if (providerOptions.includes(providerFilter)) return
    providerFilter = 'all'
  })

  onMount(() => {
    connectionPageLoading = connections.length === 0 && !connectionsError && !hasLoadedConnections
    if (connections.length === 0 && !connectionsError && !hasLoadedConnections) {
      connectionLoadTimer = setTimeout(() => (showConnectionSkeleton = true), 150)
    }
    // A ?provider= deep link must survive a reload and be shareable, so the
    // filter starts from the URL rather than always 'all'. An unknown value is
    // kept until the option list arrives, then dropped — ignoring it up front
    // would silently un-filter the page for anyone holding an old bookmark.
    const deepLinkProvider = new URLSearchParams(window.location.search).get('provider')
    if (deepLinkProvider) providerFilter = deepLinkProvider

    // Hydrate auto-refresh preference
    const stored = window.localStorage.getItem(AUTO_REFRESH_STORAGE_KEY)
    autoRefresh = stored === null ? true : stored === 'true'
    hasHydratedAutoRefresh = true

    // Load quota visibility settings
    api
      .getSettings()
      .then((s) => {
        const raw = s as unknown as Record<string, unknown>
        quotaVisibility = (raw?.quotaVisibility as QuotaVisibility) || {}
        autoPing.hydrate(raw)
      })
      .catch(() => {})

    mounted = true
    void checkins.load()
    // Pause auto-refresh when tab hidden (Page Visibility API)
    function handleVisibilityChange(): void {
      if (document.hidden) {
        stopTimers()
      } else if (autoRefresh && hasHydratedAutoRefresh) {
        startTimers()
      }
    }
    document.addEventListener('visibilitychange', handleVisibilityChange)


    return () => {
      quotaCycleController?.abort()
      stopTimers()
      clearTimeout(connectionLoadTimer)
      document.removeEventListener('visibilitychange', handleVisibilityChange)
    }
  })

  function handlePageSizeChange(nextPageSize: number): void {
    page = 1
    pageSize = nextPageSize
  }

  function handleAccountFilterChange(): void {
    page = 1
  }

  function selectProviderFilter(next: string): void {
    if (shouldResetPage(providerFilter, next)) page = 1
    providerFilter = next
  }
</script>

<div class="space-y-4">
  {#if connectionPageLoading && showConnectionSkeleton && connections.length === 0}
    <Skeleton variant="table" rows={4} />
  {:else if connectionPageLoading && connections.length === 0}
    <div class="min-h-72" aria-busy="true"><span class="sr-only">Loading</span></div>
  {:else if connectionsLoading && !connectionsError && !connectionPageError}
    <div class="min-h-72" aria-busy="true"><span class="sr-only">Loading</span></div>
  {:else if connectionPageError && connections.length === 0}
    <div class="flex items-center justify-between gap-3 border border-danger/30 bg-surface p-4 text-sm" role="alert">
      <p class="text-text-muted">{connectionPageError}</p>
      <Button variant="secondary" size="sm" disabled={connectionPageLoading} onclick={() => void loadQuotaPage()}>Retry</Button>
    </div>
  {:else if connectionsError && connections.length === 0}
    <div class="flex items-center justify-between gap-3 border border-danger/30 bg-surface p-4 text-sm" role="alert">
      <p class="text-text-muted">{connectionsError}</p>
      {#if retryConnections}<Button variant="secondary" size="sm" loading={connectionsLoading} onclick={retryConnections}>Retry</Button>{/if}
    </div>
  {:else if connectionPageError || connectionsError}
    <div class="flex flex-wrap items-center justify-between gap-3 border border-danger/30 bg-surface p-3 text-sm" role="alert">
      <p class="text-text-muted">{connectionPageError || connectionsError}</p>
      {#if connectionPageError}
        <Button variant="secondary" size="sm" disabled={connectionPageLoading} onclick={() => void loadQuotaPage()}>Retry</Button>
      {:else if retryConnections}
        <Button variant="secondary" size="sm" loading={connectionsLoading} onclick={retryConnections}>Retry</Button>
      {/if}
    </div>
  {/if}
  {#if connectionPageLoading && connections.length > 0}
    <div class="text-xs text-text-muted" role="status">Updating quotas…</div>
  {/if}
  {#if connections.length > 0 || (!connectionsError && !connectionPageError && !connectionsLoading)}
    <QuotaTrackerControls
      bind:providerFilter
      bind:accountFilter
      bind:expiringFirst
      bind:autoRefresh
      bind:search
      {sortMode}
      {providerOptions}
      {selectedProviderLabel}
      {countdown}
      {refreshingAll}
      {bulkToggling}
      {providerLabel}
      disableCount={depletedIds.length}
      enableCount={enableIds.length}
      onSortChange={(mode) => {
        sortMode = mode
        saveSortMode(mode)
      }}
      onProviderFilterChange={selectProviderFilter}
      onAccountFilterChange={handleAccountFilterChange}
      onDisableDepleted={handleDisableDepleted}
      onEnableAvailable={() => (bulk = { active: true, ids: enableIds })}
      onRefreshAll={() => refreshAll(true)}
    />
  {/if}

  {#if !pageRead && connections.length === 0}
    <!-- Loading or failed; the block above says which. -->
  {:else if pageRead && connections.length === 0}
    {#if !connectionPageLoading && !connectionsLoading}
      <div class="rounded-panel border border-border-subtle bg-surface p-12 text-center">
        <span class="material-symbols-outlined text-[48px] text-text-muted opacity-40" aria-hidden="true">{emptyState.icon}</span>
        <h3 class="mt-4 text-lg font-semibold text-text-main">{emptyState.title}</h3>
        <p class="mx-auto mt-2 max-w-md text-sm text-text-muted">{emptyState.description}</p>
        {#if hasEligibleConnections && accountFilter !== 'all'}
          <Button class="mt-4" variant="secondary" onclick={() => { accountFilter = 'all'; page = 1 }}>Show all accounts</Button>
        {/if}
      </div>
    {/if}
  {:else}
    {#if shown.length === 0}
      <div class="rounded-panel border border-border-subtle bg-surface p-8 text-center" role="status">
        <p class="text-sm text-text-muted">No account on this page matches "{search}".</p>
        <Button class="mt-3" variant="secondary" onclick={() => (search = '')}>Clear search</Button>
      </div>
    {:else}
      <AccountsTable
        {groups}
        quotaData={reads.data}
        quotaLoading={reads.loading}
        quotaErrors={reads.errors}
        busyIds={[deletingId, togglingId]}
        redeeming={resetCreditConsuming || glmResetCardConsuming || zcodeClaimConsuming}
        visibility={quotaVisibility}
        {collapsed}
        {reorderable}
        {autoPing}
        {checkins}
        {actions}
        onToggleGroup={toggleProviderGroup}
        onReorder={reorderProviders}
      />
    {/if}
    <QuotaPagination
      {pagination}
      {pageSize}
      disabled={connectionsLoading || refreshingAll}
      onPage={(next) => (page = next)}
      onPageSize={handlePageSizeChange}
    />
  {/if}
  <!-- AutoClaw credits from the desktop agent's local snapshot; renders nothing without one. -->
  <AutoClawCreditsCard />
</div>

{#if editingConnection}
  <EditConnectionModal
    connection={editingConnection}
    onClose={() => (editingConnection = null)}
    onSave={saveEditingConnection}
    onSaveError={(message) => alert(message)}
    testLabel="Test"
  />
{/if}

{#if autoPingEditing}
  <AutoPingScheduleModal
    open
    connectionName={autoPingEditing.name ?? undefined}
    reactive={autoPing.isOn(autoPingEditing)}
    schedule={autoPing.schedule(autoPingEditing)}
    timezone={localTimezone}
    onClose={() => (autoPingEditing = null)}
    onSave={saveAutoPingSchedule}
  />
{/if}

<ConfirmModal
  isOpen={deleting !== null}
  title="Delete account"
  message={deleting ? `Delete ${accountName(deleting)}? This cannot be undone.` : ''}
  confirmText="Delete"
  loading={deletingId !== null}
  onClose={() => (deleting = null)}
  onConfirm={() => deleting && void handleDeleteConnection(deleting.id)}
/>

<ConfirmModal
  isOpen={bulk !== null}
  title={bulk?.active ? 'Turn on accounts' : 'Turn off accounts'}
  message={bulk
    ? `Turn ${bulk.active ? 'on' : 'off'} ${bulk.ids.length} account${bulk.ids.length === 1 ? '' : 's'}?`
    : ''}
  confirmText={bulk?.active ? 'Turn on' : 'Turn off'}
  variant="primary"
  onClose={() => (bulk = null)}
  onConfirm={() => {
    if (bulk) void bulkSetActive(bulk.ids, bulk.active)
    bulk = null
  }}
/>

<QuotaResetModals
  request={resetRequest}
  onQuotaRefresh={fetchQuota}
  bind:resetCreditConsuming
  bind:glmResetCardConsuming
  bind:zcodeClaimConsuming
/>
