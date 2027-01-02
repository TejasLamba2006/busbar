import { describe, expect, it } from 'bun:test'
import { exhaustion, limitKind, sortByLeft } from './limits'
import { parseQuotaData } from './parse'

const row = (provider: string, quota: Record<string, unknown>) =>
  parseQuotaData(provider, { quotas: { q: quota } })[0]

describe('limit kinds', () => {
  it('keeps unlimited plans apart from usage-only rows', () => {
    expect(limitKind(row('zed', { used: 3, total: 0, unlimited: true }))).toBe('unlimited')
    expect(limitKind(row('kiro', { used: 3, total: 0, unlimited: true }))).toBe('unlimited')
    expect(limitKind(row('jarvislabs', { used: 3, total: 0, unlimited: true, limitUnknown: true }))).toBe('unknownLimit')
    expect(limitKind(row('groq', { used: 3, total: 0 }))).toBe('unknownLimit')
  })

  it('reports the latest reset of the used-up limits, and none when something is left', () => {
    expect(
      exhaustion([
        { name: 'a', used: 100, total: 100, resetAt: '2030-01-01T00:00:00Z' },
        { name: 'b', used: 100, total: 100, resetAt: '2030-01-02T00:00:00Z' },
      ]),
    ).toEqual({ resetAt: '2030-01-02T00:00:00.000Z' })
    expect(exhaustion([{ name: 'a', used: 1, total: 100 }])).toBeNull()
    expect(exhaustion([{ name: 'a', used: 5, total: 0 }])).toBeNull()
  })

  it('sorts accounts without a measurable limit last either way', () => {
    const quotas: Record<string, ReturnType<typeof parseQuotaData>> = {
      none: [],
      low: [{ name: 'q', used: 90, total: 100 }],
      high: [{ name: 'q', used: 10, total: 100 }],
    }
    const ids = (most: boolean) =>
      sortByLeft([{ id: 'none' }, { id: 'high' }, { id: 'low' }], (id) => quotas[id], most).map((c) => c.id)
    expect(ids(false)).toEqual(['low', 'high', 'none'])
    expect(ids(true)).toEqual(['high', 'low', 'none'])
  })
})
