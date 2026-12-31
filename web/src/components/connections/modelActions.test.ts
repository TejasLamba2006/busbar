import { describe, expect, test } from 'bun:test'

import {
  availableModelActions,
  newCatalogModels,
  supportsLiveModelCatalog,
  supportsModelImport,
  type ModelActionState,
} from './modelActions'

const baseState: ModelActionState = {
  providerId: 'openai',
  isCompatibleNode: false,
  hasActiveConnection: true,
  hasCustomModelsUrl: false,
  hasVisibleModels: true,
  hasModels: true,
}

describe('live model catalogue support', () => {
  test('matches providers with a backend catalogue endpoint', () => {
    for (const provider of ['gemini-cli', 'github', 'minimax', 'bedrock', 'agentastic', 'hcnsec', 'bypassed']) {
      expect(supportsLiveModelCatalog(provider, false)).toBe(true)
    }
  })

  test('does not offer catalogue actions to unsupported providers', () => {
    expect(supportsLiveModelCatalog('openai', false)).toBe(false)
    expect(supportsLiveModelCatalog('deepseek', false)).toBe(false)
  })

  test('supports compatible nodes and explicit catalogue URLs', () => {
    expect(supportsLiveModelCatalog('custom-node', true)).toBe(true)
    expect(supportsLiveModelCatalog('openai', false, true)).toBe(true)
    expect(supportsLiveModelCatalog('anthropic-compatible-node', false)).toBe(true)
  })
})

describe('model menu actions', () => {
  test('hides catalogue actions when the provider does not support them', () => {
    const actions = availableModelActions(baseState)
    expect(actions.canSync).toBe(false)
    expect(actions.canCheckAll).toBe(true)
    expect(actions.canToggleAll).toBe(true)
    expect(actions.hasAny).toBe(true)
  })

  test('hides the menu entirely when no action is supported', () => {
    const actions = availableModelActions({
      ...baseState,
      hasVisibleModels: false,
      hasModels: false,
    })
    expect(actions.hasAny).toBe(false)
    expect(actions.showSeparator).toBe(false)
  })

  test('keeps Enable All when every model is disabled', () => {
    const actions = availableModelActions({
      ...baseState,
      hasVisibleModels: false,
      hasModels: true,
    })
    expect(actions.canToggleAll).toBe(true)
    expect(actions.canCheckAll).toBe(false)
    expect(actions.canDisableDead).toBe(false)
    expect(actions.showSeparator).toBe(false)
  })

  test('gates import and live catalogue actions on an active connection', () => {
    const actions = availableModelActions({
      ...baseState,
      providerId: 'qoder',
      hasActiveConnection: false,
    })
    expect(supportsModelImport('qoder')).toBe(true)
    expect(actions.canImport).toBe(false)
    expect(actions.canSync).toBe(false)
  })

  test('offers one sync action for supported providers with an active connection', () => {
    const actions = availableModelActions({
      ...baseState,
      providerId: 'gemini-cli',
    })
    expect(actions.canSync).toBe(true)
  })
})

describe('merged catalogue sync', () => {
  test('returns only unseen models in stable alphabetical order', () => {
    const models = newCatalogModels(
      [
        { id: 'z-model', name: 'Z Model' },
        { id: 'known-model' },
        { id: 'a-model' },
      ],
      ['known-model'],
    )

    expect(models).toEqual([
      { id: 'a-model' },
      { id: 'z-model', name: 'Z Model' },
    ])
  })
})
