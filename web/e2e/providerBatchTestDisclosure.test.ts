import { afterAll, beforeAll, describe, test } from 'bun:test'

import { startDashboard, type Dashboard } from './harness'

const SLOW = 60_000
let app: Dashboard

beforeAll(async () => {
  app = await startDashboard(20543)
  await app.page.goto(`${app.baseURL}/dashboard/providers/gemini-cli`)
}, SLOW)

afterAll(async () => {
  await app?.stop()
})

describe('batch model test', () => {
  test('Test all opens its dialog and Escape closes it', async () => {
    const page = app.page
    await page.getByRole('button', { name: 'Test all', exact: true }).click()
    const dialog = page.getByRole('dialog', { name: /^Test \d+ models?$/ })
    await dialog.getByRole('button', { name: 'Start test' }).waitFor()
    await page.keyboard.press('Escape')
    await dialog.waitFor({ state: 'detached' })
  }, SLOW)
})
