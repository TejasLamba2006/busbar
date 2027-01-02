<script lang="ts">
  import Button from '../../lib/ui/Button.svelte'
  import type {
    FreebuffSessionStatusResponse,
    FreebuffSessionSwitchResponse,
  } from '../../api/client'

  interface ModelOption {
    id: string
    name: string
  }

  export interface ConnectionOption {
    id: string
    name: string
    isActive: boolean
    currentModel?: string
    status?: string
  }

  interface Props {
    session: FreebuffSessionStatusResponse | null
    isLoading: boolean
    expiresInMin: number | null
    onRefresh: () => void
    /** Selectable models. Switching ends the current session and re-admits. */
    models?: ModelOption[]
    onSwitch?: (model: string) => Promise<FreebuffSessionSwitchResponse>
    /** Available Freebuff connections so user can manage session per account. */
    connections?: ConnectionOption[]
    selectedConnectionId?: string
    onSelectConnection?: (id: string) => void
  }

  let {
    session,
    isLoading,
    expiresInMin,
    onRefresh,
    models = [],
    onSwitch,
    connections = [],
    selectedConnectionId,
    onSelectConnection,
  }: Props = $props()

  let selectedModel = $state('')
  let isSwitching = $state(false)
  let switchError = $state('')
  let refundNotice = $state('')

  let status = $derived(session?.status ?? 'none')
  let activeModel = $derived(session?.currentModel ?? '')
  let isActive = $derived(status === 'active' && activeModel !== '')
  // A blocked region still reports an active session, so the warning has to be
  // read off the payload rather than inferred from the status.
  let countryBlocked = $derived(!!session?.countryBlockReason || status === 'country_blocked')

  // Follow the server: a session that changed model elsewhere must not leave a
  // stale pick in the dropdown.
  $effect(() => {
    selectedModel = activeModel
  })

  let switchModel = $derived(selectedModel.trim())
  let canSwitch = $derived(
    !!onSwitch && switchModel !== '' && switchModel !== activeModel && !isSwitching
  )
  let actionLabel = $derived(isActive ? 'Switch model' : 'Start session')

  let showDetails = $state(false)
  // A flagged region is a warning, not a failure: Freebuff runs most of the world
  // on limited access and the flag does not by itself refuse a turn.
  let warning = $derived(
    countryBlocked && status !== 'banned'
      ? 'Region flagged: this account has limited access, so some requests can be refused.'
      : '',
  )

  let headline = $derived.by(() => {
    if (!session && isLoading) return 'Checking session…'
    switch (status) {
      case 'active':
        return 'Active session'
      case 'queued':
        return 'Waiting in queue'
      case 'unauthorized':
        return 'Session token rejected'
      case 'banned':
        return 'Account banned'
      case 'country_blocked':
        return 'Region flagged'
      default:
        return 'No active session'
    }
  })

  let detail = $derived.by(() => {
    if (!session && isLoading) return 'Asking Freebuff for this account’s session.'
    switch (status) {
      case 'active':
        return 'One model per session, for an hour. Switching ends it and starts a new one.'
      case 'queued':
        return 'Freebuff put this account in the waiting room for the selected model. Refresh to check again.'
      case 'unauthorized':
        return 'Freebuff rejected this account’s token. Re-connect the account, or pick another one from the connections list.'
      case 'banned':
        return 'Freebuff banned this account. Add a different account: re-authenticating this one will not help.'
      case 'country_blocked':
        return 'Freebuff does not serve this region for this account.'
      default:
        return 'The first request starts one and keeps that model for an hour.'
    }
  })

  let sessionsUsed = $derived.by(() => {
    const limit = session?.rateLimit?.limit
    if (typeof limit !== 'number' || limit <= 0) return null
    const used = session?.rateLimit?.recentCount ?? 0
    const pool = session?.rateLimit?.poolLabel ? `${session.rateLimit.poolLabel} ` : ''
    return `${pool}${used}/${limit} sessions used`
  })

  let freebucksBalance = $derived(
    typeof session?.freebucks?.balance === 'number' ? session.freebucks.balance : null
  )

  async function handleSwitch() {
    if (!onSwitch || !canSwitch) return
    isSwitching = true
    switchError = ''
    refundNotice = ''
    try {
      const res = await onSwitch(switchModel)
      if (res.switched === false) {
        refundNotice = `Already on ${switchModel}.`
      } else if (res.freebucksRefund && res.freebucksRefund > 0) {
        refundNotice = `Ended your previous session: ${res.freebucksRefund} Freebucks refunded. Now on ${res.currentModel}.`
      } else {
        refundNotice = isActive
          ? `Ended your previous session and switched to ${res.currentModel}.`
          : `Session started on ${res.currentModel}.`
      }
    } catch (err) {
      switchError = err instanceof Error ? err.message : String(err)
    } finally {
      isSwitching = false
    }
  }
</script>

<div class="rounded-control border border-border-subtle bg-surface-2 px-3 py-2 text-xs">
  <div class="flex flex-wrap items-center gap-2">
    <span class="material-symbols-outlined text-[18px] text-text-muted" aria-hidden="true">{isActive ? 'lock' : 'lock_open'}</span>
    <div class="min-w-0 flex-1 basis-56">
      <p class="font-semibold text-text-main">
        {headline}{#if isActive}: <span class="font-mono break-all">{activeModel}</span>{/if}
        {#if isActive && expiresInMin !== null}
          <span class="font-normal text-text-muted">({expiresInMin > 0 ? `expires in ${expiresInMin} min` : 'expires soon'})</span>
        {/if}
      </p>
      <p class="{status === 'banned' ? 'text-red-600 dark:text-red-400' : status === 'unauthorized' ? 'text-amber-700 dark:text-amber-400' : 'text-text-muted'}">
        {detail}
        {[
          connections.length > 1 ? null : session?.connectionName,
          session?.accessTier,
          sessionsUsed,
          freebucksBalance === null ? null : `${freebucksBalance} Freebucks`,
          countryBlocked ? null : session?.countryCode,
        ]
          .filter(Boolean)
          .join(' · ')}
      </p>
    </div>
    {#if connections.length > 1}
      <select
        aria-label="Freebuff account"
        value={selectedConnectionId}
        onchange={(e) => onSelectConnection?.(e.currentTarget.value)}
        class="h-10 min-w-0 max-w-full rounded-control border border-field bg-surface px-2 text-xs text-text-main sm:h-8"
      >
        {#each connections as conn (conn.id)}
          <option value={conn.id}>
            {conn.name}{conn.currentModel ? ` · ${conn.currentModel.split('/').pop()}` : conn.status === 'banned' ? ' (banned)' : ''}
          </option>
        {/each}
      </select>
    {/if}
    {#if onSwitch && models.length > 0}
      <select
        aria-label="Session model"
        bind:value={selectedModel}
        disabled={isSwitching}
        class="h-10 min-w-0 max-w-full rounded-control border border-field bg-surface px-2 font-mono text-xs text-text-main disabled:opacity-50 sm:h-8"
      >
        <option value="">Choose a model</option>
        {#each models as model (model.id)}
          <option value={model.id}>{model.id}</option>
        {/each}
        {#if activeModel && !models.some((m) => m.id === activeModel)}
          <option value={activeModel}>{activeModel}</option>
        {/if}
      </select>
      <Button size="sm" variant="outline" icon="sync_alt" disabled={!canSwitch} onclick={handleSwitch}>
        {isSwitching ? 'Working…' : actionLabel}
      </Button>
    {/if}
    <button
      type="button"
      aria-label="Refresh session status"
      title="Refresh session status"
      disabled={isLoading}
      onclick={onRefresh}
      class="inline-flex size-10 shrink-0 cursor-pointer items-center justify-center rounded-control text-text-muted hover:bg-surface-3 focus-visible:outline-2 focus-visible:outline-brand-500 sm:size-8"
    >
      <span class="material-symbols-outlined text-[16px] {isLoading ? 'animate-spin' : ''}" aria-hidden="true">restart_alt</span>
    </button>
  </div>

  {#if warning}
    <p class="mt-1 font-medium text-amber-700 dark:text-amber-400">
      {warning}
      <button type="button" class="min-h-10 cursor-pointer underline sm:min-h-0" aria-expanded={showDetails} onclick={() => (showDetails = !showDetails)}>Details</button>
    </p>
    {#if showDetails}
      <p class="mt-1 text-text-muted">
        Region flagged{session?.countryCode ? ` (${session.countryCode})` : ''}: {session?.countryBlockReason ?? 'country_not_allowed'}.
        Only a short list of countries (US, CA, GB, and parts of the EU/APAC) gets Freebuff's full-access tier. Elsewhere the account
        runs on limited access and some requests can be refused.
      </p>
    {/if}
  {/if}
  {#if switchError}
    <p role="alert" class="mt-1 text-red-600 dark:text-red-400">Failed: {switchError}{isActive ? '. The current session is still active.' : ''}</p>
  {/if}
  {#if refundNotice}
    <p role="status" class="mt-1 font-medium text-text-main">{refundNotice}</p>
  {/if}
</div>
