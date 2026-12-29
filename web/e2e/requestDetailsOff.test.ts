/**
 * Request details are off on a new install. The pages that are built from them
 * stay empty then, and have to say why.
 */

import { afterAll, beforeAll, expect, test } from 'bun:test'

import type { Page } from '@playwright/test'

import { startDashboard, type Dashboard } from './harness'

const SLOW = 60_000

let app: Dashboard
let page: Page

beforeAll(async () => {
  app = await startDashboard(20583)
  page = app.page
}, 90_000)

afterAll(async () => {
  await app?.stop()
})

async function openDetails() {
  await page.goto(`${app.baseURL}/dashboard/usage`)
  await page.getByRole('button', { name: /Overview/ }).click()
  await page.getByRole('option', { name: 'Details' }).click()
}

test('the request list says that request details are off, until they are on', async () => {
  const note = page.getByText(/Request details are off, so new requests are not listed here/)
  await openDetails()
  await note.waitFor()

  const saved = await page.request.put(`${app.baseURL}/api/settings`, { data: { enableObservability: true } })
  expect(saved.ok()).toBe(true)
  await openDetails()
  await page.getByRole('heading', { name: 'Recent Request Details' }).waitFor()
  await page.getByText('No request details recorded yet.').waitFor()
  expect(await note.count()).toBe(0)
}, SLOW)

test('a tested model says why "Last failed" cannot appear', async () => {
  await page.request.put(`${app.baseURL}/api/settings`, { data: { enableObservability: false } })
  await page.route('**/api/models/test', (route) =>
    route.fulfill({ status: 200, contentType: 'application/json', body: '{"ok":true,"latencyMs":5}' }),
  )
  await page.goto(`${app.baseURL}/dashboard/providers/deepseek`)
  await page.getByRole('button', { name: 'Model actions' }).waitFor()
  const note = page.getByTestId('last-failed-off')
  expect(await note.count()).toBe(0)
  await page.getByRole('button', { name: 'Model actions' }).click()
  await page.getByRole('menuitem', { name: /Check All Models/ }).click()
  await note.waitFor()
}, SLOW)
