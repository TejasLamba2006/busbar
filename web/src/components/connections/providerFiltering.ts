// Pure helpers for the providers page: search, category/media chips, model search,
// display mode and URL param sync. Port of Busbar's providerFiltering.js.

export const DISPLAY_MODE_STORAGE_KEY = '9router:providers-display-mode'
export const DISPLAY_MODES = ['all', 'configured', 'compact'] as const
export type DisplayMode = (typeof DISPLAY_MODES)[number]

/** The catalog fields these helpers read. */
export interface FilterableProvider {
  id?: string
  name?: string
  alias?: string
  aliases?: string[]
  noAuth?: boolean
  hasFree?: boolean
  tier?: 'free' | 'promo' | 'standard'
  serviceKinds?: string[]
  searchConfig?: unknown
  fetchConfig?: unknown
}

export type ProviderGroup = 'oauth' | 'free' | 'freeTier' | 'apikey' | 'webCookie' | 'custom'

const IDE_PROVIDERS: Record<string, true> = {
  'cursor': true,
  'windsurf': true,
  'trae': true,
  'zed': true,
  'kilo-gateway': true,
  'cline': true,
  'clinepass': true,
  'codebuddy-cn': true,
  'codebuddy-intl': true,
  'qoder': true,
  'qoder-cn': true,
  'github': true,
  'auggie': true,
  'void-ai': true,
}

const AGGREGATOR_PROVIDERS: Record<string, true> = {
  'openrouter': true,
  'requesty': true,
  'routeway': true,
  'poe': true,
  'aimlapi': true,
  'zenmux': true,
  'nara': true,
  '0w0': true,
  'agentrouter': true,
  'synthetic': true,
  'pollinations': true,
  'llm7': true,
  'vercel-ai-gateway': true,
  'tokenrouter': true,
  'tokenharbor': true,
  'dahl': true,
  'bai': true,
  'evomap': true,
  'infron': true,
  'vsllm': true,
  'lumosel': true,
  'navy': true,
  'wafer': true,
  'getgoapi': true,
  'routesme': true,
  'openference': true,
  'nano-gpt': true,
  'gorouter': true,
  'tokenlayer': true,
  'tukenku': true,
  'aihubmix': true,
  'apinex': true,
  'experientiallabs': true,
  'cavoti': true,
  'electronhub': true,
  'llmgateway': true,
  'anyapi': true,
  'fastrouter': true,
  'literouter': true,
  'orcarouter': true,
  'unorouter': true,
  'poixe-ai': true,
  'sumopod': true,
  'naga-ai': true,
  'modelscope': true,
  'inceptionlabs': true,
  'seekai': true,
  'freemodel-dev': true,
  'ainative': true,
  'aion': true,
  'v0-vercel': true,
  'pixrouter': true,
  'wellflow': true,
}

const LOCAL_PROVIDERS: Record<string, true> = {
  'ollama-local': true,
  'comfyui': true,
  'sdwebui': true,
  'local-device': true,
  'coqui': true,
  'tortoise': true,
  'selfhosted-stt': true,
  'selfhosted-tts': true,
  'selfhosted-embedding': true,
}

export const CATEGORY_FILTERS = [
  { id: 'all', label: 'All' },
  { id: 'oauth', label: 'OAuth' },
  { id: 'ide', label: 'IDE' },
  { id: 'free', label: 'Free' },
  { id: 'promo', label: 'Promo' },
  { id: 'noauth', label: 'No key' },
  { id: 'aggregators', label: 'Aggregators' },
  { id: 'apikey', label: 'API Key' },
  { id: 'custom', label: 'Custom Compatible' },
  { id: 'webcookie', label: 'Web Cookie' },
  { id: 'search', label: 'Search' },
  { id: 'fetch', label: 'Web Fetch' },
  { id: 'audio', label: 'Audio' },
  { id: 'local', label: 'Local' },
] as const
export type CategoryId = (typeof CATEGORY_FILTERS)[number]['id']

export const MEDIA_FILTERS = [
  { id: 'image', label: 'Image', icon: 'image' },
  { id: 'video', label: 'Video', icon: 'videocam' },
  { id: 'tts', label: 'Text to speech', icon: 'record_voice_over' },
  { id: 'stt', label: 'Speech to text', icon: 'hearing' },
  { id: 'embedding', label: 'Embedding', icon: 'scatter_plot' },
  { id: 'webSearch', label: 'Web Search', icon: 'travel_explore' },
  { id: 'webFetch', label: 'Web Fetch', icon: 'http' },
] as const

export const getServiceKinds = (info?: FilterableProvider): string[] =>
  info?.serviceKinds?.length ? info.serviceKinds : ['llm']

/** Whether a provider does a media kind; search and fetch also count a config object. */
export function supportsKind(info: FilterableProvider | undefined, kind: string): boolean {
  if (getServiceKinds(info).includes(kind)) return true
  if (kind === 'webSearch') return !!info?.searchConfig
  if (kind === 'webFetch') return !!info?.fetchConfig
  return false
}

export const matchesMedia = (info: FilterableProvider, media: string): boolean =>
  !media || supportsKind(info, media)

export function getProviderCategories(
  key: string,
  info: FilterableProvider,
  group: ProviderGroup,
): Set<string> {
  const cats = new Set<string>()
  if (group === 'oauth') cats.add('oauth')
  if (group === 'apikey') cats.add('apikey')
  if (group === 'webCookie') cats.add('webcookie')
  if (group === 'custom') cats.add('custom')
  // An older gateway serves no tier, and its groups are all there is to go on.
  if (info.tier ? info.tier === 'free' : group === 'free' || group === 'freeTier' || info.hasFree) cats.add('free')
  if (info.tier === 'promo') cats.add('promo')
  if (info.noAuth) cats.add('noauth')
  if (Object.hasOwn(IDE_PROVIDERS, key)) cats.add('ide')
  if (Object.hasOwn(AGGREGATOR_PROVIDERS, key)) cats.add('aggregators')
  if (Object.hasOwn(LOCAL_PROVIDERS, key)) cats.add('local')
  if (supportsKind(info, 'webSearch')) cats.add('search')
  if (supportsKind(info, 'webFetch')) cats.add('fetch')
  if (supportsKind(info, 'tts') || supportsKind(info, 'stt')) cats.add('audio')
  return cats
}

export const matchesCategory = (cats: Set<string>, category: string): boolean =>
  !category || category === 'all' || cats.has(category)

/** Matches name, id, alias/prefix or aliases. */
export function matchesProviderSearch(key: string, info: FilterableProvider, query: string): boolean {
  const q = query.trim().toLowerCase()
  if (!q) return true
  return [info.name, key, info.id, info.alias, ...(info.aliases ?? [])].some((v) =>
    v?.toLowerCase().includes(q),
  )
}

export const isConfigured = (stats: { total?: number } | undefined, info: FilterableProvider): boolean =>
  (stats?.total ?? 0) > 0 || !!info.noAuth

/** The section a provider lands in; custom and promo tiers take precedence. */
export function getSectionId(info: FilterableProvider, group: ProviderGroup, key: string): string {
  if (group === 'custom') return 'custom'
  if (info.tier === 'promo') return 'promo'
  if (group === 'oauth') return 'oauth'
  if (Object.hasOwn(LOCAL_PROVIDERS, key)) return 'local'
  if (!getServiceKinds(info).includes('llm')) {
    if (supportsKind(info, 'webSearch') || supportsKind(info, 'webFetch')) return 'search'
    if (supportsKind(info, 'tts') || supportsKind(info, 'stt')) return 'audio'
    if (supportsKind(info, 'embedding') && !supportsKind(info, 'image') && !supportsKind(info, 'video'))
      return 'embedding'
    return 'image'
  }
  if (group === 'free' || group === 'freeTier') return 'free'
  return 'apikey'
}

export const SECTION_TITLES: Record<string, string> = {
  custom: 'Custom providers',
  promo: 'Promo Providers',
  oauth: 'Sign-in providers',
  free: 'Free tier providers',
  apikey: 'API key providers',
  search: 'Search and web fetch',
  audio: 'Speech and transcription',
  image: 'Image and video',
  embedding: 'Embedding',
  local: 'Local providers',
}
export const SECTION_ORDER = ['custom', 'promo', 'oauth', 'free', 'apikey', 'search', 'audio', 'image', 'embedding', 'local']

// ---- Model search ----

export interface ModelIndexSources {
  staticModels?: Record<string, Array<{ id: string; name?: string }>>
  /** `alias/model` ids served by `/v1/models`. */
  liveIds?: string[]
  custom?: Array<{ providerAlias?: string; id: string; name?: string }>
}
export type ModelIndex = Record<string, Map<string, string>>

export function buildModelIndex({ staticModels = {}, liveIds = [], custom = [] }: ModelIndexSources = {}): ModelIndex {
  const index: ModelIndex = {}
  const add = (alias: string | undefined, id: string, name?: string) => {
    if (!alias || !id) return
    ;(index[alias] ||= new Map()).set(id, name || id)
  }
  for (const [alias, models] of Object.entries(staticModels)) {
    for (const m of models) add(alias, m.id, m.name)
  }
  for (const full of liveIds) {
    const slash = full.indexOf('/')
    if (slash > 0) add(full.slice(0, slash), full.slice(slash + 1))
  }
  for (const m of custom) add(m.providerAlias, m.id, m.name)
  return index
}

export function findModelMatches(index: ModelIndex, keys: string[], query: string, maxSamples = 3) {
  const q = query.trim().toLowerCase()
  if (!q) return { count: 0, samples: [] as string[] }
  const seen = new Set<string>()
  for (const key of keys) {
    for (const [id, name] of index[key] ?? []) {
      if (id.toLowerCase().includes(q) || name.toLowerCase().includes(q)) seen.add(id)
    }
  }
  return { count: seen.size, samples: [...seen].slice(0, maxSamples) }
}

// ---- Display mode / URL sync ----

export const normalizeDisplayMode = (v: unknown): DisplayMode =>
  DISPLAY_MODES.find((mode) => mode === v) ?? 'all'
export const normalizeCategory = (v: unknown): CategoryId =>
  CATEGORY_FILTERS.find((c) => c.id === v)?.id ?? 'all'
export const normalizeMedia = (v: unknown): string => MEDIA_FILTERS.find((m) => m.id === v)?.id ?? ''

export function readFilterParams(search: string) {
  const p = new URLSearchParams(search)
  const mode = p.get('mode')
  return {
    search: p.get('search') ?? '',
    model: p.get('model') ?? '',
    mode: mode ? normalizeDisplayMode(mode) : null,
    cat: normalizeCategory(p.get('cat')),
    media: normalizeMedia(p.get('media')),
  }
}

/** Default values are left out of the URL. */
export function buildFilterSearch(state: {
  search: string
  model: string
  mode: string
  cat: string
  media: string
}): string {
  const p = new URLSearchParams()
  if (state.search.trim()) p.set('search', state.search.trim())
  if (state.model.trim()) p.set('model', state.model.trim())
  if (state.mode && state.mode !== 'all') p.set('mode', state.mode)
  if (state.cat && state.cat !== 'all') p.set('cat', state.cat)
  if (state.media) p.set('media', state.media)
  const s = p.toString()
  return s ? `?${s}` : ''
}
