/** The request list and its pager use one page size. */
import { afterAll, beforeAll, expect, test } from 'bun:test'
import type { Page } from '@playwright/test'

import { startDashboard, type Dashboard } from './harness'

const SLOW = 60_000
let app: Dashboard
let page: Page

beforeAll(async () => {
  app = await startDashboard(20616)
  page = app.page
}, 90_000)

afterAll(async () => {
  await app?.stop()
})

test('45 requests can be paged, and a new period starts at page 1', async () => {
  const asked: string[] = []
  await page.route('**/api/usage/request-details?*', (route) => {
    asked.push(new URL(route.request().url()).search)
    return route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        total: 45,
        details: [{ id: 'r1', model: 'm', provider: 'deepseek', timestamp: new Date().toISOString(), tokens: {}, latency: {} }],
      }),
    })
  })
  await page.goto(`${app.baseURL}/dashboard/usage`)
  await page.getByRole('button', { name: /Overview/ }).click()
  await page.getByRole('option', { name: 'Details' }).click()
  await page.getByRole('button', { name: 'Next' }).click()
  await page.getByText('(Page 2)').waitFor()
  expect(asked.at(-1)).toContain('limit=20&offset=20')
  await page.getByRole('button', { name: /Today/ }).click()
  const reread = page.waitForRequest(/offset=0&period=7d/)
  await page.getByRole('option', { name: 'Last 7 days' }).click()
  await reread
  await page.getByText('(Page 1)').waitFor()
}, SLOW)
