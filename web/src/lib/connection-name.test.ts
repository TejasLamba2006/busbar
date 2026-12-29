import { describe, expect, test } from 'bun:test'
import { generateConnectionName } from './connection-name'

describe('generateConnectionName', () => {
  test('generates a non-empty name from random suffix', () => {
    expect(generateConnectionName([], () => 'abc123')).toBe('Connection abc123')
  })

  test('avoids names already used, ignoring case and blank entries', () => {
    expect(generateConnectionName(['', 'Connection abc123'], () => 'abc123')).toBe(
      'Connection abc123 2'
    )
  })

  test('skips multiple collisions', () => {
    expect(
      generateConnectionName(['Connection abc123', 'Connection abc123 2'], () => 'abc123')
    ).toBe('Connection abc123 3')
  })
})
