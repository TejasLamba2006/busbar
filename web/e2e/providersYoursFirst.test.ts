/**
 * The Providers page lists the operator's own providers first, and one search
 * box finds a provider by its name or by a model it serves.
 */
import { afterAll, beforeAll, describe, expect, test } from 'bun:test'
import type { Page } from '@playwright/test'
import { startDashboard, type Dashboard } from './harness'

const SLOW = 60_000

let app: Dashboard
let page: Page

beforeAll(async () => {
  app = await startDashboard(20617)
  page = app.page
}, SLOW)

afterAll(async () => {
  await app.stop()
})

describe('providers overview', () => {
  test('an added provider moves to Yours, above the rest, and search keeps working', async () => {
    const created = await page.request.post(`${app.baseURL}/api/connections`, {
      data: { provider: 'deepseek', name: 'mine', apiKey: 'sk-e2e', authType: 'apikey', isActive: 1 },
    })
    expect(created.ok()).toBe(true)
    await page.goto(`${app.baseURL}/dashboard/providers`)

    const yours = page.getByRole('list', { name: /^Yours/ })
    await yours.getByRole('button', { name: 'DeepSeek', exact: true }).waitFor({ timeout: 15_000 })
    await expect(yours.getByRole('listitem').count()).resolves.toBe(1)
    await expect(page.getByRole('main').getByRole('heading', { level: 2 }).first().innerText()).resolves.toContain('Yours')

    const search = page.getByRole('searchbox', { name: 'Search providers or models' })
    await search.fill('deepseek-v4-pro')
    await yours.getByRole('button', { name: 'DeepSeek', exact: true }).waitFor()
    await search.fill('no-such-provider-or-model')
    await page.getByText('No providers match your search or filters.').waitFor()
    await page.getByRole('button', { name: 'Clear filters' }).click()
    await yours.waitFor()

    await page.getByRole('button', { name: 'Page actions' }).click()
    await page.getByRole('menuitem', { name: /Test all accounts/ }).waitFor()
    await page.keyboard.press('Escape')
    await page.getByRole('menu').waitFor({ state: 'detached' })

    await yours.getByRole('button', { name: 'DeepSeek', exact: true }).click()
    await page.waitForURL('**/dashboard/providers/deepseek')
    await page.goBack()
    await yours.waitFor()
  }, SLOW)
})
