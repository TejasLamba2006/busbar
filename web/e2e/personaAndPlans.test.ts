/** Persona loads keys once; bulk preset delete and plan delete ask first. */
import { afterAll, beforeAll, expect, test } from 'bun:test'
import type { Page } from '@playwright/test'

import { startDashboard, type Dashboard } from './harness'

const SLOW = 60_000
let app: Dashboard
let page: Page

beforeAll(async () => {
  app = await startDashboard(20613)
  page = app.page
}, 90_000)

afterAll(async () => {
  await app?.stop()
})

async function showEveryPage() {
  const saved = await page.request.put(`${app.baseURL}/api/settings`, {
    data: { navVisibility: { hidden: [], order: [] } },
  })
  expect(saved.ok()).toBe(true)
}

test('with no API key the Persona page stops asking for keys', async () => {
  await showEveryPage()
  let reads = 0
  await page.route('**/api/keys', (route) => {
    reads += 1
    return route.fulfill({ status: 200, contentType: 'application/json', body: '[]' })
  })
  await page.goto(`${app.baseURL}/dashboard/jailbreak`)
  await page.getByLabel('Model id to test').waitFor()
  await page.waitForTimeout(1000)
  // A few one-off loads; the loop made hundreds.
  expect(reads).toBeLessThanOrEqual(6)
  await page.unroute('**/api/keys')
}, SLOW)

test('a refused confirmation keeps the selected presets', async () => {
  await showEveryPage()
  const seeded = await page.request.put(`${app.baseURL}/api/jailbreak/presets`, {
    data: { id: 'e2e-keep', name: 'Keep me', prompt: 'p' },
  })
  expect(seeded.ok()).toBe(true)
  await page.goto(`${app.baseURL}/dashboard/jailbreak`)
  await page.getByLabel('Filter presets').fill('Keep me')
  await page.getByRole('checkbox', { name: 'Select Keep me' }).check()
  const asked: string[] = []
  page.once('dialog', (dialog) => {
    asked.push(dialog.message())
    void dialog.dismiss()
  })
  await page.getByRole('button', { name: 'Delete', exact: true }).click()
  expect(asked).toEqual(['Delete 1 selected preset(s)? This cannot be undone.'])
  await page.getByRole('checkbox', { name: 'Select Keep me' }).waitFor()
}, SLOW)

test('a refused confirmation keeps the plan', async () => {
  await showEveryPage()
  const made = await page.request.post(`${app.baseURL}/api/plans`, { data: { name: 'Team', limitTokens: 1000 } })
  expect(made.ok()).toBe(true)
  await page.goto(`${app.baseURL}/dashboard/plans`)
  const asked: string[] = []
  page.once('dialog', (dialog) => {
    asked.push(dialog.message())
    void dialog.dismiss()
  })
  await page.getByTitle('Delete plan').click()
  expect(asked).toEqual(['Delete plan "Team"? This cannot be undone.'])
  const plans = await (await page.request.get(`${app.baseURL}/api/plans`)).text()
  expect(plans).toContain('Team')
}, SLOW)
