/**
 * The fields of an account that live in `providerSpecificData`: the limit of
 * requests at once, and the search engine ID of a Google search account. The
 * server returns only the fields it knows, so a field that saves and then
 * comes back empty is what these tests look for.
 */

import { afterAll, beforeAll, describe, expect, test } from 'bun:test'

import type { Page } from '@playwright/test'

import { startDashboard, type Dashboard } from './harness'

const SLOW = 60_000

let app: Dashboard
let page: Page

type Row = { id: string; provider: string; name: string; providerSpecificData?: Record<string, unknown> }

async function rows(provider: string): Promise<Row[]> {
  const res = await page.request.get(`${app.baseURL}/api/connections`)
  return ((await res.json()) as Row[]).filter((row) => row.provider === provider)
}

async function openEdit(provider: string) {
  await page.goto(`${app.baseURL}/dashboard/providers/${provider}`)
  await page.getByRole('button', { name: 'Actions for this connection' }).first().click()
  await page.getByRole('menuitem', { name: 'Edit' }).click()
  await page.getByRole('button', { name: 'Save' }).waitFor()
}

async function saveEdit() {
  const saved = page.waitForResponse(
    (res) => res.url().includes('/api/connections/') && res.request().method() !== 'GET',
  )
  await page.getByRole('button', { name: 'Save' }).click()
  expect((await saved).ok()).toBe(true)
}

beforeAll(async () => {
  app = await startDashboard(20581)
  page = app.page
  await page.route('**/api/providers/validate', (route) =>
    route.fulfill({ status: 200, contentType: 'application/json', body: '{"supported":false}' }),
  )
  const created = await page.request.post(`${app.baseURL}/api/connections`, {
    data: { provider: 'deepseek', authType: 'apikey', name: 'limited', apiKey: 'sk-e2e-not-a-real-key' },
  })
  expect(created.ok()).toBe(true)
}, 90_000)

afterAll(async () => {
  await app?.stop()
})

describe('account fields', () => {
  test('the limit of requests at once is saved, shown again and cleared', async () => {
    await openEdit('deepseek')
    await page.getByLabel('Requests at once').fill('3')
    await saveEdit()
    expect((await rows('deepseek'))[0]?.providerSpecificData?.maxConcurrent).toBe(3)

    await openEdit('deepseek')
    expect(await page.getByLabel('Requests at once').inputValue()).toBe('3')
    await page.getByLabel('Requests at once').fill('')
    await saveEdit()
    expect((await rows('deepseek'))[0]?.providerSpecificData?.maxConcurrent).toBeUndefined()
  }, SLOW)

  test('the media page asks for the search engine ID', async () => {
    await page.goto(`${app.baseURL}/dashboard/media-providers/web/google-pse`)
    await page.getByRole('button', { name: /Add Connection/i }).first().click()
    await page.locator('input[placeholder="Enter API key"]').fill('google-e2e-not-a-real-key')
    await page.getByRole('button', { name: 'Add Connection', exact: true }).last().click()
    await page.getByText('Search engine ID (cx) is required.').waitFor()
    await page.locator('#new-search-engine-id').fill('engine-1')
    const saved = page.waitForResponse(
      (res) => res.url().endsWith('/api/connections') && res.request().method() === 'POST',
    )
    await page.getByRole('button', { name: 'Add Connection', exact: true }).last().click()
    expect((await saved).ok()).toBe(true)
    expect((await rows('google-pse'))[0]?.providerSpecificData?.cx).toBe('engine-1')
  }, SLOW)

  test('the search engine ID can be changed on the provider page', async () => {
    await openEdit('google-pse')
    expect(await page.getByLabel('Search engine ID (cx)').inputValue()).toBe('engine-1')
    await page.getByLabel('Search engine ID (cx)').fill('engine-2')
    await saveEdit()
    expect((await rows('google-pse'))[0]?.providerSpecificData?.cx).toBe('engine-2')
  }, SLOW)

  test('the provider page asks for the search engine ID', async () => {
    await page.goto(`${app.baseURL}/dashboard/providers/google-pse`)
    // The button ends in "Add" once the provider has an account, and an icon name stands before it.
    await page.getByRole('button', { name: /^(add|key) Add/ }).first().click()
    await page.locator('#connName').fill('second')
    await page.locator('#connApiKey').fill('google-e2e-not-a-real-key')
    await page.locator('#connSearchEngineId').fill('engine-3')
    const saved = page.waitForResponse(
      (res) => res.url().endsWith('/api/connections') && res.request().method() === 'POST',
    )
    await page.getByRole('button', { name: 'Save' }).click()
    expect((await saved).ok()).toBe(true)
    const added = (await rows('google-pse')).find((row) => row.name === 'second')
    expect(added?.providerSpecificData?.cx).toBe('engine-3')
  }, SLOW)
})
