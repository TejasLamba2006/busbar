import { afterAll, beforeAll, describe, expect, test } from 'bun:test'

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

describe('batch model test disclosure', () => {
  test('starts compact and expands with an animated arrow', async () => {
    const page = app.page
    const disclosure = page.getByRole('button', { name: 'Batch model test' })
    const content = page.locator('#batch-test-content')
    const arrow = disclosure.locator('.material-symbols-outlined')

    await disclosure.waitFor()
    await expect(disclosure.getAttribute('aria-expanded')).resolves.toBe('false')
    await expect(content.count()).resolves.toBe(0)
    await expect(arrow.getAttribute('class')).resolves.toContain('transition-transform')

    await disclosure.click()

    await expect(disclosure.getAttribute('aria-expanded')).resolves.toBe('true')
    await expect(content.isVisible()).resolves.toBe(true)
    await expect(arrow.getAttribute('class')).resolves.toContain('rotate-180')
    await page.getByRole('button', { name: /Test all \(/ }).waitFor()

    await disclosure.click()

    await expect(disclosure.getAttribute('aria-expanded')).resolves.toBe('false')
    await content.waitFor({ state: 'detached' })
    await expect(arrow.getAttribute('class')).resolves.not.toContain('rotate-180')
  }, SLOW)
})
