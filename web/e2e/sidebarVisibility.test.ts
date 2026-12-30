/**
 * Settings › Sidebar: the visibility switch hides the entry it names.
 *
 * The persona PR (#601) rewrote the row's `<Toggle>` to `disabled={true}`, so
 * every switch rendered greyed out and swallowed the click. A `disabled`
 * attribute is invisible to tsc, vite build, svelte-check and go test, so the
 * assertion has to be the rendered DOM.
 */
import { afterAll, beforeAll, describe, expect, test } from 'bun:test'
import type { Page } from '@playwright/test'

import { startDashboard, type Dashboard } from './harness'

const SLOW = 20_000
let app: Dashboard
let page: Page

beforeAll(async () => {
  app = await startDashboard(20473)
  page = app.page
}, SLOW)

afterAll(async () => {
  await app.stop()
})

/** Opens Settings and unfolds the advanced section. */
async function openAdvancedSettings() {
  await page.getByRole('link', { name: 'Settings' }).first().click()
  const disclosure = page.getByRole('switch', { name: 'Advanced settings' })
  await disclosure.waitFor({ timeout: 10_000 })
  if ((await disclosure.getAttribute('aria-checked')) !== 'true') {
    await disclosure.click()
  }
  await page.getByRole('heading', { name: 'Sidebar' }).waitFor({ timeout: 10_000 })
}

/** The visibility switch of one sidebar row. */
function visibilitySwitch(entryLabel: string) {
  return page.getByRole('switch', { name: `${entryLabel} in the sidebar` })
}

/**
 * Publishes the pending change.
 *
 * The hide list is a server-side setting, so the switch only edits the panel's
 * local copy until the settings are saved — and the sidebar reads the saved
 * value.
 */
async function saveSettings() {
  await page.getByRole('button', { name: 'Save Changes' }).click()
  await page.waitForTimeout(1_500)
}

describe('Settings › Sidebar', () => {
  test('a visibility switch is enabled and hides the entry it names', async () => {
    await openAdvancedSettings()

    const quotaSwitch = visibilitySwitch('Quota Tracker')
    await quotaSwitch.waitFor({ timeout: 10_000 })

    expect(await quotaSwitch.isDisabled()).toBe(false)
    expect(await quotaSwitch.getAttribute('aria-checked')).toBe('true')

    // The entry must be on screen, or the test would pass on a switch that
    // hides something already absent.
    await page.getByRole('link', { name: 'Quota Tracker' }).waitFor({ timeout: 10_000 })

    await quotaSwitch.click()

    expect(await quotaSwitch.getAttribute('aria-checked')).toBe('false')
    await saveSettings()
    await page.getByRole('link', { name: 'Quota Tracker' }).waitFor({ state: 'detached', timeout: 10_000 })
  }, SLOW)

  test('the entry comes back when the switch is turned on again', async () => {
    const quotaSwitch = visibilitySwitch('Quota Tracker')
    await quotaSwitch.waitFor({ timeout: 10_000 })
    expect(await quotaSwitch.getAttribute('aria-checked')).toBe('false')

    await quotaSwitch.click()

    expect(await quotaSwitch.getAttribute('aria-checked')).toBe('true')
    await saveSettings()
    await page.getByRole('link', { name: 'Quota Tracker' }).waitFor({ timeout: 10_000 })
  }, SLOW)

  test('the entry the panel lives behind cannot be switched off', async () => {
    const settingsSwitch = visibilitySwitch('Settings')
    await settingsSwitch.waitFor({ timeout: 10_000 })

    expect(await settingsSwitch.isDisabled()).toBe(true)
    expect(await settingsSwitch.getAttribute('aria-checked')).toBe('true')
  }, SLOW)
})

describe('Settings › Display card layout', () => {
  test('the advanced-settings row does not swallow the rows below it', async () => {
    await openAdvancedSettings()

    // A missing `</div>` made the "Advanced settings" row the parent of the rows below it.
    const parents = await page.evaluate(() =>
      ['Advanced settings', 'Provider card toggle', 'Animation level'].map((text) => {
        const name = [...document.querySelectorAll('p, label')].find((node) => node.textContent?.trim() === text)
        const card = name?.parentElement?.parentElement?.parentElement
        return card ? [...document.querySelectorAll('*')].indexOf(card) : -1
      }),
    )
    expect(parents[0]).toBeGreaterThan(0)
    expect(parents).toEqual([parents[0], parents[0], parents[0]])
  }, SLOW)
})
