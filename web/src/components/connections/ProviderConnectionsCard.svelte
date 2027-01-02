<script lang="ts">
  import Toggle from '../../lib/ui/Toggle.svelte'
  import { onMount, untrack } from 'svelte'
  import {
    api,
    normalizeLastError,
    type ConnectionUsageResponse,
    type FreebuffSessionStatusResponse,
    type ProviderConnection,
    type ProviderStrategyConfig,
    type ProxyPool,
    type Settings,
  } from '../../api/client'
  import { emailPrivacy, formatEmailLabel } from '../../lib/privacy'
  import Button from '../../lib/ui/Button.svelte'
  import ConfirmModal from '../../lib/ui/ConfirmModal.svelte'
  import Modal from '../../lib/ui/Modal.svelte'
  import Menu from '../../lib/ui/Menu.svelte'
  import MenuItem from '../../lib/ui/MenuItem.svelte'
  import { isConnectionError } from './types'
  import { isBannedConnection, appealUrl } from '../../lib/ban'
  import { planLabel } from '../../lib/planBadge'
  import { ROTATING_POOLS, proxyBadgeInfo } from './proxyBadge'
  import {
    badgeFor,
    canProbeRow,
    probeOutcomeFrom,
    probeOutcomeFromError,
    testingStatus,
    type ProbeStatus
  } from './connectionProbe'
  import EditConnectionModal, { type ConnectionUpdate } from './EditConnectionModal.svelte'
  import ApplyProxyModal from './ApplyProxyModal.svelte'
  import { cooldownInfo } from './accountCooldown'

  interface Props {
    providerId: string
    providerConnections: ProviderConnection[]
    proxyPools: ProxyPool[]
    activeProxyPools: ProxyPool[]
    settings: Settings | null
    isOAuth: boolean
    isCompatibleNode: boolean
    isLeaseProvider: boolean
    hasDualAuthModes: boolean
    oauthButtonLabel: string
    apiKeyButtonLabel: string
    isFreebuff: boolean
    isAuthorizingFreebuff: boolean
    freebuffSessions: Record<string, FreebuffSessionStatusResponse>
    onRefresh: () => void
    onAddOAuth: () => void
    onAddKey: () => void
    onFreebuffAuthorize: () => void
    onCustomHeaders: () => void
    onExportKeys: () => void
    onShare: () => void
    /** Renew the selected OAuth row in place, through the sign-in flow. */
    onReconnectOAuth: (conn: ProviderConnection) => void
    onSelectFreebuffAccount: (connId: string) => void
    onStrategiesChange: (strategies: Settings['providerStrategies']) => void
  }

  const UNSUPPORTED = 'Provider test not supported'

  let {
    providerId,
    providerConnections,
    proxyPools,
    activeProxyPools,
    settings,
    isOAuth,
    isCompatibleNode,
    isLeaseProvider,
    hasDualAuthModes,
    oauthButtonLabel,
    apiKeyButtonLabel,
    isFreebuff,
    isAuthorizingFreebuff,
    freebuffSessions,
    onRefresh,
    onAddOAuth,
    onAddKey,
    onFreebuffAuthorize,
    onCustomHeaders,
    onExportKeys,
    onShare,
    onReconnectOAuth,
    onSelectFreebuffAccount,
    onStrategiesChange,
  }: Props = $props()

  let isDeepSeekWeb = $derived(providerId === 'deepseek-web')
// Only the authorization-code sign-in flow can renew a row in place: the
// exchange verifies the signed-in account against the stored one and rewrites
// the same row. An API-key row, a device-code flow or a manual import has no
// account identity to check, so Reconnect stays unavailable there.
let supportsReconnect = $derived(
  (providerId === 'gemini-cli' || providerId === 'iflow') && !isCompatibleNode
)

  let renewingConnId = $state<string | null>(null)
  let isLeaseConnecting = $state(false)
  let leaseError = $state('')

  // One-by-One Health Check state
  // ONE_BY_ONE_DELAY_MS mirrors upstream: a pause between connections so a
  // provider is not hit with back-to-back probes.
  const ONE_BY_ONE_DELAY_MS = 1000
  let isTestingOneByOne = $state(false)
  let isStoppingOneByOne = $state(false)
  let isStopTesting = $state(false)
  let oneByOneCurrentId = $state<string | null>(null)
  let oneByOneSummary = $state<
    { total: number; completed: number; passed: number; failed: number; stopped: boolean } | null
  >(null)
  // Written by both the sweep and the per-row refresh (PR #196); the shared
  // ProbeStatus keeps those two writers from drifting apart.
  let oneByOneStatuses = $state<Record<string, ProbeStatus>>({})

  // Rows that need attention. A probe still in flight does not count, so a
  // filtered row does not vanish while Test all is running.
  function isFailing(c: ProviderConnection): boolean {
    if (isBannedConnection(c)) return false
    const probe = oneByOneStatuses[c.id]
    const done = probe?.state === 'success' || probe?.state === 'failed' ? probe : undefined
    const lastErr = normalizeLastError(c.lastError || done?.error) || ''
    if (lastErr === UNSUPPORTED) return false
    return badgeFor(done, c.testStatus, lastErr) === 'error' || (!done && isConnectionError(c))
  }

  function rowState(c: ProviderConnection) {
    const probe = oneByOneStatuses[c.id]
    if (probe?.state === 'queued' || probe?.state === 'testing') return probe.state
    if (isBannedConnection(c)) return 'banned'
    if (isFailing(c)) return 'failing'
    if (c.isActive !== 1) return 'off'
    return probe?.state === 'success' || c.testStatus === 'active' || c.testStatus === 'passed' ? 'working' : 'untested'
  }

  const STATES = {
    queued: { label: 'Queued', icon: 'schedule', tone: 'text-text-muted' },
    testing: { label: 'Testing', icon: 'progress_activity', tone: 'text-text-muted' },
    banned: { label: 'Banned', icon: 'block', tone: 'text-danger' },
    failing: { label: 'Failing', icon: 'error', tone: 'text-danger' },
    off: { label: 'Off', icon: 'pause_circle', tone: 'text-text-muted' },
    working: { label: 'Working', icon: 'check', tone: 'text-success' },
    untested: { label: 'Not tested', icon: 'remove', tone: 'text-text-muted' },
  }

  let failingOnly = $state(false)
  let failingCount = $derived(providerConnections.filter(isFailing).length)
  let bannedCount = $derived(providerConnections.filter(isBannedConnection).length)
  let shownConnections = $derived(
    failingOnly
      ? providerConnections.filter((c) => isBannedConnection(c) || isFailing(c))
      : providerConnections
  )
  let positions = $derived(new Map(providerConnections.map((c, i) => [c.id, i])))

  // Quota & Cooldown tracking state
  let connectionQuotas = $state<Record<string, ConnectionUsageResponse>>({})
  let currentTime = $state(Date.now())

  let isRoundRobin = $state(false)
  let stickyLimit = $state('1')
  let isSavingStrategy = $state(false)
  // An empty object is the placeholder before the settings request answers.
  let settingsLoaded = $derived(!!settings && Object.keys(settings).length > 0)

  // Selection state. Only rows on screen count, whatever the id list holds.
  let selectedConnIds = $state<string[]>([])
  let selectedIdSet = $derived(new Set(selectedConnIds))
  let selectedShown = $derived(shownConnections.filter((c) => selectedIdSet.has(c.id)))
  let isAllSelected = $derived(
    shownConnections.length > 0 && selectedShown.length === shownConnections.length
  )

  // The rows the open delete dialog names; exactly these are deleted.
  let pendingDelete = $state<ProviderConnection[]>([])
  let isDeleting = $state(false)

  // Row UI state
  let proxyPickerConn = $state<ProviderConnection | null>(null)
  let updatingProxyConnId = $state<string | null>(null)
  let showAddChoice = $state(false)

  let showApplyProxyModal = $state(false)
  // Non-null while a reorder request is in flight; Move up/down disable on it
  // so a second click cannot fire a swap computed from a stale list.
  let reorderingConnId = $state<string | null>(null)

  // The connection whose Edit Connection modal is open; null when closed. The
  // modal owns its own fields and payload (issue #158).
  let editingConnection = $state<ProviderConnection | null>(null)

  $effect(() => {
    void providerId
    untrack(() => {
      selectedConnIds = []
      failingOnly = false
      pendingDelete = []
      oneByOneSummary = null
      proxyPickerConn = null
      showAddChoice = false
      showApplyProxyModal = false
      editingConnection = null
      leaseError = ''
    })
  })

  function openAppeal(url: string) {
    window.open(url, '_blank', 'noopener,noreferrer')
  }

  onMount(() => {
    let timer: ReturnType<typeof setInterval> | undefined
    const tick = () => {
      if (!document.hidden) currentTime = Date.now()
    }
    const resume = () => {
      clearInterval(timer)
      timer = undefined
      if (!document.hidden) {
        tick()
        timer = setInterval(tick, 1000)
      }
    }
    if (!document.hidden) timer = setInterval(tick, 1000)
    document.addEventListener('visibilitychange', resume)
    return () => {
      clearInterval(timer)
      document.removeEventListener('visibilitychange', resume)
    }
  })

  // Quotas are read once per account, and again only when the set of accounts
  // changes: the page polls the connection list, and a read can go upstream.
  let accountIds = $derived(providerConnections.map((c) => c.id).sort().join('\n'))
  $effect(() => {
    const ids = accountIds ? accountIds.split('\n') : []
    untrack(() => {
      const live = new Set(ids)
      for (const id of Object.keys(connectionQuotas)) {
        if (!live.has(id)) delete connectionQuotas[id]
      }
      for (const id of ids) {
        api.getConnectionUsage(id).then((usage) => {
          if (usage && !usage.error) {
            connectionQuotas[id] = usage
          }
        }).catch(() => {})
      }
    })
  })

  // Round-robin is a provider setting: mirror it when the settings object
  // arrives, then save through the parent so its copy stays current.
  $effect(() => {
    const strategy = settings?.providerStrategies?.[providerId]
    isRoundRobin = strategy?.fallbackStrategy === 'round-robin'
    stickyLimit = String(strategy?.stickyRoundRobinLimit ?? 1)
  })

  // Strategy saves. The server replaces the whole providerStrategies key, so
  // the other providers' entries are read fresh before every write.
  async function saveProviderStrategy(fallback: 'round-robin' | null, sticky: string) {
    if (!settingsLoaded) return
    isSavingStrategy = true
    const id = providerId
    try {
      const updated: Record<string, ProviderStrategyConfig> = { ...(await api.getSettings()).providerStrategies }
      const entry: ProviderStrategyConfig = { ...updated[id] }
      if (fallback === 'round-robin') {
        // Upstream saves `Number(sticky) || 3`.
        entry.fallbackStrategy = 'round-robin'
        entry.stickyRoundRobinLimit = Number(sticky) || 3
      } else {
        delete entry.fallbackStrategy
        delete entry.stickyRoundRobinLimit
      }
      // The entry also holds the proxy and model assignment keys; keep those.
      if (Object.keys(entry).length > 0) updated[id] = entry
      else delete updated[id]
      await api.updateSettings({ providerStrategies: updated })
      onStrategiesChange(updated)
    } catch (err) {
      isRoundRobin = settings?.providerStrategies?.[id]?.fallbackStrategy === 'round-robin'
      alert(`Saving the account order failed: ${err instanceof Error ? err.message : String(err)}`)
    } finally {
      isSavingStrategy = false
    }
  }

  async function handleOrderChange(event: Event) {
    isRoundRobin = (event.currentTarget as HTMLSelectElement).value === 'turns'
    await saveProviderStrategy(isRoundRobin ? 'round-robin' : null, stickyLimit || '1')
  }

  async function handleStickyLimitChange() {
    if (isRoundRobin) {
      await saveProviderStrategy('round-robin', stickyLimit)
    }
  }

  // Selection handlers
  function toggleSelectAll() {
    selectedConnIds = isAllSelected ? [] : shownConnections.map((c) => c.id)
  }

  function toggleSelect(id: string) {
    if (selectedIdSet.has(id)) {
      selectedConnIds = selectedConnIds.filter((x) => x !== id)
    } else {
      selectedConnIds = [...selectedConnIds, id]
    }
  }

  function toggleFailingOnly() {
    failingOnly = !failingOnly
    selectedConnIds = []
  }

  async function confirmDelete() {
    isDeleting = true
    let failed = 0
    for (const c of pendingDelete) {
      try {
        await api.deleteConnection(c.id)
      } catch (e) {
        console.error('Error deleting connection:', e)
        failed++
      }
    }
    isDeleting = false
    pendingDelete = []
    selectedConnIds = []
    onRefresh()
    if (failed > 0) {
      alert(`Deleted with ${failed} failed request(s).`)
    }
  }

  // One-by-One Health Test (upstream handleRunOneByOneTest): sequential probes
  // with a pause between them, a live summary, and a cooperative stop.
  async function runOneByOneTest() {
    // A snapshot: the page polls the list, and the run covers the rows shown now.
    const targets = shownConnections
    const startedFor = providerId
    if (isTestingOneByOne || targets.length === 0) return

    const queued: Record<string, { state: 'queued' | 'testing' | 'success' | 'failed'; error?: string | null }> = {}
    for (const c of targets) {
      queued[c.id] = { state: 'queued', error: null }
    }

    isStopTesting = false
    isStoppingOneByOne = false
    oneByOneCurrentId = null
    oneByOneStatuses = queued
    oneByOneSummary = {
      total: targets.length,
      completed: 0,
      passed: 0,
      failed: 0,
      stopped: false
    }
    isTestingOneByOne = true

    let passed = 0
    let failed = 0

    try {
      for (let index = 0; index < targets.length; index += 1) {
        if (providerId !== startedFor) break
        if (isStopTesting) {
          oneByOneSummary = {
            total: targets.length,
            completed: index,
            passed,
            failed,
            stopped: true
          }
          break
        }

        const conn = targets[index]
        oneByOneCurrentId = conn.id
        oneByOneStatuses = { ...oneByOneStatuses, [conn.id]: testingStatus() }

        try {
          const res = await api.testConnection(conn.id)
          if (res?.valid) {
            passed += 1
          } else {
            failed += 1
          }
          oneByOneStatuses = { ...oneByOneStatuses, [conn.id]: probeOutcomeFrom(res) }
        } catch (err) {
          failed += 1
          oneByOneStatuses = { ...oneByOneStatuses, [conn.id]: probeOutcomeFromError(err) }
        }

        if (providerId !== startedFor) break
        oneByOneSummary = {
          total: targets.length,
          completed: index + 1,
          passed,
          failed,
          stopped: false
        }

        if (index < targets.length - 1) {
          await new Promise((r) => setTimeout(r, ONE_BY_ONE_DELAY_MS))
        }
      }
    } finally {
      oneByOneCurrentId = null
      isTestingOneByOne = false
      isStoppingOneByOne = false
      isStopTesting = false
      onRefresh()
    }
  }

  function stopOneByOneTest() {
    if (!isTestingOneByOne) return
    isStopTesting = true
    isStoppingOneByOne = true
  }

  // Per-row refresh: probe one account straight from its row instead of
  // opening the edit modal. Reuses the one-by-one badge state so the row
  // shows the live testing/success/failed indicator for free.
  async function refreshOneConnection(conn: ProviderConnection) {
    if (!canProbeRow(isTestingOneByOne, oneByOneStatuses[conn.id])) return
    oneByOneStatuses = { ...oneByOneStatuses, [conn.id]: testingStatus() }
    try {
      const res = await api.testConnection(conn.id)
      oneByOneStatuses = { ...oneByOneStatuses, [conn.id]: probeOutcomeFrom(res) }
    } catch (err) {
      oneByOneStatuses = { ...oneByOneStatuses, [conn.id]: probeOutcomeFromError(err) }
    } finally {
      onRefresh()
    }
  }

  /**
   * Renew one DeepSeek Web connection's credential.
   *
   * A browser opens and waits for the sign-in, so the operator has to be
   * there for it. The credential that comes back is written to the row, so
   * there is nothing to paste.
   */
  async function renewDeepSeekCredential(conn: ProviderConnection) {
    if (renewingConnId) return
    renewingConnId = conn.id
    try {
      await api.renewDeepSeekCredential(conn.id)
      alert('The credential was renewed.')
      onRefresh()
    } catch (err) {
      alert(`The renewal failed: ${err instanceof Error ? err.message : String(err)}`)
    } finally {
      renewingConnId = null
    }
  }

  // Priority reordering.
  // Single server-side transactional call instead of two independent PUTs:
  // a partial failure between those two writes left two rows sharing a
  // priority, and a stable sort over tied priorities made every later click a
  // literal no-op. The in-flight flag also stops a second click from firing a
  // swap computed from the same stale list.
  async function movePriority(conn: ProviderConnection, direction: 'up' | 'down') {
    if (reorderingConnId) return
    reorderingConnId = conn.id
    try {
      await api.reorderConnection(conn.id, direction)
      onRefresh()
    } catch (err) {
      alert(`Reorder failed: ${err instanceof Error ? err.message : String(err)}`)
    } finally {
      reorderingConnId = null
    }
  }

  // Single connection toggling
  async function toggleConnectionActive(conn: ProviderConnection) {
    try {
      await api.updateConnection(conn.id, { isActive: conn.isActive === 1 ? 0 : 1 })
      onRefresh()
    } catch (err) {
      alert(`Toggle failed: ${err instanceof Error ? err.message : String(err)}`)
    }
  }

  // Per-row proxy badge (upstream ConnectionRow) — see proxyBadge.ts.
  function proxyBadgeFor(conn: ProviderConnection) {
    return proxyBadgeInfo(conn, proxyPools)
  }

  // Proxy assignment
  // The payload carries the binding in both places: upstream stores it under
  // providerSpecificData.proxyPoolId, while this backend's proxy resolver reads
  // the top-level field.
  function proxyAssignmentPayload(poolId: string | null) {
    return {
      proxyPoolId: poolId,
      providerSpecificData: { proxyPoolId: poolId }
    }
  }

  async function assignProxyPool(conn: ProviderConnection, poolId: string | null) {
    proxyPickerConn = null
    updatingProxyConnId = conn.id
    try {
      await api.updateConnection(conn.id, proxyAssignmentPayload(poolId))
      onRefresh()
    } catch (err) {
      alert(`Failed to update proxy: ${err instanceof Error ? err.message : String(err)}`)
    } finally {
      updatingProxyConnId = null
    }
  }

  function poolIdOf(conn: ProviderConnection): string | null {
    const id = (conn.providerSpecificData as Record<string, unknown> | undefined)?.proxyPoolId
    return typeof id === 'string' && id ? id : null
  }

  function proxyName(conn: ProviderConnection): string {
    const id = poolIdOf(conn)
    if (!id) return proxyBadgeFor(conn).hasAnyProxy ? 'legacy' : 'none'
    return ROTATING_POOLS.find((p) => p.id === id)?.name ?? proxyPools.find((p) => p.id === id)?.name ?? 'missing'
  }

  // Edit connection modal. Every field, the probe and the payload live in
  // EditConnectionModal; this only decides when it opens and who refreshes.
  function openEditConnection(conn: ProviderConnection) {
    editingConnection = conn
  }

  async function saveEditingConnection(payload: ConnectionUpdate) {
    if (!editingConnection) return
    await api.updateConnection(editingConnection.id, payload)
    editingConnection = null
    onRefresh()
  }

  // MiniMax Code lease: probe the desktop broker, then create a connection
  // that borrows its sign-in. The broker's own code is shown verbatim, so an
  // operator is told to sign in to the desktop app rather than "something
  // went wrong".
  async function handleLeaseConnect() {
    isLeaseConnecting = true
    leaseError = ''
    try {
      const status = await api.minimaxLeaseStatus(providerId)
      if (!status.found) {
        leaseError = status.message || 'Could not reach the MiniMax Code desktop app'
        return
      }
      const res = await api.minimaxLeaseConnect(providerId)
      if (!res.success) {
        leaseError = 'Could not create the lease connection'
        return
      }
      showAddChoice = false
      onRefresh()
    } catch (err) {
      leaseError = err instanceof Error ? err.message : 'Could not reach the MiniMax Code desktop app'
    } finally {
      isLeaseConnecting = false
    }
  }
  // The second line shows the email when the stored name differs from it,
  // otherwise the displayName when that differs. The Qoder device flow stores
  // name === email, so the displayName is what upstream shows underneath.
  function secondaryConnLabel(c: {
    name?: string | null
    email?: string | null
    displayName?: string | null
  }): string {
    const name = c.name?.trim() ?? ''
    const email = c.email?.trim() ?? ''
    const display = c.displayName?.trim() ?? ''
    if (name && email && name !== email) return email
    if (name && display && name !== display) return display
    return ''
  }

  function accountName(c: ProviderConnection): string {
    return formatEmailLabel(c.name || c.email || (c.authType === 'oauth' ? 'OAuth Account' : 'API Key Slot'), $emailPrivacy)
  }

  // Every way this provider takes a new account. One way runs directly, two
  // open a choice. Compatible nodes add keys from their details card.
  let addChoices = $derived.by(() => {
    if (isCompatibleNode) return []
    if (providerId === 'freebuff') return [{ label: 'Authorize Freebuff CLI', icon: 'vpn_key', run: onFreebuffAuthorize }]
    if (providerId === 'kiro') return [{ label: 'Connect Kiro', icon: 'login', run: onAddOAuth }]
    if (providerId === 'antigravity' || providerId === 'agy-acp') {
      return [{ label: 'Connect Google Account', icon: 'login', run: onAddOAuth }]
    }
    if (isLeaseProvider) {
      return [
        { label: 'Sign In', icon: 'login', run: onAddOAuth },
        { label: 'Use Desktop App', icon: 'desktop_windows', run: handleLeaseConnect },
      ]
    }
    if (hasDualAuthModes) {
      return [
        { label: oauthButtonLabel, icon: 'lock', run: onAddOAuth },
        { label: apiKeyButtonLabel, icon: 'key', run: onAddKey },
      ]
    }
    return [{ label: 'Add Connection', icon: 'add', run: onAddOAuth }]
  })

  function addAccount() {
    if (addChoices.length === 1) addChoices[0].run()
    else showAddChoice = true
  }

  function pickAddChoice(run: () => void) {
    // The desktop lease stays on screen to report its own error.
    if (run !== handleLeaseConnect) showAddChoice = false
    run()
  }
</script>

<section class="min-w-0" aria-labelledby="accounts-heading">
  <div class="mb-3 flex flex-wrap items-center justify-between gap-2">
    <div class="flex items-baseline gap-2">
      <h2 id="accounts-heading" class="text-base font-semibold text-text-main">Accounts</h2>
      {#if providerConnections.length > 0}
        <p class="text-xs text-text-muted">
          {providerConnections.length}{failingCount ? `, ${failingCount} failing` : ''}{bannedCount ? `, ${bannedCount} banned` : ''}
        </p>
      {/if}
    </div>

    {#if selectedShown.length > 0 && !isTestingOneByOne}
      <div class="flex flex-wrap items-center gap-2 rounded-control bg-strip px-3 py-1 text-xs text-on-strip" role="toolbar" aria-label="Selected accounts">
        <span class="font-medium" aria-live="polite">{selectedShown.length} selected</span>
        <button type="button" class="inline-flex h-10 items-center gap-1.5 rounded-control px-2 font-medium hover:underline sm:h-8" onclick={() => (pendingDelete = selectedShown)}>
          <span class="material-symbols-outlined text-[18px]" aria-hidden="true">delete</span>
          Delete
        </button>
        <button type="button" class="inline-flex h-10 items-center rounded-control px-2 hover:underline sm:h-8" onclick={() => (selectedConnIds = [])}>
          Clear
        </button>
      </div>
    {:else}
      <div class="flex flex-wrap items-center gap-2">
        <select
          aria-label="Account order"
          value={isRoundRobin ? 'turns' : 'order'}
          disabled={!settingsLoaded || isSavingStrategy}
          title={settingsLoaded ? undefined : 'Settings are not loaded yet'}
          onchange={handleOrderChange}
          class="h-10 rounded-control border border-border bg-surface px-2 text-xs font-medium text-text-main disabled:cursor-not-allowed disabled:opacity-50 sm:h-8"
        >
          <option value="order">Used in order</option>
          <option value="turns">Take turns</option>
        </select>
        {#if isRoundRobin}
          <label class="flex items-center gap-1.5 text-xs text-text-muted">
            Requests per turn
            <input
              type="number"
              min="1"
              bind:value={stickyLimit}
              onchange={handleStickyLimitChange}
              disabled={!settingsLoaded || isSavingStrategy}
              class="h-10 w-16 rounded-control border border-field bg-surface px-2 text-xs text-text-main sm:h-8"
            />
          </label>
        {/if}

        {#if isTestingOneByOne}
          <Button variant="outline" size="sm" icon="stop" disabled={isStoppingOneByOne} onclick={stopOneByOneTest}>
            {isStoppingOneByOne ? 'Stopping...' : 'Stop test'}
          </Button>
        {:else}
          <Button variant="outline" size="sm" icon="science" disabled={shownConnections.length === 0} onclick={runOneByOneTest}>
            {failingOnly ? 'Test shown' : 'Test all'}
          </Button>
        {/if}

        {#if addChoices.length > 0}
          <Button size="sm" icon="add" disabled={providerId === 'freebuff' && isAuthorizingFreebuff} onclick={addAccount}>
            {providerId === 'freebuff' && isAuthorizingFreebuff ? 'Polling authorization...' : 'Add account'}
          </Button>
        {/if}

        <div class="[&_button]:h-10 [&_button]:w-10 sm:[&_button]:h-8 sm:[&_button]:w-9">
          <Menu label="Account actions" triggerIcon="more_horiz" hideLabel iconOnly>
            <MenuItem label="Show failing or banned only" icon="filter_list" checkbox pressed={failingOnly} onSelect={toggleFailingOnly} />
            <MenuItem label="Hide emails" icon="visibility_off" checkbox pressed={$emailPrivacy} onSelect={() => emailPrivacy.toggle()} />
            {#if providerConnections.length > 0 && proxyPools.length > 0}
              <MenuItem label="Proxy for all accounts" icon="lan" onSelect={() => (showApplyProxyModal = true)} />
            {/if}
            <MenuItem label="Custom headers" icon="tune" onSelect={onCustomHeaders} />
            {#if providerConnections.length > 0 && !isCompatibleNode}
              <MenuItem label="Export keys" icon="download" onSelect={onExportKeys} />
              <MenuItem label="Share" icon="link" onSelect={onShare} />
            {/if}
          </Menu>
        </div>
      </div>
    {/if}
  </div>

  {#if oneByOneSummary}
    <p class="mb-2 flex flex-wrap gap-x-3 text-xs text-text-muted" role="status">
      <span>Total: {oneByOneSummary.total}</span>
      <span>Completed: {oneByOneSummary.completed}</span>
      <span>Passed: {oneByOneSummary.passed}</span>
      <span>Failed: {oneByOneSummary.failed}</span>
      {#if oneByOneSummary.stopped}
        <span class="text-warning">Stopped</span>
      {/if}
      {#if isTestingOneByOne && oneByOneCurrentId}
        <span>
          Running: {formatEmailLabel(providerConnections.find((conn) => conn.id === oneByOneCurrentId)?.name || oneByOneCurrentId, $emailPrivacy)}
        </span>
      {/if}
    </p>
  {/if}

  {#if shownConnections.length === 0}
    <div class="flex flex-wrap items-center gap-3 rounded-panel border border-border-subtle bg-surface p-4 text-sm text-text-muted">
      <span class="material-symbols-outlined text-[18px]" aria-hidden="true">{isOAuth ? 'lock' : 'key'}</span>
      {#if providerConnections.length === 0}
        <div>
          <p>No accounts yet</p>
          {#if hasDualAuthModes}
            <p class="text-xs">Choose {oauthButtonLabel} or {apiKeyButtonLabel}.</p>
          {/if}
        </div>
      {:else}
        <p>No failing or banned accounts.</p>
        <Button variant="outline" size="sm" onclick={toggleFailingOnly}>Show all</Button>
      {/if}
    </div>
  {:else}
    <div class="max-h-[500px] overflow-y-auto rounded-panel border border-border-subtle bg-surface">
      <table class="w-full table-fixed text-left">
        <thead class="border-b border-border-subtle text-2xs text-text-muted">
          <tr>
            <th scope="col" class="w-10">
              <label class="flex h-10 w-10 cursor-pointer items-center justify-center sm:h-8">
                <input
                  type="checkbox"
                  aria-label="Select all accounts"
                  checked={isAllSelected}
                  indeterminate={selectedShown.length > 0 && !isAllSelected}
                  onchange={toggleSelectAll}
                  class="h-4 w-4 cursor-pointer"
                />
              </label>
            </th>
            <th scope="col" class="w-8 font-medium"><span class="sr-only">Priority</span></th>
            <th scope="col" class="font-medium">Account</th>
            <th scope="col" class="w-8 font-medium sm:w-28"><span class="sr-only sm:not-sr-only">Status</span></th>
            <th scope="col" class="w-10 font-medium"><span class="sr-only">Actions</span></th>
            <th scope="col" class="w-12 font-medium"><span class="sr-only">On or off</span></th>
          </tr>
        </thead>
        <tbody class="divide-y divide-border-subtle">
          {#each shownConnections as conn (conn.id)}
            {@const position = positions.get(conn.id) ?? 0}
            {@const status = oneByOneStatuses[conn.id]}
            {@const kind = rowState(conn)}
            {@const view = STATES[kind]}
            {@const specificData = conn.providerSpecificData as Record<string, unknown> | undefined}
            {@const proxyBadge = proxyBadgeFor(conn)}
            {@const lastErr = normalizeLastError(conn.lastError || status?.error) || ''}
            {@const showError = lastErr && lastErr !== UNSUPPORTED}
            {@const cooldown = cooldownInfo(conn, connectionQuotas[conn.id], currentTime)}
            <tr class="hover:bg-surface-2">
              <td>
                <label class="flex h-10 w-10 cursor-pointer items-center justify-center">
                  <input
                    type="checkbox"
                    aria-label="Select {accountName(conn)}"
                    checked={selectedIdSet.has(conn.id)}
                    onchange={() => toggleSelect(conn.id)}
                    class="h-4 w-4 cursor-pointer"
                  />
                </label>
              </td>
              <td class="text-xs tabular-nums text-text-muted">{conn.priority ?? position + 1}</td>
              <td class="min-w-0 py-1.5 pr-2">
                <p class="truncate text-sm font-medium text-text-main" title={accountName(conn)}>{accountName(conn)}</p>
                <div class="flex min-w-0 flex-wrap items-center gap-x-2 text-xs text-text-muted">
                  {#if secondaryConnLabel(conn)}
                    <span class="max-w-full truncate">{formatEmailLabel(secondaryConnLabel(conn), $emailPrivacy)}</span>
                  {/if}
                  <span>{conn.authType === 'oauth' ? 'OAuth' : 'API key'}</span>
                  {#if providerId === 'mistral'}
                    {#if specificData?.usageLane === 'vibe' || conn.name?.toLowerCase().includes('vibe')}
                      <span>Vibe Code</span>
                    {:else if specificData?.usageLane === 'api' || conn.name?.toLowerCase().includes('api')}
                      <span>API pay as you go</span>
                    {/if}
                  {/if}
                  {#if providerId === 'codex'}
                    {@const codexPlan = planLabel(typeof specificData?.chatgptPlanType === 'string' ? specificData.chatgptPlanType : null)}
                    {#if codexPlan}
                      <span data-codex-plan-badge title="ChatGPT plan this connection is seated on">{codexPlan}</span>
                    {/if}
                  {/if}
                  {#if isFreebuff}
                    {@const fbSess = freebuffSessions[conn.id]}
                    {@const boundModel = fbSess?.currentModel || (specificData?.freebuffModel as string) || (specificData?.assignedModel as string)}
                    {#if fbSess?.status === 'active' || boundModel}
                      <span class="max-w-full truncate" title="Active session bound to {boundModel}">Session: <span class="font-mono">{boundModel}</span></span>
                    {:else if fbSess?.status === 'queued'}
                      <span title="Waiting in queue">Session queued</span>
                    {:else if fbSess?.status === 'banned'}
                      <span class="text-danger">Session banned</span>
                    {:else if fbSess}
                      <span title="No active session held">No session</span>
                    {/if}
                  {/if}
                  {#if updatingProxyConnId === conn.id}
                    <span>Updating proxy...</span>
                  {:else if proxyBadge.hasAnyProxy}
                    <span class="max-w-full truncate {proxyBadge.variant === 'success' ? '' : 'text-danger'}" title={proxyBadge.displayText}>{proxyBadge.displayText}</span>
                    {#if proxyBadge.maskedProxyUrl}
                      <code class="max-w-full truncate font-mono text-2xs" title={proxyBadge.maskedProxyUrl}>{proxyBadge.maskedProxyUrl}</code>
                    {/if}
                    {#if proxyBadge.noProxyText}
                      <span class="max-w-full truncate" title={proxyBadge.noProxyText}>no_proxy: {proxyBadge.noProxyText}</span>
                    {/if}
                  {/if}
                  {#if cooldown}
                    <span class={cooldown.isExhausted ? 'text-danger' : 'text-warning'} title={cooldown.title}>{cooldown.label}</span>
                  {/if}
                </div>
                {#if showError}
                  <p
                    class="line-clamp-2 break-words text-xs {kind === 'failing' || kind === 'banned' ? 'text-danger' : 'text-text-muted'}"
                    title={conn.lastErrorModel ? `[${conn.lastErrorModel}] ${lastErr}` : lastErr}
                  >
                    {#if conn.lastErrorModel}<span class="font-mono text-2xs">[{conn.lastErrorModel}]</span>{/if}
                    {lastErr}
                  </p>
                {/if}
              </td>
              <td class="text-xs {view.tone}" title={status?.state === 'success' ? 'last probe passed' : view.label}>
                <span class="flex items-center gap-1">
                  <span class="material-symbols-outlined text-[16px] {kind === 'testing' ? 'animate-spin' : ''}" aria-hidden="true">{view.icon}</span>
                  <span class="sr-only sm:not-sr-only">{view.label}</span>
                </span>
              </td>
              <td>
                <div class="[&_button]:h-10 [&_button]:w-10">
                  <Menu label="Actions for this connection" triggerIcon="more_horiz" hideLabel iconOnly>
                    {#if isFreebuff}
                      <MenuItem label="Manage session" icon="lock_clock" onSelect={() => onSelectFreebuffAccount(conn.id)} />
                    {/if}
                    <MenuItem
                      label="Test"
                      icon="science"
                      disabled={isTestingOneByOne || status?.state === 'testing'}
                      onSelect={() => refreshOneConnection(conn)}
                    />
                    {#if isDeepSeekWeb}
                      <MenuItem label="Renew credential" icon="lock_reset" disabled={renewingConnId === conn.id} onSelect={() => renewDeepSeekCredential(conn)} />
                    {/if}
                    {#if supportsReconnect && conn.authType === 'oauth'}
                      <MenuItem label="Reconnect" icon="sync_lock" onSelect={() => onReconnectOAuth(conn)} />
                    {/if}
                    <MenuItem label="Edit" icon="edit" onSelect={() => openEditConnection(conn)} />
                    <MenuItem label="Proxy: {proxyName(conn)}" icon="lan" disabled={updatingProxyConnId === conn.id} onSelect={() => (proxyPickerConn = conn)} />
                    <!-- A swap can land on a hidden row, so no moving while filtered. -->
                    <MenuItem label="Move up" icon="keyboard_arrow_up" disabled={failingOnly || position === 0 || !!reorderingConnId} onSelect={() => movePriority(conn, 'up')} />
                    <MenuItem label="Move down" icon="keyboard_arrow_down" disabled={failingOnly || position === providerConnections.length - 1 || !!reorderingConnId} onSelect={() => movePriority(conn, 'down')} />
                    {#if appealUrl(conn)}
                      <MenuItem label="Submit appeal" icon="open_in_new" onSelect={() => openAppeal(appealUrl(conn)!)} />
                    {/if}
                    <div class="my-1 border-t border-border-subtle" role="separator"></div>
                    <MenuItem label="Delete" icon="delete" danger onSelect={() => (pendingDelete = [conn])} />
                  </Menu>
                </div>
              </td>
              <td>
                <!-- The label widens the switch's touch target to 40px. -->
                <label class="flex h-10 w-10 cursor-pointer items-center justify-center">
                  <Toggle size="sm" checked={conn.isActive === 1} label="Toggle connection active" onChange={() => toggleConnectionActive(conn)} />
                </label>
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
  {/if}
</section>

<ConfirmModal
  isOpen={pendingDelete.length > 0}
  title={pendingDelete.length === 1 ? 'Delete 1 account' : `Delete ${pendingDelete.length} accounts`}
  message={pendingDelete.length === 1
    ? `Delete "${accountName(pendingDelete[0])}"? This cannot be undone.`
    : `Delete ${pendingDelete.length} selected accounts? This cannot be undone.`}
  confirmText="Delete"
  loading={isDeleting}
  onClose={() => {
    if (!isDeleting) pendingDelete = []
  }}
  onConfirm={confirmDelete}
/>

<Modal isOpen={showAddChoice} title="Add account" size="sm" onClose={() => (showAddChoice = false)}>
  <div class="flex flex-col gap-2">
    {#each addChoices as choice (choice.label)}
      <Button
        variant="outline"
        fullWidth
        icon={choice.icon}
        loading={choice.run === handleLeaseConnect && isLeaseConnecting}
        onclick={() => pickAddChoice(choice.run)}
      >
        {choice.label}
      </Button>
    {/each}
    {#if leaseError}
      <p class="break-words text-xs text-danger" role="alert">{leaseError}</p>
    {/if}
  </div>
</Modal>

<Modal
  isOpen={!!proxyPickerConn}
  title={proxyPickerConn ? `Proxy for ${accountName(proxyPickerConn)}` : 'Proxy'}
  size="sm"
  onClose={() => (proxyPickerConn = null)}
>
  {#if proxyPickerConn}
    {@const conn = proxyPickerConn}
    {#if proxyPools.length === 0}
      <p class="text-sm text-text-muted">No proxy pools available.</p>
      <a href="/dashboard/proxypools" class="mt-2 inline-flex min-h-10 items-center gap-1 text-sm font-medium text-primary hover:underline">
        <span class="material-symbols-outlined text-[18px]" aria-hidden="true">add</span>
        Create proxy pool
      </a>
    {:else}
      {@const current = poolIdOf(conn)}
      <div class="flex flex-col">
        {#each [{ id: null, name: 'None', hint: '', isActive: true }, ...ROTATING_POOLS.map((p) => ({ ...p, isActive: true })), ...proxyPools.map((p) => ({ id: p.id, name: p.name, hint: '', isActive: p.isActive }))] as option (option.id)}
          <button
            type="button"
            aria-pressed={current === option.id}
            title={option.hint || undefined}
            onclick={() => assignProxyPool(conn, option.id)}
            class="flex min-h-10 w-full items-center gap-2 rounded-control px-3 py-2 text-left text-sm hover:bg-surface-2 {current === option.id ? 'font-medium text-primary' : 'text-text-main'}"
          >
            <span class="min-w-0 flex-1 truncate">{option.name}</span>
            {#if !option.isActive}<span class="text-2xs text-text-muted">(inactive)</span>{/if}
            {#if current === option.id}<span class="material-symbols-outlined text-[16px]" aria-hidden="true">check</span>{/if}
          </button>
        {/each}
      </div>
    {/if}
  {/if}
</Modal>

<ApplyProxyModal
  bind:show={showApplyProxyModal}
  {providerConnections}
  {proxyPools}
  {activeProxyPools}
  {onRefresh}
  {proxyAssignmentPayload}
/>

<!-- Edit Connection Modal -->
{#if editingConnection}
  <EditConnectionModal
    connection={editingConnection}
    onClose={() => (editingConnection = null)}
    onSave={saveEditingConnection}
    onSaveError={(message) => alert(message)}
  />
{/if}
