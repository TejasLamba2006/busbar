import { describe, expect, test } from 'bun:test'
import type { UsageByAPIKeyItem } from '../../api/client'
import { openRows, searchNodes, sortNodes, usageCsv, usageTree } from './usageTree'

const names = {
  providerId: (p: string) => (p === 'My node' ? 'node-1' : p),
  providerName: (p: string) => (p === 'node-1' ? 'My node' : p),
  account: (n: string) => n,
}
const row = (provider: string, model: string, requests: number, cost = 0) => ({
  provider,
  model,
  requests,
  errors: 0,
  promptTokens: requests * 10,
  completionTokens: requests,
  cachedTokens: 0,
  cost,
  lastUsed: `2026-12-2${requests}T00:00:00Z`,
})
const key = (over: Partial<UsageByAPIKeyItem>): UsageByAPIKeyItem => ({
  ...row('', '', 0),
  id: 'k1',
  name: 'mallu',
  key: 'sk-abcde***wxyz',
  keyDisplay: '',
  active: true,
  models: [],
  ...over,
})

describe('usageTree', () => {
  test('a key is one row that opens to its providers and then their models', () => {
    const keys = [key({ models: [row('claude', 'opus', 3, 2), row('claude', 'haiku', 1, 1), row('groq', 'llama', 2)] })]
    const [mallu, ...others] = usageTree('apiKey', {}, keys, names)
    expect(others).toEqual([])
    expect(mallu.label).toBe('mallu')
    expect([mallu.requests, mallu.cost, mallu.lastUsed]).toEqual([6, 3, '2026-12-23T00:00:00Z'])
    expect(mallu.children.map((p) => [p.label, p.requests])).toEqual([['claude', 4], ['groq', 2]])
    expect(mallu.children[0].children.map((m) => m.label)).toEqual(['opus', 'haiku'])
  })

  test('a switched off key, a deleted key and keyless requests are told apart', () => {
    const models = [row('claude', 'opus', 1)]
    const keys = [
      key({ id: 'off', active: false, models }),
      key({ id: '', name: 'Deleted key', active: false, models }),
      key({ id: '', name: 'No client key', key: '***', active: false, models }),
    ]
    expect(usageTree('apiKey', {}, keys, names).map((n) => n.state)).toEqual(['Disabled', 'Deleted', undefined])
  })

  test('two accounts with one name stay two rows', () => {
    const account = (connectionId: string) => ({ connectionId, accountName: 'work', provider: 'claude', rawModel: 'opus', requests: 1 })
    expect(usageTree('account', { byAccount: { a: account('c1'), b: account('c2') } }, [], names)).toHaveLength(2)
  })

  test('a model opens only when several providers served it, and its speed is weighted', () => {
    const item = (provider: string, rawModel: string, completionTokens: number, avgTps: number) => ({ provider, rawModel, requests: 1, completionTokens, avgTps })
    const byModel = { a: item('claude', 'opus', 30, 10), b: item('My node', 'opus', 10, 50), c: item('groq', 'llama', 5, 9) }
    const [opus, llama] = usageTree('model', { byModel }, [], names)
    expect(opus.avgTps).toBe(20)
    expect(opus.children.map((c) => [c.provider, c.label])).toEqual([['claude', 'claude'], ['node-1', 'My node']])
    expect([llama.note, llama.children.length]).toEqual(['groq', 0])
  })

  test('search keeps the way to a hit, sorting reaches every level, closed rows hide theirs', () => {
    const keys = [key({ models: [row('claude', 'opus', 1), row('groq', 'llama', 5)] }), key({ id: 'k2', name: 'utm', models: [row('groq', 'qwen', 9)] })]
    const tree = usageTree('apiKey', {}, keys, names)
    const hit = searchNodes(tree, 'LLAMA')
    expect(openRows(hit, () => true).map((r) => [r.depth, r.node.label])).toEqual([[0, 'mallu'], [1, 'groq'], [2, 'llama']])
    const sorted = sortNodes(tree, 'requests', -1)
    expect(sorted.map((n) => n.label)).toEqual(['utm', 'mallu'])
    expect(sorted[1].children.map((n) => n.label)).toEqual(['groq', 'claude'])
    expect(openRows(sorted, () => false)).toHaveLength(2)
  })

  test('the CSV names every level and cannot carry a formula', () => {
    const lines = usageCsv(usageTree('apiKey', {}, [key({ name: '=cmd "x"', models: [row('groq', 'llama', 1, 0.5)] })], names)).split('\n')
    expect(lines).toHaveLength(2)
    expect(lines[1]).toBe('"\'=cmd ""x"" / groq / llama",1,10,1,0,0.500000,2026-12-21T00:00:00Z')
  })
})
