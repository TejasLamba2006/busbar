/**
 * Ordering provider sections on Quota Tracker (`AGENTS.md` §6.H).
 *
 * The unit tests cover `orderProviderGroups` in isolation; this suite pins
 * the real DOM controls (row menu entries, boundary disabled state, and reload
 * persistence via localStorage) against a running gateway.
 */
import { afterAll, beforeAll, describe, expect, test } from 'bun:test'
import type { Page } from '@playwright/test'

import { startDashboard, type Dashboard } from './harness'

const PORT = 20557
const SLOW = 30_000

let app: Dashboard
let page: Page

async function seed(page: Page, baseURL: string, provider: string, name: string): Promise<void> {
  const res = await page.request.post(`${baseURL}/api/connections`, {
    data: { provider, authType: 'oauth', name, providerSpecificData: { authMethod: 'oauth' } },
  })
  if (!res.ok()) throw new Error(`seed ${provider}: ${res.status()} ${await res.text()}`)
}

async function sectionTitles(): Promise<string[]> {
  return page
    .locator('tbody[data-provider] button[aria-expanded] span.truncate')
    .evaluateAll((els) => els.map((el) => (el.textContent ?? '').trim()))
}

beforeAll(async () => {
  app = await startDashboard(PORT)
  page = app.page
  await seed(page, app.baseURL, 'codex', 'e2e-order-codex')
  await seed(page, app.baseURL, 'antigravity', 'e2e-order-antigravity')

  await page.route('**/api/usage/*', (route) =>
    route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ quotas: {} }) }),
  )
  await page.goto(`${app.baseURL}/dashboard/quota`)
  await page.locator('tbody[data-provider] button[aria-expanded]').nth(1).waitFor({ timeout: SLOW })
}, SLOW)

afterAll(async () => {
  await app.stop()
})

/** Moves a provider through the row menu of its account. */
async function move(account: string, direction: 'up' | 'down'): Promise<void> {
  await page.getByRole('button', { name: `Actions for ${account}` }).click()
  await page.getByRole('menuitem', { name: `Move provider ${direction}` }).click()
}

describe('quota provider section ordering', () => {
  test('reorders providers from the row menu and persists across reload', async () => {
    await page.getByRole('combobox', { name: 'Sort accounts' }).selectOption('mine')
    const initial = await sectionTitles()
    expect(initial.length).toBe(2)
    const [first, second] = initial
    const accountOf = async (index: number) =>
      (await page.locator('tbody[data-account] th p').nth(index).innerText()).trim()
    const top = await accountOf(0)

    await page.getByRole('button', { name: `Actions for ${top}` }).click()
    expect(await page.getByRole('menuitem', { name: 'Move provider up' }).isDisabled()).toBe(true)
    await page.keyboard.press('Escape')

    await move(top, 'down')
    expect(await sectionTitles()).toEqual([second, first])

    await page.reload()
    await page.locator('tbody[data-provider] button[aria-expanded]').nth(1).waitFor({ timeout: SLOW })
    expect(await sectionTitles()).toEqual([second, first])

    await move(top, 'up')
    expect(await sectionTitles()).toEqual([first, second])
  }, SLOW)
})
