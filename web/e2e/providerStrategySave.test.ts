/** Saving one provider's routing must keep the other providers' entries. */
import { afterAll, beforeAll, expect, test } from 'bun:test'
import type { Page } from '@playwright/test'

import { startDashboard, type Dashboard } from './harness'

const SLOW = 60_000
let app: Dashboard
let page: Page

beforeAll(async () => {
  app = await startDashboard(20611)
  page = app.page
}, 90_000)

afterAll(async () => {
  await app?.stop()
})

test('a Round Robin toggle keeps the other provider', async () => {
  const other = { fallbackStrategy: 'round-robin', stickyRoundRobinLimit: 3 }
  await page.request.post(`${app.baseURL}/api/providers`, {
    data: { provider: 'deepseek', authType: 'apikey', name: 'one', apiKey: 'sk-e2e-not-a-real-key' },
  })
  const stored = await page.request.put(`${app.baseURL}/api/settings`, {
    data: { providerStrategies: { openai: other } },
  })
  expect(stored.ok()).toBe(true)
  await page.goto(`${app.baseURL}/dashboard/providers/deepseek`)
  const saved = page.waitForResponse((r) => r.url().endsWith('/api/settings') && r.request().method() === 'PUT')
  await page.getByRole('switch', { name: 'Toggle Round Robin' }).click()
  expect((await saved).status()).toBe(200)
  const after = await (await page.request.get(`${app.baseURL}/api/settings`)).json()
  expect(after.providerStrategies.openai).toEqual(other)
  expect(after.providerStrategies.deepseek.fallbackStrategy).toBe('round-robin')
}, SLOW)
