/**
 * Settings › Save Changes on a new installation, where nothing is stored yet.
 *
 * The page showed "Require a password" as off and request details as on until the first save, and
 * then stored both: changing any other setting opened the dashboard to everyone.
 */
import { afterAll, beforeAll, expect, test } from 'bun:test'
import type { Page } from '@playwright/test'

import { startDashboard, type Dashboard } from './harness'

const SLOW = 30_000
let app: Dashboard
let page: Page

beforeAll(async () => {
  app = await startDashboard(20474)
  page = app.page
}, SLOW)

afterAll(async () => {
  await app.stop()
})

const read = (path: string) => page.evaluate(async (path) => (await fetch(path)).json(), path)

async function save() {
  const saved = page.waitForResponse((r) => r.url().endsWith('/api/settings') && r.request().method() !== 'GET')
  await page.getByRole('button', { name: 'Save Changes' }).click()
  expect((await saved).status()).toBe(200)
}

test(
  'the first save keeps the login and leaves request details off',
  async () => {
    await page.goto(`${app.baseURL}/dashboard/profile`)
    const login = page.getByRole('switch', { name: 'Require a password for the dashboard' })
    await login.waitFor({ timeout: 10_000 })
    expect(await login.getAttribute('aria-checked')).toBe('true')

    await page.getByRole('switch', { name: 'Enable Global System Prompt' }).click()
    await save()
    expect((await read('/api/settings')).systemPromptEnabled).toBe(true)
    expect((await read('/api/auth/status')).requireLogin).toBe(true)
    expect((await read('/api/usage/request-log')).observability.enabled).toBe(false)

    await page.getByRole('switch', { name: 'Enable Observability' }).click()
    await save()
    expect((await read('/api/usage/request-log')).observability.enabled).toBe(true)
  },
  SLOW,
)
