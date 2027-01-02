<script lang="ts">
  // One account: its main line, notes, and the limits that open below it.
  import type { ProviderConnection } from '../../api/client'
  import { copyToClipboard } from '../../lib/clipboard'
  import { formatPlanExpiry, getPlanBadge, planLabel } from '../../lib/planBadge'
  import { emailPrivacy, formatEmailLabel } from '../../lib/privacy'
  import Badge from '../../lib/ui/Badge.svelte'
  import Button from '../../lib/ui/Button.svelte'
  import Menu from '../../lib/ui/Menu.svelte'
  import MenuItem from '../../lib/ui/MenuItem.svelte'
  import Toggle from '../../lib/ui/Toggle.svelte'
  import type { AutoPing } from './autoPing.svelte'
  import { checkinKind, type Checkins } from './checkins.svelte'
  import LimitCell from './LimitCell.svelte'
  import { exhaustion, limitRows } from './limits'
  import QuotaTable from './QuotaTable.svelte'
  import {
    ANTIGRAVITY_AMBIGUOUS_PLAN_TIP,
    filterQuotasByVisibility,
    formatResetTime,
    getCodexResetCreditCount,
    getConnectionLabel,
    getConnectionSecondaryLabel,
    getHiddenQuotaRows,
    getQuotaVisibilityKey,
    isAmbiguousPlan,
    kiroMethodLabel,
    kiroRegion,
    supportsAutoPing,
    type NormalizedQuota,
    type QuotaEntry,
    type QuotaVisibility,
  } from './types'
  import type { RowActions } from './rowActions'

  interface Props {
    conn: ProviderConnection
    quota?: QuotaEntry
    loading: boolean
    error: string
    busy: boolean
    redeeming: boolean
    visibility: QuotaVisibility
    columns: string[]
    move: { up: boolean; down: boolean } | null
    autoPing: AutoPing
    checkins: Checkins
    actions: RowActions
  }
  let { conn, quota, loading, error, busy, redeeming, visibility, columns, move, autoPing, checkins, actions }: Props =
    $props()

  let open = $state(false)
  let copied = $state(false)

  const isActive = $derived(conn.isActive === 1)
  const mask = (value: string | null) => (value ? formatEmailLabel(value, $emailPrivacy) : '')
  const label = $derived(mask(getConnectionLabel(conn)) || conn.id)
  const secondary = $derived(mask(getConnectionSecondaryLabel(conn)))
  const all = $derived(limitRows(quota?.quotas ?? []))
  const visible = $derived(filterQuotasByVisibility(conn.provider, all, visibility))
  const hidden = $derived(getHiddenQuotaRows(conn.provider, all, visibility))
  const more = $derived(Math.max(0, visible.length - 2))
  const spent = $derived(
    exhaustion(all) ?? (conn.testStatus === 'quota_exhausted' ? { resetAt: null } : null),
  )
  const spentReset = $derived(
    !spent
      ? ''
      : !spent.resetAt
        ? 'Reset time unknown'
        : formatResetTime(spent.resetAt) === '-'
          ? 'Reset due'
          : `Resets in ${formatResetTime(spent.resetAt)}`,
  )
  const failing = $derived(
    !isActive
      ? ''
      : conn.testStatus === 'rate_limited'
        ? 'Rate limited'
        : ['error', 'expired', 'unavailable', 'reauth_required'].includes(conn.testStatus ?? '')
          ? 'Failed'
          : '',
  )
  const showsPlan = $derived(['codex', 'claude', 'antigravity', 'agy-acp'].includes(conn.provider))
  const tier = $derived(showsPlan ? planLabel(getPlanBadge(quota?.raw)?.plan) : null)
  const expiry = $derived(formatPlanExpiry(showsPlan ? getPlanBadge(quota?.raw)?.expiresAt : undefined))
  const arn = $derived(
    conn.provider === 'kiro' ? String((conn.providerSpecificData as Record<string, unknown> | undefined)?.profileArn ?? '') : '',
  )
  const checkin = $derived(checkinKind(conn))
  const checked = $derived(checkin ? checkins.result(conn.id) : undefined)
  const scheduled = $derived(autoPing.schedule(conn)?.enabled === true)
  const resetName = $derived(conn.provider === 'claude' ? 'Claude' : 'Codex')
  const glmCards = $derived((quota?.raw as { resetCards?: { availableCount?: number } } | undefined)?.resetCards?.availableCount ?? 0)
  const claimable = $derived((quota?.raw as { claimable?: unknown[] } | undefined)?.claimable?.length ?? 0)
  const idle = $derived(!loading && !busy)

  function copyArn() {
    copyToClipboard(arn)
    copied = true
    setTimeout(() => (copied = false), 2000)
  }

  const cell = 'px-3 py-2 align-middle max-sm:col-span-2 max-sm:py-1'
</script>

<!-- Explicit roles keep the table semantics when phones restyle it as blocks. -->
<!-- svelte-ignore a11y_no_redundant_roles -->
<tbody data-account={conn.id} class="max-sm:block {isActive ? '' : 'opacity-60'}" role="rowgroup">
  <tr role="row" class="border-t border-border-subtle max-sm:grid max-sm:grid-cols-[minmax(0,1fr)_auto] max-sm:py-1">
    <th scope="row" role="rowheader" class="min-w-0 px-3 py-2 text-left font-normal">
      <p class="truncate text-sm font-medium text-text-main" title={label}>{label}</p>
      {#if secondary}<p class="truncate text-2xs text-text-muted" title={secondary}>{secondary}</p>{/if}
      <div class="flex flex-wrap items-center gap-x-1.5 gap-y-0.5 text-2xs text-text-muted">
        {#if spent}
          <Badge tone="danger" size="sm">Exhausted</Badge>
          <span>{spentReset}</span>
        {/if}
        {#if failing}<span title={conn.lastError ?? undefined}><Badge tone="warning" size="sm">{failing}</Badge></span>{/if}
        {#if !isActive}<span>Off</span>{/if}
        {#if tier || expiry.absolute}
          <span data-plan-badge class="flex flex-wrap items-center gap-x-1.5">
            {#if tier && isAmbiguousPlan(quota?.raw)}
              <!-- A button so the explanation is reachable by keyboard. -->
              <button type="button" class="min-h-6 underline decoration-dotted" title={ANTIGRAVITY_AMBIGUOUS_PLAN_TIP} data-plan-ambiguous aria-describedby="agy-plan-tip-{conn.id}">{tier}</button>
              <span id="agy-plan-tip-{conn.id}" role="tooltip" class="sr-only">{ANTIGRAVITY_AMBIGUOUS_PLAN_TIP}</span>
            {:else if tier}
              <span title="Plan tier">{tier}</span>
            {/if}
            {#if expiry.absolute}
              <span title={expiry.expired ? 'This plan has ended' : 'Plan end date'}>
                {expiry.expired ? 'Ended' : 'Renews by'} {expiry.absolute}{expiry.relative ? ` · in ${expiry.relative}` : ''}
              </span>
            {/if}
          </span>
        {/if}
        {#if conn.provider === 'kiro'}
          <span>{kiroMethodLabel(conn)}</span>
          {#if kiroRegion(conn)}<span>{kiroRegion(conn)}</span>{/if}
          {#if arn}<code class="max-w-40 truncate font-mono" title={arn}>{arn}</code>{/if}
          {#if copied}<span role="status">ARN copied</span>{/if}
        {/if}
        {#if autoPing.isOn(conn)}<span>Auto-ping on</span>{/if}
        {#if scheduled}<span>Ping scheduled</span>{/if}
        {#if checked}
          <span role="status" title={checked.message}>
            Check-in: {checked.outcome === 'claimed' || checked.outcome === 'done' ? `+${checked.credit}` : checked.outcome}{checked.streak ? `, streak ${checked.streak}` : ''}
          </span>
        {/if}
        {#if loading && quota}<span role="status">Updating…</span>{/if}
        {#if open || more || hidden.length}
          <button type="button" class="min-h-10 text-primary hover:underline sm:min-h-6" aria-expanded={open} onclick={() => (open = !open)}>
            {open ? 'Hide limits' : more ? `+${more} more limit${more > 1 ? 's' : ''}` : `${hidden.length} hidden`}
          </button>
        {/if}
      </div>
    </th>

    {#if loading && !quota}
      <td role="cell" colspan="2" class="{cell} text-xs text-text-muted" aria-busy="true">Loading quota…</td>
    {:else if error && !quota}
      <td role="cell" colspan="2" class={cell}>
        <div class="flex flex-wrap items-center gap-2" role="alert">
          <span class="min-w-0 break-words text-xs text-danger">{error}</span>
          <Button variant="secondary" size="sm" disabled={loading} onclick={() => actions.refresh(conn)}>Retry</Button>
        </div>
      </td>
    {:else if visible.length === 0}
      <td role="cell" colspan="2" class="{cell} break-words text-xs text-text-muted">
        {quota?.message || (hidden.length ? 'All limits are hidden.' : quota ? 'No quota limits tracked.' : 'Unknown')}
      </td>
    {:else}
      {#each [0, 1] as i (i)}
        {@const row = visible[i] as NormalizedQuota | undefined}
        <td role="cell" class="{cell} {row ? '' : 'max-sm:hidden'}">
          {#if row}<LimitCell quota={row} showName={row.name !== columns[i]} />{/if}
        </td>
      {/each}
    {/if}

    <td role="cell" class="px-2 py-2 max-sm:col-start-2 max-sm:row-start-1">
      <div class="flex items-center justify-end gap-2 max-sm:[&>div>button]:h-10 max-sm:[&>div>button]:w-10">
        <Menu label="Actions for {label}" triggerIcon="more_horiz" iconOnly hideLabel>
          <MenuItem label="Refresh" icon="refresh" disabled={!idle} onSelect={() => actions.refresh(conn)} />
          <MenuItem label="Edit account" icon="edit" disabled={busy} onSelect={() => actions.edit(conn)} />
          {#if all.length}
            <MenuItem label="Hide or show limits" icon="visibility" onSelect={() => (open = true)} />
          {/if}
          {#if supportsAutoPing(conn)}
            <MenuItem label="Auto-ping" icon="bolt" checkbox pressed={autoPing.isOn(conn)} onSelect={() => autoPing.toggle(conn)} />
            <MenuItem label="Auto-ping schedule" icon="schedule" onSelect={() => actions.schedule(conn)} />
          {/if}
          {#if conn.provider === 'codex' || conn.provider === 'claude'}
            <MenuItem label="Redeem a {resetName} reset credit" note={String(getCodexResetCreditCount(quota) ?? '?')} icon="restart_alt" disabled={!idle || redeeming} onSelect={() => actions.redeem('codex', conn)} />
          {:else if conn.provider === 'glm'}
            <MenuItem label="Redeem a GLM reset card" note={String(glmCards)} icon="restart_alt" disabled={!idle || redeeming} onSelect={() => actions.redeem('glm', conn)} />
          {:else if conn.provider === 'zcode'}
            <MenuItem label="Claim a ZCode plan" note={String(claimable)} icon="redeem" disabled={!idle || redeeming} onSelect={() => actions.redeem('zcode', conn)} />
          {/if}
          {#if checkin}
            <MenuItem
              label={checkin === 'autoclaw' ? 'AutoClaw daily sign-in claim' : 'MiniMax Code daily check-in'}
              icon="event_available"
              disabled={!idle || checkins.busy(conn.id)}
              onSelect={() => checkins.claim(conn)}
            />
          {/if}
          {#if arn}<MenuItem label="Copy profile ARN" icon="content_copy" onSelect={copyArn} />{/if}
          {#if move}
            <MenuItem label="Move provider up" icon="arrow_upward" disabled={!move.up} onSelect={() => actions.move(conn.provider, -1)} />
            <MenuItem label="Move provider down" icon="arrow_downward" disabled={!move.down} onSelect={() => actions.move(conn.provider, 1)} />
          {/if}
          <div class="my-1 border-t border-border-subtle" role="separator"></div>
          <MenuItem label="Delete account" icon="delete" danger disabled={busy} onSelect={() => actions.remove(conn)} />
        </Menu>
        <span class="flex max-sm:h-10 max-sm:w-10 max-sm:items-center max-sm:justify-center max-sm:[&>button]:after:-inset-3">
          <Toggle
            size="sm"
            checked={isActive}
            disabled={busy}
            label="{isActive ? 'Turn off' : 'Turn on'} {label}"
            onChange={(next) => actions.setActive(conn.id, next)}
          />
        </span>
      </div>
    </td>
  </tr>

  {#if (error && quota) || (quota?.message && visible.length)}
    <tr role="row" class="max-sm:block">
      <td role="cell" colspan="4" class="px-3 pb-2 text-xs max-sm:block">
        {#if error}<p class="break-words text-danger" role="alert">{error}</p>{/if}
        {#if quota?.message && visible.length}<p class="break-words text-text-muted">{quota.message}</p>{/if}
      </td>
    </tr>
  {/if}

  {#if open}
    <tr role="row" class="max-sm:block">
      <td role="cell" colspan="4" class="bg-surface-2/50 px-3 py-2 max-sm:block">
        <QuotaTable quotas={visible} compact onHideQuota={(row) => actions.hide(conn.provider, row)} />
        {#if hidden.length}
          <div class="mt-2 flex flex-wrap items-center gap-1 text-2xs text-text-muted">
            <span>Hidden:</span>
            {#each hidden as row (getQuotaVisibilityKey(row))}
              <button type="button" class="min-h-10 rounded-md border border-border-subtle px-2 hover:bg-surface-3 hover:text-text-main sm:min-h-6" title="Show this quota row" onclick={() => actions.show(conn.provider, row)}>
                {row.name}
              </button>
            {/each}
          </div>
        {/if}
      </td>
    </tr>
  {/if}
</tbody>
