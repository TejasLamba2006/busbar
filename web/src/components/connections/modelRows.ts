// One row shape for built-in, custom, alias and media models, with every string
// the table shows worked out once per load instead of once per render.

import type { ModelCaps } from '../../api/client'
import type { ModelRowView, ModelSource } from './modelListFilter'
import type { ResolvedPrice } from './modelToolsApi'

export interface ModelRowInput {
  id: string
  name?: string
  source: ModelSource
  /** Custom row type: 'llm' or a media kind. */
  kind?: string
  alias?: string
  addedAt?: number
  /** Catalog flags, used until GET /api/models/caps answers. */
  caps?: { vision?: boolean; reasoning?: boolean }
}

export interface ModelTableRow extends Omit<ModelRowView, 'disabled' | 'testStatus' | 'latencyMs'> {
  kind: string
  alias?: string
  media: boolean
  canUse: string
  contextWindow: number
  context: string
  price: string
}

/** The gateway answers with this context when no table knows the model. */
const DEFAULT_CONTEXT = 128_000

export function formatContext(tokens: number): string {
  if (!tokens) return 'unknown'
  if (tokens >= 1_000_000) return `${Number((tokens / 1_000_000).toFixed(2))}M`
  return `${Math.round(tokens / 1000)}K`
}

function dollars(n: number): string {
  if (Number.isInteger(n) || n < 0.1) return `$${n}`
  return `$${n.toFixed(2)}`
}

export function formatPrice(price: ResolvedPrice | null | undefined): string {
  const { input, output } = price?.rates ?? {}
  return input === undefined || output === undefined ? 'unknown' : `${dollars(input)} / ${dollars(output)}`
}

export function buildModelRow(
  m: ModelRowInput,
  caps: ModelCaps | undefined,
  price: ResolvedPrice | null | undefined,
  deprecated: boolean,
): ModelTableRow {
  const kind = m.kind || 'llm'
  const media = kind !== 'llm' && kind !== 'chat' && kind !== 'completion'
  const flags = {
    vision: !!(caps ?? m.caps)?.vision,
    reasoning: !!(caps ?? m.caps)?.reasoning,
    search: !!caps?.search,
    free: !!caps?.free,
    jailbreak: !!caps?.jailbreak,
  }
  const thinkingLevels = caps?.thinkingLevels ?? []
  const words = [
    flags.free && 'free',
    flags.vision && 'images',
    (flags.reasoning || thinkingLevels.length > 0) && 'thinking',
    flags.search && 'web search',
    flags.jailbreak && 'uncensored',
  ]
    .filter(Boolean)
    .join(', ')
  const contextWindow = media ? 0 : (caps?.contextWindow ?? 0)
  return {
    id: m.id,
    name: m.name,
    source: m.source,
    kind,
    alias: m.alias,
    addedAt: m.addedAt,
    media,
    caps: flags,
    thinkingLevels,
    deprecated,
    canUse: media ? kind : words ? words[0].toUpperCase() + words.slice(1) : 'Text',
    contextWindow,
    context: media ? '' : formatContext(contextWindow),
    price: media ? '' : formatPrice(price),
  }
}

/** A column is worth showing only when at least one row has real data for it. */
export function columnsWithData(rows: ModelTableRow[]): { context: boolean; price: boolean } {
  return {
    context: rows.some((r) => r.contextWindow > 0 && r.contextWindow !== DEFAULT_CONTEXT),
    price: rows.some((r) => !r.media && r.price !== 'unknown'),
  }
}
