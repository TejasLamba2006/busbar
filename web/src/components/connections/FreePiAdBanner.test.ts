import { afterAll, beforeAll, describe, expect, it } from 'bun:test'
import { spawn, type ChildProcess } from 'node:child_process'
import { chromium, type Browser, type Page } from '@playwright/test'
import { readFileSync } from 'node:fs'
import { join } from 'node:path'
import { compile } from 'svelte/compiler'

const source = readFileSync(new URL('./FreePiAdBanner.svelte', import.meta.url), 'utf8')
const compiled = compile(source, { filename: 'FreePiAdBanner.svelte', generate: 'client' }).js.code
const port = 20472
const baseUrl = `http://127.0.0.1:${port}`
let vite: ChildProcess | undefined
let browser: Browser
let page: Page

beforeAll(async () => {
  vite = spawn('node_modules/.bin/vite', ['--host', '127.0.0.1', '--port', String(port), '--strictPort'], {
    cwd: join(import.meta.dirname, '../../..'),
    stdio: 'ignore',
  })
  const deadline = Date.now() + 30_000
  let serverReady = false
  while (Date.now() < deadline) {
    try {
      if ((await fetch(baseUrl)).ok) {
        serverReady = true
        break
      }
    } catch {
      if (vite.exitCode !== null) throw new Error(`Vite exited with ${vite.exitCode}`)
    }
    await new Promise((resolve) => setTimeout(resolve, 100))
  }
  if (!serverReady) throw new Error('Vite did not start within 30s')
  browser = await chromium.launch()
  page = await browser.newPage()
  await page.goto(baseUrl)
}, 60_000)

afterAll(async () => {
  await browser?.close()
  vite?.kill('SIGTERM')
})

async function mountBanner(): Promise<void> {
  await page.evaluate(async () => {
    const [{ default: Banner }, { mount, unmount }, { api }] = await Promise.all([
      import('/src/components/connections/FreePiAdBanner.svelte'),
      import('/@id/svelte'),
      import('/src/api/client.ts'),
    ])
    Object.assign(api, {
      freePiAd: (id: string) => fetch(`/api/free-pi/ad?connectionId=${encodeURIComponent(id)}`).then((r) => r.json()),
      freePiImpression: (connectionId: string, adId: string) =>
        fetch('/api/free-pi/ad/impression', { method: 'POST', body: JSON.stringify({ connectionId, adId }) }),
    })
    const target = document.createElement('div')
    document.body.append(target)
    const component = mount(Banner, { target, props: { connectionId: 'pi-runtime' } })
    Object.assign(window, { __freePiBanner: { component, target, unmount } })
  })
}

async function unmountBanner(): Promise<void> {
  await page.evaluate(async () => {
    const mounted = (window as unknown as { __freePiBanner?: { component: unknown; target: HTMLElement; unmount: (component: unknown) => void } }).__freePiBanner
    if (!mounted) return
    mounted.unmount(mounted.component)
    mounted.target.remove()
    delete (window as unknown as { __freePiBanner?: unknown }).__freePiBanner
  })
}

describe('Free Pi dashboard ad impression', () => {
  it('compiles component with render-gated impression, without visibility gating', () => {
    expect(compiled).toContain('api.freePiImpression')
    expect(source).toContain('{#if ad}')
    expect(source).not.toContain('IntersectionObserver')
    expect(source).not.toContain('watchAdView')
  })

  it('mounts component: reports once after ad renders; skips no-ad and disposed fetch', async () => {
    let impressions = 0
    let resolveImpression!: () => void
    const impressionReported = new Promise<void>((resolve) => { resolveImpression = resolve })
    let adPayload: { adId: string; creative: { title: string } } | null = {
      adId: 'rendered-ad',
      creative: { title: 'Runtime impression test' },
    }
    let renderedAdId = 'rendered-ad'
    let holdNext = false
    let release!: () => void
    let signalHeld!: () => void
    let heldRequest = new Promise<void>((resolve) => { signalHeld = resolve })
    let holdResponse = new Promise<void>((resolve) => { release = resolve })
    await page.route('**/api/free-pi/ad?**', async (route) => {
      if (holdNext) {
        holdNext = false
        signalHeld()
        await holdResponse
      }
      await route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ ad: adPayload }) })
    })
    await page.route('**/api/free-pi/ad/impression', async (route) => {
      expect(await route.request().postDataJSON()).toEqual({ connectionId: 'pi-runtime', adId: renderedAdId })
      await page.getByText('Runtime impression test', { exact: true }).waitFor({ state: 'visible' })
      impressions++
      await route.fulfill({ status: 200, contentType: 'application/json', body: '{"recorded":true}' })
      resolveImpression()
    })
    await mountBanner()
    await page.getByText('Runtime impression test', { exact: true }).waitFor()
    await impressionReported
    expect(impressions).toBe(1)
    await new Promise((resolve) => setTimeout(resolve, 100))
    expect(impressions).toBe(1)
    await unmountBanner()
    adPayload = null
    await mountBanner()
    await page.waitForTimeout(100)
    expect(impressions).toBe(1)
    await unmountBanner()
    renderedAdId = 'disposed-ad'
    adPayload = { adId: renderedAdId, creative: { title: 'Runtime impression test' } }
    holdNext = true
    heldRequest = new Promise<void>((resolve) => { signalHeld = resolve })
    holdResponse = new Promise<void>((resolve) => { release = resolve })
    await mountBanner()
    await heldRequest
    await unmountBanner()
    release()
    await page.waitForTimeout(100)
    expect(impressions).toBe(1)
  }, 60_000)
})
