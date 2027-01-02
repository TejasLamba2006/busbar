// What one quota row says, and what an account's rows say together.
import { getRemainingPercentage } from './format'
import type { NormalizedQuota } from './types'

export type LimitKind = 'unlimited' | 'unknownLimit' | 'credit' | 'unknown' | 'percent'

export function limitKind(quota: NormalizedQuota): LimitKind {
  // `limitUnknown` wins: the server also marks those rows unlimited so routing skips them.
  if (quota.limitUnknown) return 'unknownLimit'
  if (quota.unlimited) return 'unlimited'
  if (quota.isCreditBalance) return 'credit'
  if (quota.quotaStatus === 'unknown') return 'unknown'
  const hasShare =
    quota.percentage !== undefined || (quota.remaining ?? 0) > 0 || (quota.remainingPercentage ?? 0) > 0
  if (quota.total > 0 || hasShare) return 'percent'
  return quota.used > 0 ? 'unknownLimit' : 'unknown'
}

/** Share left, 0 to 100, or null when the row has no limit to measure against. */
export function percentLeft(quota: NormalizedQuota): number | null {
  return limitKind(quota) === 'percent' ? getRemainingPercentage(quota) : null
}

/** A row that carries only the provider's error text is not a limit. */
export function limitRows(quotas: NormalizedQuota[]): NormalizedQuota[] {
  return quotas.filter((quota) => !(quota.name === 'error' && quota.message))
}

/**
 * `null` while the account has something left. `resetAt` is the latest reset of
 * the used-up limits: the account is usable only once all of them are back.
 */
export function exhaustion(quotas: NormalizedQuota[]): { resetAt: string | null } | null {
  const spent = quotas.filter((quota) => percentLeft(quota) === 0)
  // An empty extra-credit wallet does not stop an account that still has windows.
  const credits = quotas.filter((quota) => limitKind(quota) === 'credit')
  const emptyWallet =
    credits.length > 0 &&
    credits.every((quota) => !(quota.total > 0)) &&
    !quotas.some((quota) => percentLeft(quota) !== null)
  if (!spent.length && !emptyWallet) return null
  const resets = spent.map((quota) => (quota.resetAt ? Date.parse(quota.resetAt) : NaN))
  const known = resets.length > 0 && resets.every(Number.isFinite)
  return { resetAt: known ? new Date(Math.max(...resets)).toISOString() : null }
}

/** Accounts with no measurable limit sort last in both directions. */
export function sortByLeft<T extends { id: string }>(
  list: T[],
  quotasOf: (id: string) => NormalizedQuota[],
  mostFirst: boolean,
): T[] {
  const keys = new Map<string, number>()
  for (const item of list) {
    const known = quotasOf(item.id)
      .map(percentLeft)
      .filter((value): value is number => value !== null)
    const lowest = exhaustion(quotasOf(item.id)) ? 0 : known.length ? Math.min(...known) : null
    keys.set(item.id, lowest === null ? Number.MAX_SAFE_INTEGER : mostFirst ? -lowest : lowest)
  }
  return [...list].sort((a, b) => keys.get(a.id)! - keys.get(b.id)!)
}
