/**
 * The model table's batch actions work only on the rows the search shows.
 *
 * Selecting everything and then narrowing the list must drop the hidden rows,
 * and "select all" under a search must never reach a model that is not on screen.
 */
import { afterAll, beforeAll, describe, expect, test } from 'bun:test'
import type { Page } from '@playwright/test'
import { startDashboard, type Dashboard } from './harness'

const PORT = 20598
const SHOWN = ['zai_glm-x-preview', 'zaicoding_glm-5.3', 'zai_glm-5.3-flash', 'zai_glm-5.3-flashx-legal']
const HIDDEN = ['zai_auto', 'zai_auto-fast']

let app: Dashboard
let page: Page

async function offIds(): Promise<string[]> {
  const res = await page.request.get(`${app.baseURL}/api/models/disabled`)
  return Object.values((await res.json()) as Record<string, string[]>).flat()
}

beforeAll(async () => {
  app = await startDashboard(PORT)
  page = app.page
  page.on('dialog', (d) => void d.accept())
  await page.goto(`${app.baseURL}/dashboard/providers/autoclaw`)
}, 90_000)

afterAll(async () => {
  await app.stop()
})

describe('model table selection', () => {
  test('select all and Turn off leave the models the search hides untouched', async () => {
    const all = page.getByRole('checkbox', { name: 'Select all shown models' })
    await all.check()
    await page.getByRole('textbox', { name: 'Search by id or name' }).fill('glm')
    const bar = page.getByRole('toolbar', { name: 'Selected models' })
    // The two hidden rows left the selection when the search changed.
    await bar.getByText(`${SHOWN.length} selected`).waitFor()
    await bar.getByRole('button', { name: 'Clear' }).click()
    await all.check()
    await bar.getByText(`${SHOWN.length} selected`).waitFor()

    const saved = page.waitForResponse((res) => res.url().includes('/api/models/disabled/') && res.request().method() === 'PUT')
    await bar.getByRole('button', { name: 'Turn off' }).click()
    expect((await saved).ok()).toBe(true)

    const off = await offIds()
    expect([...off].sort()).toEqual([...SHOWN].sort())
    for (const id of HIDDEN) expect(off).not.toContain(id)

    // Switched-off models stay in the table, marked off.
    expect(await page.getByRole('switch', { name: `Use ${SHOWN[0]}`, exact: true }).getAttribute('aria-checked')).toBe('false')
    await page.getByRole('textbox', { name: 'Search by id or name' }).fill('')
    for (const id of HIDDEN) {
      expect(await page.getByRole('switch', { name: `Use ${id}`, exact: true }).getAttribute('aria-checked')).toBe('true')
    }
  }, 60_000)
})
