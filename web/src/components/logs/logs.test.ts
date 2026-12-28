import { describe, expect, test } from 'bun:test'
import { buildCurlSnippet } from './curlSnippet'
import { filterProxy, groupByDay, highlightJson, proxySummary, replyOf, searchActivity, filterQuery, highlightParts, readFilters, slowness } from './filters'
import { allocateLanes, axisTicks, mergeRows, visibleRows, withRunning } from './timeline'
import type { ActivityEvent, ProxyEntry, TimelineRow } from './types'

const bar = (id: string, ts: number, durationMs: number): TimelineRow => ({
  id, ts, durationMs, ttftMs: null, status: 'ok', detailId: null, provider: null, model: null,
  connectionId: null, promptTokens: 0, completionTokens: 0,
})

describe('buildCurlSnippet', () => {
  // Assembled so the source scan for shipped keys does not read it as one.
  const fake = ['sk', 'live', 'abcdefghijklmnop0123'].join('-')
  const snippet = buildCurlSnippet(
    {
      provider: 'deepseek',
      model: 'deepseek-chat',
      request: { messages: [{ role: 'user', content: `it's ${fake} Bearer abcdefghijklmnop0123456` }], api_key: 'hunter2' },
    },
    'http://host:1'
  )

  test('uses the placeholder key and never a stored one', () => {
    expect(snippet).toContain('Authorization: Bearer $BUSBAR_API_KEY')
    expect(snippet).not.toContain(fake)
    expect(snippet).not.toContain('abcdefghijklmnop0123456')
  })

  test('targets chat completions with the provider-qualified model and shell-safe quoting', () => {
    expect(snippet).toContain('curl http://host:1/v1/chat/completions')
    expect(snippet).toContain('"model":"deepseek/deepseek-chat"')
    expect(snippet).toContain("it'\\''s")
  })

  test('redacts credential members of a captured provider request', () => {
    const out = buildCurlSnippet({ providerRequest: { messages: [], authorization: 'abc' } }, 'o')
    expect(out).toContain('"authorization":"[REDACTED]"')
  })
})

describe('timeline layout', () => {
  test('overlapping bars take separate lanes and a free lane is reused', () => {
    const { lanes, laneCount } = allocateLanes([bar('c', 5000, 100), bar('a', 0, 3000), bar('b', 1000, 1000)])
    expect([lanes.get('a'), lanes.get('b'), lanes.get('c')]).toEqual([0, 1, 0])
    expect(laneCount).toBe(2)
  })

  test('merge replaces by id and keeps the newest rows under the cap', () => {
    const out = mergeRows([bar('a', 1, 1), bar('b', 2, 1)], [bar('a', 1, 9), bar('c', 3, 1)], 2)
    expect(out.map((r) => r.id).sort()).toEqual(['b', 'c'])
  })

  test('only bars touching the window are visible, ticks land on round times', () => {
    expect(visibleRows([bar('a', 0, 10), bar('b', 50, 100), bar('c', 500, 1)], 40, 200).map((r) => r.id)).toEqual(['b'])
    expect(axisTicks(1500, 61500).ticks[0]).toBe(10000)
  })
})

describe('filters', () => {
  const entry = (over: Partial<ProxyEntry>): ProxyEntry => ({
    id: 1, ts: 0, via: 'env', proxy: 'http://p:1', host: 'a.test', status: 200, ok: true,
    error: null, latencyMs: 10, connectionId: null, ...over,
  })
  const all = [entry({}), entry({ ok: false, via: 'relay', error: 'Boom', latencyMs: 30 })]
  const none = { via: 'all', status: 'all' as const, proxy: null, search: '' }

  test('proxy filters combine', () => {
    expect(filterProxy(all, none)).toHaveLength(2)
    expect(filterProxy(all, { ...none, status: 'failed', via: 'relay', search: 'boom' })).toEqual([all[1]])
    expect(filterProxy(all, { ...none, proxy: 'http://other' })).toEqual([])
    expect(proxySummary(all)).toMatchObject({ total: 2, rate: 50, p95: 30 })
  })

  test('activity search covers summary, target and actor; days group in order', () => {
    const event = (id: number, ts: number, summary: string): ActivityEvent => ({ id, ts, type: 'key.created', actor: 'master', target: 'laptop', summary, meta: null })
    const now = new Date(2026, 5, 10, 12).getTime()
    const events = [event(2, now, 'Created key'), event(1, now - 86_400_000, 'Deleted')]
    expect(searchActivity(events, 'LAPTOP')).toHaveLength(2)
    expect(searchActivity(events, 'deleted').map((e) => e.id)).toEqual([1])
    expect(groupByDay(events, now).map((g) => g.label)).toEqual(['Today', 'Yesterday'])
  })

  test('a reply stored as the whole completion body shows its message', () => {
    const stored = JSON.stringify({ choices: [{ message: { content: 'Hello', reasoning_content: 'hm' } }] })
    expect(replyOf({ content: stored })).toMatchObject({ content: 'Hello', thinking: 'hm' })
    expect(replyOf({ content: '{"answer": 1}' }).content).toBe('{"answer": 1}')
    expect(replyOf({ content: '{"choices": [' }).content).toBe('{"choices": [')
  })

  test('highlighting never lets payload markup through', () => {
    const html = highlightJson('{"<img src=x onerror=a()>": "</pre><script>"} <b>')
    expect(html).not.toContain('<img')
    expect(html).not.toContain('<script')
    expect(html).not.toContain('<b>')
    expect(html.match(/<span/g)).toHaveLength(2)
  })
})

describe('log filters', () => {
  test('filters survive a URL round trip and junk is dropped', () => {
    const query = filterQuery({ q: 'a b', apiKey: 'none', minMs: 5000, sort: 'slowest', provider: '', status: '' })
    expect(query).toBe('?q=a+b&apiKey=none&minMs=5000&sort=slowest')
    expect(readFilters(query)).toEqual({ q: 'a b', provider: '', status: '', apiKey: 'none', minMs: 5000, sort: 'slowest' })
    expect(readFilters('?minMs=-3&sort=x')).toMatchObject({ minMs: 0, sort: '' })
    expect(filterQuery(readFilters(''))).toBe('')
  })
  test('search words are marked in any case, regex characters taken literally', () => {
    expect(highlightParts('100% Road (a)', 'road (a)').filter((p) => p.hit).map((p) => p.text)).toEqual(['Road', '(a)'])
    expect(highlightParts('abc', '.*')).toEqual([{ text: 'abc', hit: false }])
  })
  test('running bars grow with the clock beside the finished ones', () => {
    const out = withRunning([bar('a', 0, 10)], [bar('r1', 100, 0)], 400)
    expect(out.map((r) => [r.id, r.durationMs])).toEqual([['a', 10], ['r1', 300]])
    expect(slowness(9999)).toBeNull()
    expect(slowness(10_000)).toBe('warning')
  })
})
