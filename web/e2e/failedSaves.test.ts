/** A save the server refuses must show the stored value again and say why. */
import { afterAll, beforeAll, expect, test } from 'bun:test'
import type { Page } from '@playwright/test'

import { startDashboard, type Dashboard } from './harness'

const SLOW = 60_000
let app: Dashboard
let page: Page

beforeAll(async () => {
  app = await startDashboard(20615)
  page = app.page
}, 90_000)

afterAll(async () => {
  await app?.stop()
})

async function refuseSaves() {
  await page.route('**/api/settings', (route) =>
    route.request().method() === 'GET'
      ? route.continue()
      : route.fulfill({ status: 500, contentType: 'application/json', body: '{"error":"disk full"}' }),
  )
}

test('Token Saver rolls back and does not say Applied', async () => {
  await refuseSaves()
  const alerts: string[] = []
  page.on('dialog', (dialog) => {
    alerts.push(dialog.message())
    void dialog.accept()
  })
  await page.goto(`${app.baseURL}/dashboard/token-saver`)
  const dedup = page.getByRole('switch', { name: 'Deduplicate repeated tool output' })
  await dedup.click()
  await page.waitForFunction(
    () => document.querySelector('[aria-label="Deduplicate repeated tool output"]')?.getAttribute('aria-checked') === 'false',
  )
  await page.getByRole('button', { name: /Apply$/ }).click()
  await page.waitForTimeout(500)
  expect(await page.getByRole('button', { name: /Applied/ }).count()).toBe(0)
  expect(alerts).toEqual(['Failed to save: disk full', 'Failed to save: disk full'])
  page.removeAllListeners('dialog')
  await page.unroute('**/api/settings')
}, SLOW)

test('the media proxy card rolls back', async () => {
  const made = await page.request.post(`${app.baseURL}/api/proxy-pools`, {
    data: { name: 'e2e pool', proxyUrl: 'http://127.0.0.1:9' },
  })
  expect(made.ok()).toBe(true)
  await refuseSaves()
  const alerts: string[] = []
  page.on('dialog', (dialog) => {
    alerts.push(dialog.message())
    void dialog.accept()
  })
  await page.goto(`${app.baseURL}/dashboard/media-providers/tts/edge-tts`)
  const pool = page.locator('#no-auth-proxy-pool')
  const direct = await pool.inputValue()
  await pool.selectOption({ label: 'e2e pool' })
  await page.waitForFunction(
    (value) => (document.querySelector('#no-auth-proxy-pool') as HTMLSelectElement | null)?.value === value,
    direct,
  )
  expect(alerts).toEqual(['Failed to save proxy config: disk full'])
}, SLOW)
