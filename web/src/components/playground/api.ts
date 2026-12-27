// The Playground's calls. The dashboard session authenticates them; no engine key is sent.
import { ApiError, formatApiError, handleUnauthorized, responseErrorMessage } from '../../api/runtime'
import type { Attachment, Message, Mode, Result, Settings, ToolCall } from './types'

export const MAX_FILE_BYTES = 20 * 1024 * 1024
export const MAX_FILES = 10
const TOKEN_HEADER = 'x-playground-video-token'

function query(params: Record<string, string>): string {
  const search = new URLSearchParams(Object.entries(params).filter(([, value]) => value)).toString()
  return search ? `?${search}` : ''
}

async function send(path: string, init: RequestInit = {}): Promise<Response> {
  const res = await fetch(path, init)
  if (res.status === 401 && !path.startsWith('/api/playground/video/')) handleUnauthorized(path)
  if (!res.ok) throw new ApiError(await responseErrorMessage(res), res.status)
  return res
}

const json = (body: unknown, signal: AbortSignal): RequestInit => ({
  method: 'POST',
  headers: { 'Content-Type': 'application/json' },
  body: JSON.stringify(body),
  signal,
})

/** What went wrong, for someone who does not read status codes. */
export function plainError(error: unknown): string {
  if (!(error instanceof ApiError)) {
    return error instanceof TypeError
      ? 'Could not reach the gateway. Check that it is running and try again.'
      : error instanceof Error
        ? error.message
        : String(error)
  }
  const lead: Record<number, string> = {
    401: 'You are signed out, or the video link has expired.',
    403: 'This key is not allowed to do that.',
    404: 'No account is available to serve this model.',
    413: 'That is too large to send.',
    429: 'Too many requests, or the budget is used up. Wait and try again.',
  }
  const head = lead[error.status] ?? (error.status >= 500 ? 'The provider or the gateway failed.' : 'The request was refused.')
  return `${head} ${error.message}`
}

export async function listModels(mode: Mode, keyId: string, signal?: AbortSignal): Promise<string[]> {
  const res = await send(`/api/playground/models${query({ kind: mode, keyId })}`, { signal })
  const body = (await res.json()) as { data?: { id: string }[] }
  return (body.data ?? []).map((model) => model.id)
}

function dataUrl(blob: Blob): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader()
    reader.onload = () => resolve(reader.result as string)
    reader.onerror = () => reject(reader.error)
    reader.readAsDataURL(blob)
  })
}

async function userContent(text: string, attachments: Attachment[]) {
  if (attachments.length === 0) return text
  const parts: object[] = text ? [{ type: 'text', text }] : []
  for (const attachment of attachments) {
    parts.push(
      attachment.type.startsWith('image/')
        ? { type: 'image_url', image_url: { url: await dataUrl(attachment.file) } }
        : { type: 'text', text: `File ${attachment.name}:\n${await attachment.file.text()}` },
    )
  }
  return parts
}

/** The conversation as the model reads it: failed and empty turns are left out. */
export async function chatMessages(history: Message[], system: string): Promise<object[]> {
  const out: object[] = system.trim() ? [{ role: 'system', content: system }] : []
  for (const message of history) {
    if (message.role === 'user') {
      out.push({ role: 'user', content: await userContent(message.content, message.attachments ?? []) })
      continue
    }
    const calls = message.toolCalls ?? []
    // A call with no result would make the next turn invalid, so it goes unanswered or not at all.
    const answered = calls.filter((call) => call.result !== undefined)
    if (!message.content && answered.length === 0) continue
    out.push({
      role: 'assistant',
      content: message.content || null,
      ...(answered.length
        ? { tool_calls: answered.map((c) => ({ id: c.id, type: 'function', function: { name: c.name, arguments: c.arguments } })) }
        : {}),
    })
    for (const call of answered) out.push({ role: 'tool', tool_call_id: call.id, content: call.result })
  }
  return out
}

/** The `tools` setting, or undefined when empty. Throws a sentence a person can act on. */
export function parseTools(text: string): object[] | undefined {
  if (!text.trim()) return undefined
  let tools: unknown
  try {
    tools = JSON.parse(text)
  } catch {
    throw new Error('Tools is not valid JSON.')
  }
  if (!Array.isArray(tools)) throw new Error('Tools must be a JSON array of function tools.')
  return tools as object[]
}

export interface Reply {
  content: string
  reasoning: string
  toolCalls: ToolCall[]
  model: string
  tokens: number | null
}

/** Folds one SSE `data:` payload of a Chat Completions stream into `reply`. */
export function applyFrame(reply: Reply, data: string): void {
  const frame = JSON.parse(data) as Record<string, any>
  if (frame.error) throw new ApiError(formatApiError(frame.error, 'The stream failed.'), 502)
  if (typeof frame.model === 'string' && frame.model) reply.model = frame.model
  if (typeof frame.usage?.total_tokens === 'number') reply.tokens = frame.usage.total_tokens
  const delta = frame.choices?.[0]?.delta
  if (!delta) return
  if (typeof delta.content === 'string') reply.content += delta.content
  const thought = delta.reasoning_content ?? delta.reasoning
  if (typeof thought === 'string') reply.reasoning += thought
  for (const [position, part] of (delta.tool_calls ?? []).entries()) {
    const call = (reply.toolCalls[part.index ?? position] ??= { id: '', name: '', arguments: '' })
    call.id ||= part.id ?? ''
    call.name += part.function?.name ?? ''
    call.arguments += part.function?.arguments ?? ''
  }
}

export async function streamChat(
  options: { model: string; history: Message[]; settings: Settings; keyId: string; signal: AbortSignal },
  onUpdate: (reply: Reply) => void,
): Promise<void> {
  const { settings, keyId, signal } = options
  const tools = parseTools(settings.tools)
  const res = await send(
    `/api/playground/chat${query({ keyId })}`,
    json(
      {
        model: options.model,
        messages: await chatMessages(options.history, settings.system),
        stream: true,
        stream_options: { include_usage: true },
        ...(settings.temperature ? { temperature: Number(settings.temperature) } : {}),
        ...(settings.maxTokens ? { max_tokens: Number(settings.maxTokens) } : {}),
        ...(tools ? { tools } : {}),
      },
      signal,
    ),
  )
  const reader = res.body?.getReader()
  if (!reader) throw new Error('The gateway returned no stream.')
  const reply: Reply = { content: '', reasoning: '', toolCalls: [], model: '', tokens: null }
  const decoder = new TextDecoder()
  let buffer = ''
  try {
    for (;;) {
      const { done, value } = await reader.read()
      buffer += done ? '\n' : decoder.decode(value, { stream: true })
      const lines = buffer.split('\n')
      buffer = lines.pop() ?? ''
      for (const line of lines) {
        if (!line.startsWith('data:')) continue
        const data = line.slice(5).trim()
        if (data && data !== '[DONE]') applyFrame(reply, data)
      }
      onUpdate(reply)
      if (done) return
    }
  } finally {
    void reader.cancel().catch(() => {})
  }
}

/** Only these may become an `src` or a download link: a provider names the URL. */
export function safeMediaSrc(src: unknown): string | null {
  return typeof src === 'string' && /^(https?:|data:(image|audio|video)\/|blob:)/i.test(src) ? src : null
}

export function videoResult(body: any, job?: string, token?: string): Extract<Result, { kind: 'video' }> {
  const videos = [body?.video, ...(body?.videos ?? []), ...(body?.data ?? [])]
    .map((v) => safeMediaSrc(typeof v === 'string' ? v : (v?.url ?? (v?.b64_json && `data:video/mp4;base64,${v.b64_json}`))))
    .filter((v): v is string => v !== null)
  const word = String(body?.status ?? '').toLowerCase()
  const status = /fail|error|expired|cancel/.test(word)
    ? 'failed'
    : /done|complete|succe/.test(word) || videos.length > 0
      ? 'done'
      : 'pending'
  return { kind: 'video', status, job: job ?? body?.request_id ?? body?.id, token, videos: [...new Set(videos)] }
}

export async function generate(
  options: { mode: Exclude<Mode, 'chat'>; model: string; text: string; file?: Attachment; settings: Settings; keyId: string; signal: AbortSignal },
): Promise<Result> {
  const { mode, model, text, settings, keyId, signal } = options
  const path = `/api/playground/${mode}${query({ keyId })}`
  if (mode === 'stt') {
    const form = new FormData()
    form.set('model', model)
    if (settings.language) form.set('language', settings.language)
    form.set('file', options.file!.file, options.file!.name)
    const res = await send(path, { method: 'POST', body: form, signal })
    const raw = await res.text()
    try {
      return { kind: 'text', text: (JSON.parse(raw) as { text?: string }).text ?? raw }
    } catch {
      return { kind: 'text', text: raw }
    }
  }
  const body =
    mode === 'tts'
      ? { model, input: text, voice: settings.voice || undefined, response_format: 'mp3' }
      : mode === 'embedding'
        ? { model, input: text }
        : mode === 'image'
          ? { model, prompt: text, size: settings.size || undefined }
          : { model, prompt: text }
  const res = await send(path, json(body, signal))
  if (mode === 'tts') return { kind: 'audio', blob: await res.blob() }
  const answer = (await res.json()) as any
  if (mode === 'video') return videoResult(answer, undefined, res.headers.get(TOKEN_HEADER) ?? undefined)
  if (mode === 'image') {
    const images = (answer.data ?? [])
      .map((d: any) => ({ src: safeMediaSrc(d.url ?? (d.b64_json && `data:image/png;base64,${d.b64_json}`)), caption: d.revised_prompt }))
      .filter((image: { src: string | null }) => image.src)
    if (images.length === 0) throw new Error('The provider answered without a picture.')
    return { kind: 'image', images }
  }
  return {
    kind: 'embedding',
    vectors: (answer.data ?? []).map((d: any, i: number) => ({
      index: d.index ?? i,
      dimensions: Array.isArray(d.embedding) ? d.embedding.length : null,
      preview: Array.isArray(d.embedding) ? d.embedding.slice(0, 8).join(', ') : String(d.embedding).slice(0, 80),
    })),
  }
}

export async function pollVideo(job: string, token: string, keyId: string, signal: AbortSignal) {
  const res = await send(`/api/playground/video/${encodeURIComponent(job)}${query({ keyId })}`, {
    headers: { [TOKEN_HEADER]: token },
    signal,
  })
  return videoResult(await res.json(), job, token)
}
