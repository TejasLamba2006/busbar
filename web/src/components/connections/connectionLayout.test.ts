import { expect, test } from 'bun:test'
import { readFileSync } from 'node:fs'

const source = (name: string) => readFileSync(new URL(name, import.meta.url), 'utf8')

test('API key Check control overlays the input at its right edge and height', () => {
  const addConnection = source('AddConnectionModal.svelte')
  const fieldAndButton = addConnection.match(/<div class="relative">[\s\S]*?id="connApiKey"[\s\S]*?<\/Button>[\s\S]*?<\/div>/)?.[0]
  expect(fieldAndButton).toMatch(/class="\{inputCls\} pr-24 font-mono"/)
  expect(fieldAndButton).toMatch(/class="absolute inset-y-0 right-0 !h-full rounded-l-none"/)
  expect(fieldAndButton).toMatch(/\{validating \? 'Checking\.\.\.' : 'Check'\}/)
})

test('free-limit card spans provider detail width', () => {
  expect(source('../providers/FreeLimits.svelte')).toContain('class="w-full border border-border-subtle')
})

test('Kilo Code device code instruction wraps inside dialog', () => {
  expect(source('ProviderOAuthModal.svelte')).toMatch(/class="text-2xs text-text-muted mb-1 break-words">Enter this code on the login page that opened:/)
})

test('connection row hover covers checkbox and connection content', () => {
  const card = source('ProviderConnectionsCard.svelte')
  expect(card).toMatch(/<div class="relative z-50 flex min-w-0 flex-col[^"]*transition-colors hover:bg-surface-2">/)
  expect(card).toMatch(/<div class="flex min-w-0 items-stretch rounded-lg transition-colors">/)
})
test('adding the first connection syncs models, opening a connected provider does not', () => {
  const view = source('ProviderDetailView.svelte')
  expect(view).toMatch(/if \(connectionsLoading\) return\n[\s\S]*?else if \(emptyProvider === providerId\)[\s\S]*?void syncFirstConnection\(providerId\)/)
  expect(view).toMatch(/async function syncFirstConnection\(pid: string\)[\s\S]*?api\.syncProviderModels\(pid\)/)
})
