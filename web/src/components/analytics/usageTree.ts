/**
 * The rows of the Usage breakdown table: one row per thing the reader picked (a
 * key, a provider, an account...), which opens to what it was spent on. The
 * server sends flat rows, one per model, so every total here is a sum of those.
 */
import type { UsageByAPIKeyItem } from '../../api/client'
import type { StatsData, TableView, UsageItem } from './types'

export interface UsageNode {
  /** Unique in the whole tree: the path of ids from the top. */
  id: string
  label: string
  /** Second line: the masked key, or the one provider behind a model. */
  note?: string
  /** Provider id for the logo. */
  provider?: string
  /** Set on a key that is switched off or no longer exists. */
  state?: 'Disabled' | 'Deleted'
  requests: number
  errors: number
  promptTokens: number
  completionTokens: number
  cachedTokens: number
  cost: number
  /** Some of the usage has no price, so `cost` is too low. */
  unpriced: boolean
  lastUsed: string
  /** Output tokens per second, weighted by output tokens. */
  avgTps: number | null
  children: UsageNode[]
}

export type UsageSortKey =
  | 'label'
  | 'requests'
  | 'promptTokens'
  | 'completionTokens'
  | 'cachedTokens'
  | 'cost'
  | 'avgTps'
  | 'lastUsed'

type Row = UsageItem & { errors?: number }
type Head = Pick<UsageNode, 'id' | 'label' | 'note' | 'provider' | 'state'>
type Level = (row: Row) => Head

export interface UsageNames {
  /** The provider id behind a name the server already resolved. */
  providerId: (provider: string) => string
  providerName: (provider: string) => string
  account: (name: string) => string
}

function build(rows: Row[], levels: Level[], path = ''): UsageNode[] {
  const [level, ...rest] = levels
  const groups = new Map<string, { head: Head; rows: Row[] }>()
  for (const row of rows) {
    const head = level(row)
    const group = groups.get(head.id)
    if (group) group.rows.push(row)
    else groups.set(head.id, { head, rows: [row] })
  }
  return [...groups.values()].map(({ head, rows }) => {
    const id = `${path}/${head.id}`
    const node: UsageNode = {
      ...head,
      id,
      requests: 0,
      errors: 0,
      promptTokens: 0,
      completionTokens: 0,
      cachedTokens: 0,
      cost: 0,
      unpriced: false,
      lastUsed: '',
      avgTps: null,
      children: rest.length ? build(rows, rest, id) : [],
    }
    let timed = 0
    let speed = 0
    for (const row of rows) {
      const output = row.completionTokens ?? 0
      node.requests += row.requests ?? 0
      node.errors += row.errors ?? 0
      node.promptTokens += row.promptTokens ?? 0
      node.completionTokens += output
      node.cachedTokens += row.cachedTokens ?? 0
      node.cost += row.cost ?? 0
      node.unpriced ||= row.unpriced === true
      if ((row.lastUsed ?? '') > node.lastUsed) node.lastUsed = row.lastUsed ?? ''
      const tps = row.avgTps ?? row.avgSpeed ?? 0
      if (tps > 0 && output > 0) {
        timed += output
        speed += tps * output
      }
    }
    if (timed > 0) node.avgTps = speed / timed
    return node
  })
}

export function usageTree(view: TableView, stats: StatsData, keys: UsageByAPIKeyItem[], names: UsageNames): UsageNode[] {
  const provider: Level = (row) => {
    const id = names.providerId(row.provider ?? '')
    return { id, label: names.providerName(id), provider: id }
  }
  const model: Level = (row) => ({ id: row.rawModel ?? '', label: row.rawModel || 'unknown' })

  switch (view) {
    case 'apiKey':
      return keys.flatMap((key) => {
        const deleted = !key.id && key.key !== '***'
        const mask = key.keyDisplay || (key.key === '***' ? '' : key.key)
        const head: Head = {
          id: key.id || key.key,
          label: key.name || mask || 'Unknown key',
          note: mask || undefined,
          state: deleted ? 'Deleted' : key.id && !key.active ? 'Disabled' : undefined,
        }
        const rows = key.models.map((row) => ({ ...row, rawModel: row.model }))
        return build(rows, [() => head, provider, model])
      })
    case 'provider': {
      const nodes = build(Object.values(stats.byModel ?? {}), [provider, model])
      for (const node of nodes) {
        const total: Row | undefined = stats.byProvider?.[node.provider ?? '']
        node.errors = total?.errors ?? 0
      }
      return nodes
    }
    case 'account':
      return build(Object.values(stats.byAccount ?? {}), [
        (row) => {
          const { id, label } = provider(row)
          return {
            id: `${id} ${row.connectionId ?? row.accountName}`,
            label: names.account(row.accountName ?? ''),
            note: label,
            provider: id,
          }
        },
        model,
      ])
    case 'endpoint':
      return build(Object.values(stats.byEndpoint ?? {}), [
        (row) => ({ id: row.endpoint ?? '', label: row.endpoint || 'unknown' }),
        provider,
        model,
      ])
    default:
      // A model served by one provider has nothing to open, so it names the provider instead.
      return build(Object.values(stats.byModel ?? {}), [model, provider]).map((node) =>
        node.children.length === 1
          ? { ...node, provider: node.children[0].provider, note: node.children[0].label, children: [] }
          : node
      )
  }
}

export function sortNodes(nodes: UsageNode[], key: UsageSortKey, dir: 1 | -1): UsageNode[] {
  const order = (a: UsageNode, b: UsageNode) => {
    const [x, y] = [a[key] ?? 0, b[key] ?? 0]
    const by = typeof x === 'string' ? x.localeCompare(String(y)) : x - Number(y)
    return dir * by || a.label.localeCompare(b.label)
  }
  return nodes
    .map((node) => (node.children.length ? { ...node, children: sortNodes(node.children, key, dir) } : node))
    .sort(order)
}

/** Rows whose name has the text, with everything below them, and the parents that lead there. */
export function searchNodes(nodes: UsageNode[], text: string): UsageNode[] {
  const needle = text.trim().toLowerCase()
  if (!needle) return nodes
  return nodes.flatMap((node) => {
    if (`${node.label} ${node.note ?? ''}`.toLowerCase().includes(needle)) return [node]
    const children = searchNodes(node.children, needle)
    return children.length ? [{ ...node, children }] : []
  })
}

/** The rows on screen: a closed row hides what is below it. */
export function openRows(nodes: UsageNode[], isOpen: (id: string) => boolean, depth = 0): { node: UsageNode; depth: number }[] {
  return nodes.flatMap((node) => [
    { node, depth },
    ...(node.children.length && isOpen(node.id) ? openRows(node.children, isOpen, depth + 1) : []),
  ])
}

/** One line per lowest row, named by the rows above it. */
export function usageCsv(nodes: UsageNode[]): string {
  // A leading = + - @ would run as a formula in a spreadsheet.
  const cell = (text: string) => `"${text.replace(/^[=+\-@]/, "'$&").replaceAll('"', '""')}"`
  const lines = (list: UsageNode[], path: string[]): string[] =>
    list.flatMap((node) => {
      const names = [...path, node.label]
      if (node.children.length) return lines(node.children, names)
      return [
        [
          cell(names.join(' / ')),
          node.requests,
          node.promptTokens,
          node.completionTokens,
          node.cachedTokens,
          node.cost.toFixed(6),
          node.lastUsed,
        ].join(','),
      ]
    })
  return ['name,requests,input_tokens,output_tokens,cached_tokens,cost_usd,last_used', ...lines(nodes, [])].join('\n')
}
