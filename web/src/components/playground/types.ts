export type Mode = 'chat' | 'image' | 'tts' | 'stt' | 'embedding' | 'video'

export const MODES: { mode: Mode; label: string; icon: string; hint: string }[] = [
  { mode: 'chat', label: 'Chat', icon: 'chat', hint: 'Ask anything. Enter sends, Shift+Enter adds a line.' },
  { mode: 'image', label: 'Image', icon: 'image', hint: 'Describe the picture you want.' },
  { mode: 'tts', label: 'Speech', icon: 'record_voice_over', hint: 'Text to read aloud.' },
  { mode: 'stt', label: 'Transcribe', icon: 'mic', hint: 'Attach one audio file (20 MB at most).' },
  { mode: 'embedding', label: 'Embeddings', icon: 'data_array', hint: 'Text to turn into a vector.' },
  { mode: 'video', label: 'Video', icon: 'movie', hint: 'Describe the video you want.' },
]

/** Modes whose every call is billed per generation, so each one is confirmed. */
export const BILLED: ReadonlySet<Mode> = new Set<Mode>(['image', 'tts', 'video'])

export interface Attachment {
  name: string
  type: string
  size: number
  /** Kept as picked: IndexedDB stores blobs as they are. */
  file: Blob
}

export interface ToolCall {
  id: string
  name: string
  arguments: string
  result?: string
}

export type Result =
  | { kind: 'image'; images: { src: string; caption?: string }[] }
  | { kind: 'audio'; blob: Blob }
  | { kind: 'text'; text: string }
  | { kind: 'embedding'; vectors: { index: number; dimensions: number | null; preview: string }[] }
  | { kind: 'video'; status: 'pending' | 'done' | 'failed'; job?: string; token?: string; videos: string[] }

export interface Message {
  id: string
  role: 'user' | 'assistant' | 'tool'
  content: string
  reasoning?: string
  attachments?: Attachment[]
  toolCalls?: ToolCall[]
  toolCallId?: string
  result?: Result
  /** Why the turn failed, in words for a person. */
  error?: string
  /** Model, time and tokens, or that the turn was stopped. */
  note?: string
}

export interface Settings {
  system: string
  temperature: string
  maxTokens: string
  tools: string
  size: string
  voice: string
  language: string
}

export interface Session {
  id: string
  mode: Mode
  title: string
  model: string
  updatedAt: number
  settings: Settings
  messages: Message[]
}

export function newId(): string {
  return `${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`
}

export function newSession(mode: Mode, model = ''): Session {
  return {
    id: newId(),
    mode,
    title: `New ${MODES.find((m) => m.mode === mode)!.label.toLowerCase()}`,
    model,
    updatedAt: Date.now(),
    settings: { system: '', temperature: '', maxTokens: '', tools: '', size: '', voice: 'alloy', language: '' },
    messages: [],
  }
}

export function titleFrom(text: string): string {
  const line = text.replace(/\s+/g, ' ').trim()
  return line.length > 48 ? `${line.slice(0, 48)}…` : line
}
