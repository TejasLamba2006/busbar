/**
 * A provider with existing connections must keep one clearly labelled action
 * for adding another connection. The add controls used to live only in the
 * empty state, leaving populated providers with either no labelled action or
 * duplicate actions depending on the selected tab.
 */

import { afterAll, beforeAll, describe, expect, test } from 'bun:test'

import { startDashboard, type Dashboard } from './harness'

const SLOW = 60_000

let app: Dashboard

beforeAll(async () => {
  app = await startDashboard(20542)
  await app.page.evaluate(async () => {
    for (const name of ['First Gemini Account', 'Second Gemini Account']) {
      const response = await fetch('/api/connections', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          provider: 'gemini-cli',
          authType: 'oauth',
          name,
          data: JSON.stringify({ accessToken: 'e2e-token', email: `${name.replaceAll(' ', '-').toLowerCase()}@example.com` }),
        }),
      })
      if (!response.ok) throw new Error(`Could not seed ${name}: ${response.status}`)
    }
  })
}, SLOW)

afterAll(async () => {
  await app?.stop()
})

describe('provider add connection action', () => {
  test('two existing connections still show exactly one Add Connection button', async () => {
    const page = app.page
    await page.goto(`${app.baseURL}/dashboard/providers/gemini-cli`)

    await page.getByText('First Gemini Account', { exact: true }).first().waitFor()
    await page.getByText('Second Gemini Account', { exact: true }).first().waitFor()

    const addButtons = page.getByRole('button', { name: /Add Connection$/ })
    await expect(addButtons.count()).resolves.toBe(1)
    await addButtons.click()
    await page.getByRole('heading', { name: 'Connect Gemini CLI' }).waitFor()
  }, SLOW)
})
