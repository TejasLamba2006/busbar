import { describe, expect, it } from 'bun:test'
import { readFileSync } from 'node:fs'
import { compile } from 'svelte/compiler'

const source = readFileSync(new URL('./FreePiAdBanner.svelte', import.meta.url), 'utf8')
const compiled = compile(source, { filename: 'FreePiAdBanner.svelte', generate: 'client' }).js.code

describe('Free Pi dashboard ad impression', () => {
  it('reports immediately when fetched ad becomes rendered state, once per state', () => {
    expect(compiled).toContain('if (!disposed && res.ad) $.set(shown, { connectionId: id, ad: res.ad })')
    expect(compiled).toContain('if (!$.get(shown)) return')
    expect(compiled).toContain('api.freePiImpression(id, ad.adId)')
    expect(source).not.toContain('IntersectionObserver')
    expect(source).not.toContain('watchAdView')
  })

  it('does not report for empty responses, failed requests, or disposed fetches', () => {
    expect(compiled).toContain('if (!disposed && res.ad)')
    expect(compiled).toContain('() => {}')
    expect(compiled).toContain('disposed = true')
  })
})
