import { beforeAll, describe, expect, it } from 'bun:test'
import { getModelsByProviderId, PROVIDER_ID_TO_ALIAS, PROVIDER_MODELS } from './models'
import { __setProviderCatalogForTest } from './providers'
import { registryItems } from './providers.registry-test'

beforeAll(() => {
  __setProviderCatalogForTest(registryItems)
})

// PROVIDER_MODELS is keyed by provider id, while PROVIDER_ID_TO_ALIAS holds the
// short display prefix (uiAlias) used to render `cmc/<model>`. The two only
// coincide for some providers, so the resolver must try the id first and fall
// back to the alias instead of handing the dashboard an empty catalog.
describe('getModelsByProviderId', () => {
  it('resolves a provider whose display prefix differs from its id', () => {
    expect(PROVIDER_ID_TO_ALIAS.commandcode).toBe('cmc')

    const models = getModelsByProviderId('commandcode')

    expect(models.length).toBe(24)
    expect(models.map((m) => m.id)).toContain('zai-org/GLM-5.4')
    expect(models.map((m) => m.id)).toContain('deepseek/deepseek-v4-pro')
    expect(models.map((m) => m.id)).toContain('nvidia/nemotron-3-ultra-550b-a55b')
  })

  it('never returns an empty catalog for a provider that has one', () => {
    const broken = Object.keys(PROVIDER_ID_TO_ALIAS)
      .filter((id) => (PROVIDER_MODELS[id] ?? []).length > 0)
      .filter((id) => getModelsByProviderId(id).length === 0)

    expect(broken).toEqual([])
  })

  it('round-trips every catalog key that declares models', () => {
    // `zd` is a declared-but-empty entry: Zed's catalog is fetched live, so an
    // empty array is a valid catalog state, not a resolution failure.
    const declared = Object.keys(PROVIDER_MODELS).filter((id) => PROVIDER_MODELS[id].length > 0)

    for (const id of declared) {
      expect(getModelsByProviderId(id).length).toBe(PROVIDER_MODELS[id].length)
    }
  })

  it('returns an empty list for a provider with no static catalog', () => {
    expect(getModelsByProviderId('does-not-exist')).toEqual([])
  })
})
