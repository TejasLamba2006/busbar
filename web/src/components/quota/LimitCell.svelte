<script lang="ts">
  import { limitKind, percentLeft } from './limits'
  import { formatResetTime, type NormalizedQuota } from './types'

  let { quota, showName = false }: { quota: NormalizedQuota; showName?: boolean } = $props()

  const kind = $derived(limitKind(quota))
  const left = $derived(percentLeft(quota))
  const used = $derived(quota.usedUnknown ? 'unknown' : quota.used.toLocaleString())
  const tone = $derived(
    left === null || left > 50 ? 'text-text-main' : left > 15 ? 'text-warning' : 'text-danger',
  )
  const bar = $derived(left === null || left > 50 ? 'bg-success' : left > 15 ? 'bg-warning' : 'bg-danger')
  const countdown = $derived(formatResetTime(quota.resetAt))
  const reset = $derived(
    !quota.resetAt
      ? 'Reset time unknown'
      : countdown === '-'
        ? 'Reset due'
        : `${quota.recurring === false ? 'expires' : 'resets'} in ${countdown}`,
  )
</script>

<div class="min-w-0">
  <p class="truncate text-2xs text-text-muted {showName ? '' : 'sm:hidden'}" title={quota.name}>{quota.name}</p>
  {#if kind === 'percent' && left !== null}
    <div class="flex items-baseline justify-between gap-2" title={quota.total > 0 ? `${used} / ${quota.total.toLocaleString()} used` : undefined}>
      <span class="text-xs font-medium {tone}">{left}% left</span>
      <span class="truncate text-2xs text-text-muted">{reset}</span>
    </div>
    <div class="mt-1 h-1 overflow-hidden rounded-full bg-surface-3" aria-hidden="true">
      <div class="h-full {bar}" style:width="{Math.min(left, 100)}%"></div>
    </div>
  {:else if kind === 'credit'}
    <p class="text-xs text-text-main">Credit: {(quota.total || 0).toFixed(2)} {quota.currency || ''}</p>
  {:else if kind === 'unknown'}
    <p class="text-xs text-text-muted" title={(quota.emptyMessage as string | undefined) || quota.message}>Unknown</p>
  {:else}
    <p class="text-xs text-text-main">{kind === 'unlimited' ? 'Unlimited' : 'Unknown limit'}</p>
    <p class="text-2xs text-text-muted">{quota.usedUnknown ? 'Usage unknown' : `${used} used`}</p>
  {/if}
</div>
