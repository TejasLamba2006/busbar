/**
 * One line per account on Quota Tracker: a used-up account stays listed by
 * default with its reset time, and an unlimited plan is not confused with a
 * usage figure whose limit is unpublished.
 */
import { afterAll, beforeAll, describe, expect, test } from 'bun:test'
import type { Page } from '@playwright/test'

import { startDashboard, type Dashboard } from './harness'

const PORT = 20587
const SLOW = 30_000

let app: Dashboard
let page: Page

const row = (name: string) => page.locator('tbody[data-account]').filter({ hasText: name })

beforeAll(async () => {
  app = await startDashboard(PORT)
  page = app.page
  const resetAt = new Date(Date.now() + 3 * 3_600_000).toISOString()
  for (const [provider, authType, name, quota] of [
    ['kiro', 'oauth', 'e2e-spent', { used: 50, total: 50, resetAt }],
    ['kiro', 'oauth', 'e2e-unlimited', { used: 7, total: 0, unlimited: true }],
    ['jarvislabs', 'apikey', 'e2e-usage-only', { used: 9, total: 0, unlimited: true, limitUnknown: true }],
  ] as const) {
    const res = await page.request.post(`${app.baseURL}/api/connections`, {
      data: { provider, authType, name, apiKey: 'e2e-key' },
    })
    expect(res.ok()).toBe(true)
    const { id } = (await res.json()) as { id: string }
    await page.route(`**/api/usage/${id}`, (route) => route.fulfill({ json: { quotas: { credit: quota } } }))
  }
  await page.addInitScript(() => localStorage.setItem('quotaAutoRefresh', 'false'))
  await page.goto(`${app.baseURL}/dashboard/quota`)
}, SLOW)

afterAll(async () => {
  await app?.stop()
})

describe('quota rows', () => {
  test('lists a used-up account by default with its reset time', async () => {
    expect(await page.getByRole('combobox', { name: 'Filter accounts by status' }).inputValue()).toBe('all')
    await row('e2e-spent').getByText('Exhausted', { exact: true }).waitFor({ timeout: SLOW })
    await row('e2e-spent').getByText(/^Resets in /).waitFor()
  }, SLOW)

  test('tells unlimited apart from an unknown limit', async () => {
    await row('e2e-unlimited').getByText('Unlimited', { exact: true }).waitFor({ timeout: SLOW })
    await row('e2e-usage-only').getByText('Unknown limit', { exact: true }).waitFor({ timeout: SLOW })
  }, SLOW)

  test('a bulk action names its count before it runs', async () => {
    await page.getByRole('button', { name: 'Quota tracker actions' }).click()
    await page.getByRole('menuitem', { name: 'Disable depleted accounts' }).click()
    await page.getByText('Turn off 1 account?').waitFor()
    await page.getByRole('button', { name: 'Cancel' }).click()
    expect(await row('e2e-spent').getByRole('switch').getAttribute('aria-checked')).toBe('true')
  }, SLOW)
})
