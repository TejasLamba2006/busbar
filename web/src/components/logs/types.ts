export interface RequestLogSettings {
  enabled: boolean
  maxRecords: number
  /** 0: payloads are stored uncut. */
  maxJsonKB: number
  total: number
  lockedByEnv?: boolean
}

export interface RequestLogItem {
  id: string
  ts: number
  provider: string | null
  model: string | null
  connectionId: string | null
  status: string
  durationMs: number
  ttftMs: number | null
  promptTokens: number
  completionTokens: number
  cachedTokens: number
  cost: number
  /** The tokens cost something, but no price is known: `cost` is 0 and says nothing. */
  unpriced?: boolean
  preview: string
  hasPayload: boolean
  /** `null`: stored before the caller was recorded. '': made without a key. */
  keyName: string | null
  /** Text around a search hit, '' without one. */
  snippet: string
}

export interface KeyChoice {
  id: string
  name: string
}

export interface RequestLogPage {
  items: RequestLogItem[]
  pagination: { page: number; pageSize: number; totalItems: number; totalPages: number }
  observability: RequestLogSettings
  providers: string[]
  apiKeys: KeyChoice[]
}

export interface ToolCall {
  name?: string
  arguments?: unknown
  input?: unknown
  function?: { name?: string; arguments?: unknown }
}

export interface ContentPart {
  type?: string
  text?: string
  name?: string
  input?: unknown
  content?: unknown
}

export interface Message {
  role?: string
  content?: unknown
  tool_calls?: ToolCall[]
  _omitted?: number
}

/** A captured payload (`request`, `response`, ...): the members the viewer and cURL builder read. */
export interface Payload {
  messages?: Message[]
  questions?: unknown
  input?: unknown
  prompt?: unknown
  state?: unknown
  query?: unknown
  url?: unknown
  file?: unknown
  temperature?: unknown
  max_tokens?: unknown
  stream?: unknown
  content?: unknown
  thinking?: string
  tool_calls?: ToolCall[]
  answers?: unknown
  text?: unknown
  results?: unknown
  _truncated?: boolean
  _originalSize?: number
  _preview?: string
  _shrunk?: { stringLimit: number; arrayKeep?: number; originalSize: number }
  [member: string]: unknown
}

/** A stored detail row; payload members are whatever the writer captured. */
export interface RequestDetail {
  /** The tokens cost something, but no price is known: `cost` is 0 and says nothing. */
  unpriced?: boolean
  id?: string
  provider?: string
  model?: string
  connectionId?: string
  endpoint?: string
  status?: string
  timestamp?: string
  latency?: { total?: number; ttft?: number }
  tokens?: { prompt_tokens?: number; completion_tokens?: number; cached_tokens?: number }
  cost?: number
  request?: Payload
  providerRequest?: Payload
  providerResponse?: Payload
  response?: Payload
}

export interface TimelineRow {
  id: string
  ts: number
  durationMs: number
  ttftMs: number | null
  status: string
  detailId: string | null
  provider: string | null
  model: string | null
  connectionId: string | null
  promptTokens: number
  completionTokens: number
  /** '' without a key; absent on rows built from the error log. */
  keyName?: string
}

export interface ActivityEvent {
  id: number
  ts: number
  type: string
  actor: string
  target: string | null
  summary: string
  meta: Record<string, unknown> | null
}

export interface ProxyEntry {
  id: number
  ts: number
  via: string
  proxy: string
  host: string
  status: number | null
  ok: boolean
  error: string | null
  latencyMs: number
  connectionId: string | null
}
