// The edit dialog and the note line the table renders are two views of one
// contract (issue #2626): the server trims the name and the note, keeps a
// blank note as "cleared", and reads a missing field as "leave it alone". The
// helpers below are pinned here so the dialog cannot drift from that.
import { describe, expect, it } from 'bun:test'
import type { APIKey } from '../../api/client'
import { API_KEY_NAME_MAX, API_KEY_NOTE_MAX, keyEditPayload, keyNote, policyBadges } from './keyPresentation'

function keyWith(note?: string | null): APIKey {
  return { id: 'k1', key: 'sk-test', name: 'Prod', machineId: null, isActive: 1, createdAt: '', note }
}

describe('keyNote', () => {
  it('renders a stored note', () => {
    expect(keyNote(keyWith('for the cron job'))).toBe('for the cron job')
  })

  it('renders nothing for an unset or blank note', () => {
    expect(keyNote(keyWith())).toBe('')
    expect(keyNote(keyWith(null))).toBe('')
    expect(keyNote(keyWith('   '))).toBe('')
  })
})

describe('keyEditPayload', () => {
  it('trims both fields the way the server does', () => {
    expect(keyEditPayload('  Prod  ', '  nightly batch  ')).toEqual({
      name: 'Prod',
      note: 'nightly batch',
    })
  })

  it('sends an empty note so clearing it is deliberate, not an omission', () => {
    // The server treats a missing field as "keep the stored value", so a
    // dialog that dropped the key would leave the old note in place.
    expect(keyEditPayload('Prod', '  ')).toEqual({ name: 'Prod', note: '' })
  })

  it('holds the bounds the server rejects at', () => {
    expect(API_KEY_NAME_MAX).toBe(100)
    expect(API_KEY_NOTE_MAX).toBe(500)
    const payload = keyEditPayload('n'.repeat(API_KEY_NAME_MAX), 'x'.repeat(API_KEY_NOTE_MAX))
    expect(payload.name.length).toBe(API_KEY_NAME_MAX)
    expect(payload.note.length).toBe(API_KEY_NOTE_MAX)
  })
})
it('a restricted Busbar key never reads as unrestricted', () => {
  const labels = (extra: Partial<APIKey>) => policyBadges({ id: 'k', key: '', name: null, machineId: null, isActive: 1, createdAt: '', ...extra }).map((b) => b.label)
  expect(labels({ access: { restricted: true, allow: [] } })).toEqual(['No models'])
  expect(labels({ access: { restricted: true, allow: ['a', 'b'] } })).toEqual(['Models: 2'])
  expect(labels({ allowedEndpoints: ['__invalid__'] })).toEqual(['No endpoints'])
  expect(
    labels({
      allowedEndpoints: ['chat'],
      clientEmail: 'c@example.com',
      limits: { maxBudgetUsd: 3, budgetResetPeriod: 'total', maxRequestsPerMinute: 2 },
      limitMicros: 3_000_000,
      budgetPeriod: 'total',
      rateLimitRpm: 2,
    }),
  ).toEqual(['Endpoints: 1', 'Client: c@example.com', '$3/total', '2 rpm'])
})
