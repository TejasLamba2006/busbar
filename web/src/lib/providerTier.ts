import type { ProviderCatalogItem } from './providers'

/** "2027-01-31" as "31 Jan 2027". The day is a calendar day, so no time zone may move it. */
export function formatDay(day: string): string {
  const date = new Date(`${day}T00:00:00Z`)
  if (Number.isNaN(date.getTime())) return day
  return date.toLocaleDateString('en-GB', {
    day: 'numeric',
    month: 'short',
    year: 'numeric',
    timeZone: 'UTC',
  })
}

/** What a provider's tier label says, or null for a provider that has none. */
export function tierLabel(
  item: Pick<ProviderCatalogItem, 'tier' | 'promo'> | undefined
): { tier: 'free' | 'promo'; name: string; detail: string } | null {
  if (item?.tier === 'free') return { tier: 'free', name: 'Free', detail: '' }
  if (item?.tier !== 'promo') return null
  const endsAt = item.promo?.endsAt
  return {
    tier: 'promo',
    name: 'Promo',
    detail: endsAt ? `Ends ${formatDay(endsAt)}` : 'End date unknown',
  }
}

/** The first stated limit on one line, for the provider list: "200 requests per day". */
export function shortLimit(item: Pick<ProviderCatalogItem, 'freeLimits'> | undefined): string {
  const first = item?.freeLimits?.limits[0]
  if (!first) return ''
  // A bare number says nothing without its label; anything longer already names its unit.
  if (!/^[\d.,]+[kKmMbB]?$/.test(first.value)) return first.value
  return `${first.value} ${first.label.charAt(0).toLowerCase()}${first.label.slice(1)}`
}
