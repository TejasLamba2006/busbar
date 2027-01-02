/**
 * AutoClaw daily sign-in Claim button, driven through the real dashboard.
 *
 * AutoClaw has no background check-in loop by design: the operator's click
 * in the Quota Tracker is the only traffic the gateway makes to the vendor,
 * so it cannot look like polling bot traffic. The signed claim itself
 * (card → claim → re-read, 6503xx mapping, refresh-on-401) is covered by the
 * Go handler tests against a fake upstream; what only a browser can prove
 * is that the button exists on the account's quota card and that pressing
 * it actually reaches `POST /api/autoclaw/checkins/{connectionId}`
 * (AGENTS.md §6.H).
 *
 * On `main` neither the button nor the endpoint exists: the claim button
 * never appears on the card, and the POST answers 404.
 */

import { afterAll, beforeAll, describe, expect, test } from 'bun:test'
import type { Page } from '@playwright/test'
import { startDashboard, type Dashboard } from './harness'

const PORT = 20571
const TIMEOUT = 60_000

let app: Dashboard
let page: Page
let connectionId = ''

beforeAll(async () => {
  app = await startDashboard(PORT)
  page = app.page

  const res = await page.request.post(`${app.baseURL}/api/connections`, {
    data: {
      provider: 'autoclaw',
      authType: 'oauth',
      name: 'e2e-autoclaw',
      apiKey: 'dummy-refresh|11111111-2222-3333-4444-555555555555|dummy-app-key',
    },
  })
  if (!res.ok()) {
    throw new Error(`seed autoclaw connection: ${res.status()} ${await res.text()}`)
  }
  const created: unknown = await res.json()
  if (
    !created ||
    typeof created !== 'object' ||
    !('id' in created) ||
    typeof created.id !== 'string' ||
    created.id === ''
  ) {
    throw new Error('connection create did not return an id')
  }
  connectionId = created.id

  // The quota card fetches usage for the row; answer it locally so the card
  // renders without a real AutoClaw account behind it. The claim endpoint is
  // intercepted too, so the click asserts the UI wiring against a known
  // answer instead of depending on the vendor reachable from the runner —
  // the signed claim flow itself is covered by the Go handler tests against
  // a fake upstream.
  await page.route(`**/api/usage/${connectionId}`, (route) =>
    route.fulfill({
      json: { plan: 'AutoClaw', quotas: {} },
    }),
  )
  await page.route(`**/api/autoclaw/checkins/${connectionId}`, (route) =>
    route.fulfill({
      json: {
        outcome: 'claimed',
        credit: 200,
        provider: 'autoclaw',
        account: 'e2e-autoclaw',
        accountId: connectionId,
        checkedAt: new Date().toISOString(),
      },
    }),
  )
  await page.addInitScript(() => localStorage.setItem('quotaAutoRefresh', 'false'))
}, 120_000)

afterAll(async () => {
  await app.stop()
})

/** The per-account claim entry in the row menu. */
function claimItem(target: Page) {
  return target.getByRole('menuitem', { name: 'AutoClaw daily sign-in claim' })
}

describe('autoclaw daily sign-in claim', () => {
  test(
    'the row menu claims and posts to the check-in endpoint',
    async () => {
      const settled = page.waitForResponse(
        (res) =>
          res.request().method() === 'GET' &&
          res.url().endsWith(`/api/usage/${connectionId}`),
        { timeout: 15_000 },
      )
      await page.goto(`${app.baseURL}/dashboard/quota?provider=autoclaw`)
      await page.getByText('e2e-autoclaw', { exact: true }).waitFor({ timeout: 15_000 })
      // The deep-link filter is applied after mount, so a second quota cycle
      // re-renders the card and detaches any button reference; the usage
      // response above is the signal that cycle has settled. Waiting on a
      // timer would just guess at it.
      await settled
      await page.getByRole('button', { name: 'Actions for e2e-autoclaw' }).click()
      // The entry stays disabled while the row loads.
      await page.waitForFunction(
        () =>
          [...document.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')].some(
            (item) => item.textContent?.includes('AutoClaw daily sign-in claim') && !item.disabled,
          ),
        undefined,
        { timeout: 15_000 },
      )
      const seen = page.waitForRequest(
        (req) =>
          req.method() === 'POST' &&
          req.url().endsWith(`/api/autoclaw/checkins/${connectionId}`),
        { timeout: 15_000 },
      )
      await claimItem(page).click()
      const req = await seen
      expect(req.method()).toBe('POST')
      // The intercepted answer records a claimed outcome, and the button
      // shows it — the full round trip from click to rendered result.
      await page.getByText('Check-in: +200').waitFor({ state: 'visible', timeout: 15_000 })
    },
    TIMEOUT,
  )
})
