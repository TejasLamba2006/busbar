import { describe, expect, test } from 'bun:test'
import { capabilityBadges, readNdjson } from './modelToolsApi'

describe('readNdjson', () => {
  test('joins lines split across chunks and keeps a last line without a newline', async () => {
    const chunks = ['{"a":1}\n{"a"', ':2}\n\n{"a":3}']
    const body = new ReadableStream<Uint8Array>({
      start(controller) {
        for (const chunk of chunks) controller.enqueue(new TextEncoder().encode(chunk))
        controller.close()
      },
    })
    const seen: unknown[] = []
    await readNdjson(body, (event) => seen.push(event))
    expect(seen).toEqual([{ a: 1 }, { a: 2 }, { a: 3 }])
  })
})

describe('capabilityBadges', () => {
  const none = { verified: null, reported: null, builtin: null, user: null }
  const probe = (outcome: string, stale = false) => ({ outcome, stale, checkedAt: '2026-01-01T00:00:00Z' })

  test('tells a probed capability from an assumed one', () => {
    const badges = capabilityBadges({
      text: { ...none, verified: probe('verified') },
      vision: { ...none, builtin: true },
      tools: { ...none, builtin: true, verified: probe('unsupported') },
      structuredOutput: none,
      reasoning: { ...none, user: true, verified: probe('verified', true) },
    })
    expect(badges.map((b) => [b.capability, b.kind])).toEqual([
      ['text', 'verified'],
      ['vision', 'assumed'],
      ['tools', 'unsupported'],
      ['reasoning', 'assumed'],
    ])
  })
})
