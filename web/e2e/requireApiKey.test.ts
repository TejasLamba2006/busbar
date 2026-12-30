/**
 * `requireApiKey` is not stored on a new install, where a key is required. A page that shows the
 * missing value as "off" and saves it would serve every local program without a key.
 */

import { afterAll, beforeAll, expect, test } from 'bun:test'

import { startDashboard, type Dashboard } from './harness'

const SLOW = 60_000
const NOTICE = 'Require API key is off.'

let app: Dashboard
let page: Dashboard['page']

beforeAll(async () => {
  app = await startDashboard(20473)
  page = app.page
}, SLOW)

afterAll(async () => {
  await app?.stop()
})

/** The status of a client on this machine that sends no key. */
const withoutKey = async () => (await fetch(`${app.baseURL}/v1/models`)).status

const stored = async () => (await (await page.request.get(`${app.baseURL}/api/settings`)).json()).requireApiKey

const saved = () =>
  page.waitForResponse((r) => r.url().endsWith('/api/settings') && r.request().method() !== 'GET')

test('saving the Settings page of a new install leaves a key required', async () => {
  await page.goto(`${app.baseURL}/dashboard/profile`)
  const save = saved()
  await page.getByRole('button', { name: 'Save Changes' }).click()
  const response = await save
  expect(response.status()).toBe(200)
  expect(response.request().postDataJSON()).not.toHaveProperty('requireApiKey')
  expect(await stored()).not.toBe(false)
  expect(await withoutKey()).toBe(401)
}, SLOW)

test('saving on the Endpoint page of a new install leaves a key required', async () => {
  await page.goto(`${app.baseURL}/dashboard/endpoint`)
  await page.getByRole('button', { name: 'Create Key' }).waitFor()
  await page.getByRole('button', { name: 'Local actions' }).click()
  await page.getByRole('menuitem', { name: 'Settings' }).click()
  const save = saved()
  await page.getByLabel('Allow dashboard access via tunnel').click()
  const response = await save
  expect(response.request().postDataJSON()).not.toHaveProperty('requireApiKey')
  await page.goto(`${app.baseURL}/dashboard/endpoint`)
  await page.getByRole('button', { name: 'Create Key' }).waitFor()
  expect(await page.getByText(NOTICE).count()).toBe(0)
  expect(await withoutKey()).toBe(401)
}, SLOW)

test('the Endpoint page says that the rule is off and turns it on again', async () => {
  const off = await page.request.put(`${app.baseURL}/api/settings`, {
    data: { requireApiKey: false },
    headers: { origin: app.baseURL },
  })
  expect(off.status()).toBe(200)
  expect(await withoutKey()).toBe(200)

  await page.goto(`${app.baseURL}/dashboard/endpoint`)
  await page.getByText(NOTICE).waitFor()
  const save = saved()
  await page.getByRole('button', { name: 'Enable', exact: true }).click()
  await save
  await page.getByText(NOTICE).waitFor({ state: 'detached' })
  expect(await withoutKey()).toBe(401)
}, SLOW)
