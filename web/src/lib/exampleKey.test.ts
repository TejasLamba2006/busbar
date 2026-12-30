import { expect, test } from 'bun:test'
import type { APIKey } from '../api/types'
import { exampleKey } from './exampleKey'

const key = (name: string, more: Partial<APIKey> = {}): APIKey => ({
  id: name, key: `sk-${name}`, name, machineId: null, isActive: 1, createdAt: '', ...more,
})

test('an example request does not take a key that may not use the model', () => {
  const oneModel = key('one-model', { access: { restricted: true, allow: ['a/b'] } })
  const oneEndpoint = key('one-endpoint', { allowedEndpoints: ['chat'] })
  const paused = key('paused', { isActive: 0 })
  const open = key('open', { access: { restricted: false, allow: [] }, allowedEndpoints: [] })
  expect(exampleKey([oneModel, oneEndpoint, paused, open])).toBe('sk-open')
  expect(exampleKey([paused, oneModel])).toBe('sk-one-model')
  expect(exampleKey([paused])).toBe('')
})
