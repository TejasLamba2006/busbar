/** With login off and no cookie, the lockouts refusal must not empty the Security page. */
import { afterAll, beforeAll, expect, test } from 'bun:test'
import type { Page } from '@playwright/test'

import { startDashboard, type Dashboard } from './harness'

const SLOW = 60_000
let app: Dashboard
let page: Page

beforeAll(async () => {
  app = await startDashboard(20614)
  page = app.page
}, 90_000)

afterAll(async () => {
  await app?.stop()
})

test('the rest of the page renders', async () => {
  const saved = await page.request.put(`${app.baseURL}/api/settings`, { data: { requireLogin: false } })
  expect(saved.ok()).toBe(true)
  await page.context().clearCookies()
  await page.goto(`${app.baseURL}/dashboard/security`)
  await page.getByText(/Lockouts are unavailable/).waitFor()
  await page.getByRole('button', { name: 'New policy' }).waitFor()
}, SLOW)
