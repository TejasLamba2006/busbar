/**
 * The playground Model field: the highlight follows the current model when a
 * group is folded, and Enter keeps a typed id unless the highlight was moved.
 */
import { afterAll, beforeAll, describe, expect, test } from 'bun:test'
import { startDashboard, type Dashboard } from './harness'

const SLOW = 60_000

let app: Dashboard

beforeAll(async () => {
  app = await startDashboard(20619)
}, SLOW)

afterAll(async () => {
  await app.stop()
})

describe('playground model picker', () => {
  test('highlight and Enter', async () => {
    const { page, baseURL } = app
    await page.route('**/api/playground/models*', (route) =>
      route.fulfill({ json: { data: [{ id: 'aa/one' }, { id: 'bb/two' }, { id: 'bb/three' }] } }),
    )
    await page.request.put(`${baseURL}/api/settings`, {
      data: { navVisibility: { hidden: [], order: [] } },
    })
    await page.goto(`${baseURL}/dashboard/playground`)
    const field = page.getByLabel('Model', { exact: true })

    await field.fill('bb/t')
    await page.getByRole('option', { name: 'bb/two' }).waitFor()
    await field.press('Enter')
    await expect(field.inputValue()).resolves.toBe('bb/t')

    await field.fill('bb/t')
    await field.press('ArrowDown')
    await field.press('Enter')
    await expect(field.inputValue()).resolves.toBe('bb/two')

    await field.fill('bb/three')
    await field.press('Escape')
    await page.getByRole('button', { name: 'Show models' }).click()
    await page.getByRole('button', { name: /^aa/i }).click()
    await page.getByRole('button', { name: 'Hide models' }).click()
    await page.getByRole('button', { name: 'Show models' }).click()
    const highlighted = await field.getAttribute('aria-activedescendant')
    await expect(page.locator(`#${highlighted}`).innerText()).resolves.toContain('bb/three')
  }, SLOW)
})
