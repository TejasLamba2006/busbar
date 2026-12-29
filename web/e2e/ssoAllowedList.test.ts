/**
 * The list of people who may sign in with SSO, on the settings page: it is
 * shown, saved with the other settings, and a bad entry is refused.
 */

import { afterAll, beforeAll, expect, test } from 'bun:test'

import type { Page } from '@playwright/test'

import { startDashboard, type Dashboard } from './harness'

const SLOW = 60_000

let app: Dashboard
let page: Page

beforeAll(async () => {
  app = await startDashboard(20585)
  page = app.page
}, 90_000)

afterAll(async () => {
  await app?.stop()
})

test('the list is shown, sent with the other settings, and checked', async () => {
  const stored = await page.request.put(`${app.baseURL}/api/settings`, {
    data: { ssoAllowedEmails: ['Boss@Example.com', 'example.org'] },
  })
  expect(stored.ok()).toBe(true)

  page.on('dialog', (dialog) => void dialog.accept())
  await page.goto(`${app.baseURL}/dashboard/profile`)
  await page.locator('#auth-mode-select').selectOption('oidc')
  const list = page.getByLabel('Allowed emails or domains')
  await page.waitForFunction(() => (document.querySelector('#sso-allowed') as HTMLTextAreaElement | null)?.value)
  expect(await list.inputValue()).toBe('boss@example.com\nexample.org')

  await list.fill('*.example.com')
  const answer = page.waitForResponse(
    (res) => res.url().endsWith('/api/settings') && res.request().method() !== 'GET',
  )
  await page.getByRole('button', { name: 'Save Changes' }).click()
  const res = await answer
  expect(res.request().postDataJSON().ssoAllowedEmails).toEqual(['*.example.com'])
  expect(res.status()).toBe(400)
  expect(await res.text()).toContain('ssoAllowedEmails')
}, SLOW)
