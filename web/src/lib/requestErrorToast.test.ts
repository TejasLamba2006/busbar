import { describe, expect, test } from 'bun:test'
import { formatRequestErrorToast, requestErrorPoller } from './requestErrorToast'

describe('request error toasts', () => {
  test('names the status and target', () => {
    expect(formatRequestErrorToast({ id: '1', provider: 'p', model: 'm', status: 429, message: 'slow' })).toEqual({
      title: '429 · p/m',
      message: 'slow',
    })
    expect(formatRequestErrorToast({ id: '2' }).title).toBe('Request failed')
  })

  test('reports each failure once although polls overlap', async () => {
    const seen: string[] = []
    const body = { events: [{ id: 'a' }], now: 10_000 }
    const urls: string[] = []
    const poll = requestErrorPoller((e) => seen.push(e.id), (async (url: string) => {
      urls.push(url)
      return new Response(JSON.stringify(body))
    }) as typeof fetch)
    await poll()
    await poll()
    expect(seen).toEqual(['a'])
    expect(urls[1]).toBe('/api/usage/errors?since=9000')
  })
})
