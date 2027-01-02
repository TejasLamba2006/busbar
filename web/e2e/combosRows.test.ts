/**
 * The compact combo table: every model on the row, a rename that keeps the
 * combo's routing settings, and a failed save that restores the old value.
 */
import { afterAll, beforeAll, describe, expect, test } from 'bun:test'
import type { Page } from '@playwright/test'
import { startDashboard, type Dashboard } from './harness'

const PORT = 20590
const SLOW = 90_000
const NAME = 'e2e-rows'
const RENAMED = 'e2e-rows-renamed'
const MODELS = ['ds/deepseek-chat', 'ds/deepseek-reasoner', 'ds/model-c', 'ds/model-d', 'ds/model-e']

let app: Dashboard
let page: Page

const strategySelect = (name: string) => page.getByRole('combobox', { name: `Strategy for ${name}` })

beforeAll(async () => {
  app = await startDashboard(PORT)
  page = app.page
  const created = await page.request.post(`${app.baseURL}/api/combos`, {
    data: { name: NAME, kind: 'llm', models: MODELS, strategy: 'fallback' },
  })
  if (!created.ok()) throw new Error(`seed combo: ${created.status()} ${await created.text()}`)
  const patched = await page.request.patch(`${app.baseURL}/api/settings`, {
    data: { comboStrategies: { [NAME]: { fallbackStrategy: 'fusion', judgeModel: MODELS[1], budgetCalls: 7 } } },
  })
  if (!patched.ok()) throw new Error(`seed settings: ${patched.status()} ${await patched.text()}`)
  await page.goto(`${app.baseURL}/dashboard/combos`)
  await strategySelect(NAME).waitFor({ timeout: SLOW })
}, SLOW)

afterAll(async () => {
  await app.stop()
})

describe('combo rows', () => {
  test('a row lists every model without expanding', async () => {
    const row = page.getByRole('row').filter({ hasText: NAME })
    await expect(row.getByRole('listitem').count()).resolves.toBe(MODELS.length)
  })

  test('a failed strategy save shows the error and restores the old value', async () => {
    await page.route('**/api/settings', (route) =>
      route.request().method() === 'PATCH'
        ? route.fulfill({ status: 500, contentType: 'application/json', body: '{"error":"nope"}' })
        : route.continue()
    )
    await strategySelect(NAME).selectOption('round-robin')
    await page.getByRole('alert').filter({ hasText: 'Could not save' }).waitFor({ timeout: SLOW })
    await expect(strategySelect(NAME).inputValue()).resolves.toBe('fusion')
    await page.unroute('**/api/settings')
  }, SLOW)

  test('renaming with a new timeout keeps the budget and the judge', async () => {
    await page.getByRole('button', { name: `Combo actions: ${NAME}` }).click()
    await page.getByRole('menuitem', { name: 'Edit' }).click()
    const dialog = page.getByRole('dialog').filter({ hasText: 'Edit Combo' })
    await dialog.locator('input[placeholder="my-combo"]').fill(RENAMED)
    await dialog.locator('#combo-response-timeout').fill('9')
    await dialog.getByRole('button', { name: 'Save', exact: true }).click()
    await dialog.waitFor({ state: 'hidden', timeout: SLOW })

    const res = await page.request.get(`${app.baseURL}/api/settings`)
    const { comboStrategies } = (await res.json()) as {
      comboStrategies: Record<string, { judgeModel?: string; budgetCalls?: number; firstTokenTimeoutMs?: number }>
    }
    expect(comboStrategies[RENAMED]).toMatchObject({ judgeModel: MODELS[1], budgetCalls: 7, firstTokenTimeoutMs: 9000 })
    expect(comboStrategies[NAME]).toBeUndefined()
  }, SLOW)
})
