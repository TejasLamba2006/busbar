/**
 * A provider's page opened by its address, with the provider catalog arriving last.
 *
 * The page read the catalog once, while it was still empty: it kept the raw id for a name and lost
 * the OAuth and API key buttons until the page was reached by a click.
 */
import { afterAll, beforeAll, test } from 'bun:test'

import { startDashboard, type Dashboard } from './harness'

const SLOW = 30_000
let app: Dashboard

beforeAll(async () => {
  app = await startDashboard(20476)
}, SLOW)

afterAll(async () => {
  await app.stop()
})

test(
  'the page takes its name and login buttons from a late catalog',
  async () => {
    const page = app.page
    await page.route('**/api/providers/catalog', async (route) => {
      await new Promise((resolve) => setTimeout(resolve, 1_000))
      await route.continue()
    })
    await page.goto(`${app.baseURL}/dashboard/providers/qoder-cn`)
    await page.getByRole('heading', { name: 'Qoder CN', exact: true }).first().waitFor({ timeout: 10_000 })
    await page.getByRole('button', { name: 'Add account' }).click()
    await page.getByRole('button', { name: /OAuth$/ }).first().waitFor({ timeout: 10_000 })
    await page.getByRole('button', { name: /API Key$/ }).first().waitFor({ timeout: 10_000 })
  },
  SLOW,
)
