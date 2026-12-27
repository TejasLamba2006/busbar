// The model tooling endpoints: NDJSON batch test, capability evidence, connection group test and pricing.
import { ApiError, getAuthHeaders, request } from '../../api/runtime'

export const AUTO_HIDE_LABELS: Record<string, string> = {
  hard_model_failure: 'Hard model failure',
  rate_limited: 'Rate limited',
  timeout: 'Timeout',
  quota: 'Quota or credits',
  auth_or_account: 'Authentication or account',
  transient_provider: 'Transient provider error',
  content_filtered: 'Content filtered',
  skipped: 'Skipped',
  inconclusive: 'Inconclusive',
}
export const DEFAULT_AUTO_HIDE = ['hard_model_failure']

export interface BatchResult {
  modelId: string
  classification: string
  ok: boolean
  status: number | null
  latencyMs: number
  message: string
}

export type BatchEvent =
  | { type: 'start'; total: number; skippedHidden: number }
  | { type: 'result'; done: number; total: number; result: BatchResult; hidden: boolean; hideFailed: boolean }
  | { type: 'wait'; delayMs: number; model: string; done: number; total: number }
  | { type: 'done'; stopReason: string | null; done: number; total: number }
  | { type: 'error'; error: string }

export interface BatchRequest {
  providerId: string
  connectionId: string
  modelIds: string[]
  cooldownMs: number
  autoHideClassifications: string[]
  verifyCapabilities: boolean
}

/** Feeds each line of an NDJSON body to `onEvent`. */
export async function readNdjson<T>(body: ReadableStream<Uint8Array>, onEvent: (event: T) => void): Promise<void> {
  const reader = body.getReader()
  const decoder = new TextDecoder()
  let buffer = ''
  for (;;) {
    const { done, value } = await reader.read()
    buffer += done ? decoder.decode() : decoder.decode(value, { stream: true })
    const lines = buffer.split('\n')
    buffer = done ? '' : (lines.pop() ?? '')
    for (const line of lines) if (line.trim()) onEvent(JSON.parse(line) as T)
    if (done) return
  }
}

export async function runModelBatch(
  body: BatchRequest,
  signal: AbortSignal,
  onEvent: (event: BatchEvent) => void,
): Promise<void> {
  const response = await fetch('/api/models/test-batch', {
    method: 'POST',
    headers: getAuthHeaders(),
    body: JSON.stringify(body),
    signal,
  })
  if (!response.ok || !response.body) {
    const data = (await response.json().catch(() => null)) as { error?: string } | null
    throw new ApiError(data?.error || 'Batch test failed', response.status)
  }
  await readNdjson(response.body, onEvent)
}

export interface CapabilityState {
  verified: { outcome: string; checkedAt: string; stale: boolean } | null
  reported: boolean | null
  builtin: boolean | null
  user: boolean | null
}
export type ModelCapabilities = Record<string, CapabilityState>

export const CAPABILITY_LABELS: Record<string, string> = {
  text: 'Text',
  vision: 'Vision',
  tools: 'Tools',
  structuredOutput: 'JSON',
  reasoning: 'Reasoning',
}

export interface CapabilityBadge {
  capability: string
  /** `verified` is proven by a probe; `assumed` comes from a catalog, built-in table or the user. */
  kind: 'verified' | 'assumed' | 'unsupported' | 'unproven'
  text: string
  title: string
}

/** One badge per capability that something says about the model. */
export function capabilityBadges(capabilities: ModelCapabilities): CapabilityBadge[] {
  return Object.entries(CAPABILITY_LABELS).flatMap(([capability, label]): CapabilityBadge[] => {
    const state = capabilities[capability]
    if (!state) return []
    const probe = state.verified && !state.verified.stale ? state.verified : null
    const sources = [
      state.user === true && 'set by you',
      state.reported === true && 'provider catalog',
      state.builtin === true && 'built-in table',
    ].filter((source): source is string => !!source)
    const badge = (kind: CapabilityBadge['kind'], word: string, title: string) => [
      { capability, kind, text: `${label}: ${word}`, title },
    ]
    if (probe) {
      const when = new Date(probe.checkedAt).toLocaleString()
      if (probe.outcome === 'verified') return badge('verified', 'verified', `Verified by probe, ${when}`)
      if (probe.outcome === 'unsupported') return badge('unsupported', 'unsupported', `Probe refused, ${when}`)
      return badge('unproven', 'not proven', `Probe ${probe.outcome.replace('_', ' ')}, ${when}`)
    }
    return sources.length ? badge('assumed', 'assumed', `Assumed: ${sources.join(', ')}`) : []
  })
}

export const getModelCapabilities = (provider: string, connectionId: string) =>
  request<{ models: Record<string, ModelCapabilities> }>(
    `/api/models/capabilities?provider=${encodeURIComponent(provider)}&connectionId=${encodeURIComponent(connectionId)}`,
  )

export interface ConnectionTestRun {
  summary: { total: number; passed: number; failed: number }
  results: Array<{
    provider: string
    connectionId: string
    connectionName: string
    valid: boolean
    latencyMs: number
    error: string | null
  }>
}
export type ConnectionTestMode = 'oauth' | 'free' | 'apikey' | 'compatible' | 'all'

export const testConnectionGroup = (mode: ConnectionTestMode) =>
  request<ConnectionTestRun>('/api/providers/test-batch', { method: 'POST', body: JSON.stringify({ mode }) })

export const PRICE_FIELDS = ['input', 'output', 'cached', 'reasoning', 'cache_creation'] as const
export type PriceField = (typeof PRICE_FIELDS)[number]
export type Rates = Partial<Record<PriceField, number>>
export interface ResolvedPrice {
  rates: Rates
  source: string
}

/** Prices for `models` of `provider`, in chunks the query string can carry. */
export async function getModelPrices(provider: string, models: string[]) {
  const prices: Record<string, ResolvedPrice | null> = {}
  for (let i = 0; i < models.length; i += 100) {
    const query = models.slice(i, i + 100).map((id) => `models=${encodeURIComponent(id)}`)
    Object.assign(
      prices,
      await request<Record<string, ResolvedPrice | null>>(
        `/api/pricing?provider=${encodeURIComponent(provider)}&${query.join('&')}`,
      ),
    )
  }
  return prices
}

export const saveModelPrices = (provider: string, models: Record<string, Rates>) =>
  request<unknown>('/api/pricing', { method: 'PATCH', body: JSON.stringify({ [provider]: models }) })

export const resetModelPrice = (provider: string, model: string) =>
  request<unknown>(`/api/pricing?provider=${encodeURIComponent(provider)}&model=${encodeURIComponent(model)}`, {
    method: 'DELETE',
  })
