/** Providers whose live catalogue can be read by GET /api/connections/:id/models. */
const LIVE_CATALOG_PROVIDERS = new Set([
  'adaptionlabs',
  'agentastic',
  'agnes',
  'anthropic',
  'antigravity',
  'atlara',
  'atria',
  'bai',
  'bedrock',
  'bedrock-xai',
  'bypassed',
  'chutes',
  'claude',
  'cline',
  'clinepass',
  'codebuddy-cn',
  'codebuddy-intl',
  'commandcode',
  'commandcode-goat',
  'dahl',
  'directionally-local',
  'free-pi',
  'gemini-cli',
  'github',
  'helbi',
  'hcnsec',
  'jarvislabs',
  'minimax',
  'muse',
  'nodecode',
  'nous',
  'nvidia',
  'ollama',
  'openrouter',
  'orcarouter',
  'qoder',
  'qoder-cn',
  'qoder-team',
  'sumopod',
  'tokenharbor',
  'totu-ai',
  'vercel-ai-gateway',
  'wellflow',
  'workbuddy',
  'zed',
])

/** Providers whose catalogue is offered through the staged import panel. */
const IMPORT_CATALOG_PROVIDERS = new Set([
  'cline',
  'clinepass',
  'qoder',
  'qoder-cn',
  'qoder-team',
  'commandcode',
  'commandcode-goat',
  'vercel-ai-gateway',
  'chutes',
  'nvidia',
  'ollama',
  'openrouter',
  'workbuddy',
])

export function supportsLiveModelCatalog(
  providerId: string,
  isCompatibleNode: boolean,
  hasCustomModelsUrl = false,
): boolean {
  return (
    isCompatibleNode ||
    hasCustomModelsUrl ||
    providerId.startsWith('openai-compatible-') ||
    providerId.startsWith('anthropic-compatible-') ||
    LIVE_CATALOG_PROVIDERS.has(providerId)
  )
}

export function supportsModelImport(providerId: string): boolean {
  return IMPORT_CATALOG_PROVIDERS.has(providerId)
}

export interface CatalogModel {
  id: string
  name?: string
}

export function newCatalogModels(
  models: CatalogModel[],
  knownIds: Iterable<string>,
): CatalogModel[] {
  const known = new Set(knownIds)
  return models
    .filter((model) => model.id && !known.has(model.id))
    .sort((a, b) => a.id.localeCompare(b.id))
}

export interface ModelActionState {
  providerId: string
  isCompatibleNode: boolean
  hasActiveConnection: boolean
  hasCustomModelsUrl: boolean
  hasVisibleModels: boolean
  hasModels: boolean
}

export interface ModelActions {
  canImport: boolean
  canCheckAll: boolean
  canSync: boolean
  canDisableDead: boolean
  canToggleAll: boolean
  showSeparator: boolean
  hasAny: boolean
}

export function availableModelActions(state: ModelActionState): ModelActions {
  const canListLiveModels = supportsLiveModelCatalog(
    state.providerId,
    state.isCompatibleNode,
    state.hasCustomModelsUrl,
  )
  const canImport = state.hasActiveConnection && supportsModelImport(state.providerId)
  const canCheckAll = state.hasVisibleModels
  const canSync = state.hasActiveConnection && canListLiveModels
  const canDisableDead = state.hasVisibleModels
  const canToggleAll = state.hasModels
  const hasUpperActions = canImport || canCheckAll || canSync
  const hasLowerActions = canDisableDead || canToggleAll

  return {
    canImport,
    canCheckAll,
    canSync,
    canDisableDead,
    canToggleAll,
    showSeparator: hasUpperActions && hasLowerActions,
    hasAny: hasUpperActions || hasLowerActions,
  }
}
