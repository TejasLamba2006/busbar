import { describe, expect, it } from 'bun:test'
import { singleConnectionName } from './connection-name'

describe('single connection name fallback', () => {
  it('avoids mixed-case collisions using a deterministic suffix', () => {
    expect(singleConnectionName(['cOnNeCtIoN abc123'], () => 'abc123')).toBe('Connection abc123 (2)')
  })
  it('names the fallback after the provider when one is given', () => {
    expect(singleConnectionName([], () => 'abc123', 'Directionally Local')).toBe('Directionally Local abc123')
    expect(singleConnectionName(['Directionally Local abc123'], () => 'abc123', 'Directionally Local')).toBe('Directionally Local abc123 (2)')
  })
})
