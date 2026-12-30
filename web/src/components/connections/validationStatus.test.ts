import { expect, test } from 'bun:test'
import { canBulkAddCompatible, compatibleModelAllowed, connectionValidationStatus, savedTestStatus } from './validationStatus'

test('inconclusive compatible validation saves with unknown status', () => {
  const result = connectionValidationStatus(
    { supported: false, valid: false, error: 'No model available for validation' },
    true
  )
  expect(result).toBe('unknown')
  expect(savedTestStatus(result)).toBe('unknown')
})

test('strict model assignment rejects blank model', () => {
  expect(compatibleModelAllowed('', true)).toBe(false)
  expect(compatibleModelAllowed('model-id', true)).toBe(true)
  expect(compatibleModelAllowed('', false)).toBe(true)
})

test('strict bulk add refuses a batch without an assigned model', () => {
  expect(canBulkAddCompatible('', true, 2)).toBe(false)
  expect(canBulkAddCompatible('model-id', true, 2)).toBe(true)
  expect(canBulkAddCompatible('', false, 2)).toBe(true)
  expect(canBulkAddCompatible('', true, 0)).toBe(true)
})
