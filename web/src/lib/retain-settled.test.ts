import { describe, expect, it } from 'bun:test'
import { retainOnFailure } from './retain-settled'

describe('retainOnFailure', () => {
  it('keeps last loaded data when refresh rejects', () => {
    const current = ['saved connection']
    const result: PromiseRejectedResult = { status: 'rejected', reason: new Error('offline') }

    expect(retainOnFailure(result, current)).toBe(current)
  })

  it('replaces last loaded data when refresh succeeds', () => {
    const current = ['saved connection']
    const result: PromiseFulfilledResult<string[]> = { status: 'fulfilled', value: ['updated connection'] }

    expect(retainOnFailure(result, current)).toBe(result.value)
  })
})
