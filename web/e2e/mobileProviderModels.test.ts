/**
 * Provider model rows on a phone-width viewport.
 *
 * The row keeps the id, copy, the row menu and the switch; the shared provider
 * prefix is in the copied id only, so the whole model id stays readable.
 */
import { afterAll, beforeAll, describe, expect, test } from 'bun:test'
import type { Page } from '@playwright/test'
import { startDashboard, type Dashboard } from './harness'

const PORT = 20481
const PROVIDER = 'autoclaw'
const VIEWPORT = { width: 353, height: 784 }

let app: Dashboard
let page: Page

beforeAll(async () => {
  app = await startDashboard(PORT)
  page = app.page
  await page.setViewportSize(VIEWPORT)
  await page.goto(`${app.baseURL}/dashboard/providers/${PROVIDER}`)
  await page.locator('code').first().waitFor({ state: 'visible' })
}, 90_000)

afterAll(async () => {
  await app.stop()
})

describe('provider model rows on a phone viewport', () => {
  test('no model id truncates', async () => {
    const ids = await page.$$eval('tr[data-model] code', (codes) =>
      codes.map((c) => ({ text: c.textContent ?? '', clientWidth: c.clientWidth, scrollWidth: c.scrollWidth })),
    )
    expect(ids.length).toBeGreaterThan(0)
    for (const id of ids) {
      expect(id.scrollWidth, `${id.text} is clipped`).toBeLessThanOrEqual(id.clientWidth + 1)
    }
  })

  test('a row keeps its content inside its border and the page does not scroll sideways', async () => {
    const overflowing = await page.$$eval('tr[data-model]', (rows) =>
      rows.flatMap((row) => {
        const rect = row.getBoundingClientRect()
        return Array.from(row.querySelectorAll('button, code, p')).flatMap((node) => {
          const box = node.getBoundingClientRect()
          if (box.width === 0) return []
          return box.right > rect.right + 1 || box.left < rect.left - 1 ? [node.outerHTML.slice(0, 80)] : []
        })
      }),
    )
    expect(overflowing).toEqual([])
    expect(await page.evaluate(() => document.querySelector('main')!.scrollWidth - document.querySelector('main')!.clientWidth)).toBeLessThanOrEqual(0)
  })
})
