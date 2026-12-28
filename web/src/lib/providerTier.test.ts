import { describe, expect, it } from 'bun:test'
import { formatDay, shortLimit, tierLabel } from './providerTier'

describe('provider tier label', () => {
  it('names the end day of a promo, whatever the time zone', () => {
    expect(formatDay('2027-01-31')).toBe('31 Jan 2027')
    expect(tierLabel({ tier: 'promo', promo: { endsAt: '2027-01-31' } })?.detail).toBe('Ends 31 Jan 2027')
  })

  it('says so when nobody published an end date', () => {
    expect(tierLabel({ tier: 'promo', promo: { endsAt: null } })?.detail).toBe('End date unknown')
  })

  it('has no label for a standard provider or an older gateway', () => {
    expect(tierLabel({ tier: 'standard' })).toBeNull()
    expect(tierLabel({})).toBeNull()
    expect(tierLabel(undefined)).toBeNull()
  })
})

describe('short limit', () => {
  const limits = (label: string, value: string) => ({ freeLimits: { limits: [{ label, value }] } })

  it('puts a bare number in front of what it counts', () => {
    expect(shortLimit(limits('Requests per day', '200'))).toBe('200 requests per day')
    expect(shortLimit(limits('Tokens per day', '1M'))).toBe('1M tokens per day')
  })

  it('keeps a value that already says what it is', () => {
    expect(shortLimit(limits('Per day', '50 requests'))).toBe('50 requests')
  })

  it('is empty when no limit is stated or nobody has checked', () => {
    expect(shortLimit({ freeLimits: { limits: [], source: 'https://example.com' } })).toBe('')
    expect(shortLimit({ freeLimits: null })).toBe('')
    expect(shortLimit(undefined)).toBe('')
  })
})
