import { test } from 'node:test'
import { deepStrictEqual, strictEqual } from 'node:assert'
import { buildModelRow, columnsWithData, formatContext, formatPrice } from './modelRows'

const caps = (contextWindow: number) => ({
  vision: true, search: false, reasoning: false, jailbreak: false,
  contextWindow, maxOutput: 0, thinkingLevels: ['high'],
})

test('cells are worded from the provider data', () => {
  strictEqual(formatContext(1_048_576), '1.05M')
  strictEqual(formatContext(200_000), '200K')
  strictEqual(formatPrice({ rates: { input: 0.15, output: 10 }, source: 'manual' }), '$0.15 / $10')
  strictEqual(formatPrice(null), 'unknown')
  strictEqual(buildModelRow({ id: 'a', source: 'registry' }, caps(1_000_000), null, false).canUse, 'Images, thinking')
})

test('context and price columns need real data', () => {
  const unknown = buildModelRow({ id: 'a', source: 'registry' }, caps(128_000), null, false)
  deepStrictEqual(columnsWithData([unknown]), { context: false, price: false })
  const media = buildModelRow({ id: 'v', source: 'custom', kind: 'tts' }, caps(1_000_000), { rates: { input: 1, output: 1 }, source: 'manual' }, false)
  deepStrictEqual(columnsWithData([media]), { context: false, price: false })
})
