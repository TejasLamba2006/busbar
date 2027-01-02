/**
 * The account list acts only on the rows it shows, moves the row that was
 * clicked, reads each quota once, and saving the account order keeps the other
 * providers' strategies.
 */
import { afterAll, beforeAll, describe, expect, test } from 'bun:test'
import type { Page } from '@playwright/test'
import { startDashboard, type Dashboard } from './harness'

const PORT = 20591
const PROVIDER = 'deepseek'
const NAMES = ['list-one', 'list-two', 'list-three']
const SLOW = 60_000

let app: Dashboard
let page: Page
const ids: string[] = []
const usageReads: string[] = []

async function serverNames(): Promise<string[]> {
  const res = await page.request.get(`${app.baseURL}/api/connections`)
  const rows = (await res.json()) as { provider: string; name: string; priority: number }[]
  return rows
    .filter((r) => r.provider === PROVIDER)
    .sort((a, b) => a.priority - b.priority)
    .map((r) => r.name)
}

beforeAll(async () => {
  app = await startDashboard(PORT)
  page = app.page
  for (const name of NAMES) {
    const created = await page.request.post(`${app.baseURL}/api/connections`, {
      data: { provider: PROVIDER, authType: 'apikey', name, apiKey: 'sk-e2e-not-a-real-key' },
    })
    expect(created.ok()).toBe(true)
  }
  const rows = (await (await page.request.get(`${app.baseURL}/api/connections`)).json()) as { id: string; name: string }[]
  for (const name of NAMES) ids.push(rows.find((r) => r.name === name)!.id)
  const saved = await page.request.put(`${app.baseURL}/api/settings`, {
    data: { providerStrategies: { cohere: { fallbackStrategy: 'round-robin', stickyRoundRobinLimit: 2 } } },
  })
  expect(saved.ok()).toBe(true)
  // The last account reads as failing, without a real upstream to fail.
  await page.route('**/api/connections', async (route) => {
    if (route.request().method() !== 'GET') return route.continue()
    const response = await route.fetch()
    const list = (await response.json()) as { name: string }[]
    await route.fulfill({
      response,
      json: list.map((r) => (r.name === 'list-three' ? { ...r, testStatus: 'error', lastError: '401: rejected' } : r)),
    })
  })
  page.on('request', (request) => {
    const id = new URL(request.url()).pathname.replace('/api/usage/', '')
    if (ids.includes(id)) usageReads.push(id)
  })
  await page.goto(`${app.baseURL}/dashboard/providers/${PROVIDER}`)
  await page.getByRole('row').filter({ hasText: 'list-three' }).waitFor({ timeout: SLOW })
}, 90_000)

afterAll(async () => {
  await app?.stop()
})

describe('provider account list', () => {
  test('move down sends the clicked account and quotas are not read again', async () => {
    const row = page.getByRole('row').filter({ hasText: 'list-one' })
    await row.getByRole('button', { name: 'Actions for this connection' }).click()
    const moved = page.waitForRequest((r) => r.url().endsWith(`/api/connections/${ids[0]}/reorder`))
    const reloaded = page.waitForResponse((r) => r.url().endsWith('/api/connections'))
    await page.getByRole('menuitem', { name: 'Move down' }).click()
    await moved
    await reloaded
    expect(await serverNames()).toEqual(['list-two', 'list-one', 'list-three'])
    expect([...usageReads].sort()).toEqual([...ids].sort())
  }, SLOW)

  test('saving the account order keeps other providers', async () => {
    const saved = page.waitForResponse((r) => r.url().endsWith('/api/settings') && r.request().method() === 'PUT')
    await page.getByRole('combobox', { name: 'Account order' }).selectOption('turns')
    await saved
    const settings = (await (await page.request.get(`${app.baseURL}/api/settings`)).json()) as {
      providerStrategies: Record<string, { fallbackStrategy?: string }>
    }
    expect(settings.providerStrategies.cohere?.fallbackStrategy).toBe('round-robin')
    expect(settings.providerStrategies[PROVIDER]?.fallbackStrategy).toBe('round-robin')
  }, SLOW)

  test('select all under the filter deletes only the shown account', async () => {
    await page.getByRole('button', { name: 'Account actions' }).click()
    await page.getByRole('menuitemcheckbox', { name: 'Show failing or banned only' }).click()
    await page.getByRole('checkbox', { name: 'Select all accounts' }).check()
    await page.getByRole('toolbar', { name: 'Selected accounts' }).getByRole('button', { name: 'Delete' }).click()
    const dialog = page.getByRole('dialog', { name: 'Delete 1 account' })
    await dialog.getByRole('button', { name: 'Delete' }).click()
    await dialog.waitFor({ state: 'hidden' })
    expect(await serverNames()).toEqual(['list-two', 'list-one'])
  }, SLOW)
})
