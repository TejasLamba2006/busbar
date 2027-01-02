/** A remote login on the default password gets instructions, not a form that cannot succeed. */
import { afterAll, beforeAll, expect, test } from 'bun:test'
import type { Page } from '@playwright/test'

import { startDashboard, type Dashboard } from './harness'

const SLOW = 60_000
let app: Dashboard
let page: Page

beforeAll(async () => {
  app = await startDashboard(20612)
  page = app.page
}, 90_000)

afterAll(async () => {
  await app?.stop()
})

test('no password form is offered', async () => {
  await page.context().clearCookies()
  // The harness only reaches the gateway over loopback, so the remote refusal is replayed.
  await page.route('**/api/auth/login', (route) =>
    route.fulfill({
      status: 403,
      contentType: 'application/json',
      body: '{"success":false,"error":"Default password must be changed before remote access.","mustChangePassword":true}',
    }),
  )
  await page.goto(`${app.baseURL}/login`)
  await page.locator('#login-password').fill('123456')
  await page.getByRole('button', { name: 'Login', exact: true }).click()
  await page.getByText('INITIAL_PASSWORD').waitFor()
  expect(await page.locator('input[type="password"]').count()).toBe(0)
}, SLOW)
