// The options of the two speech cards, as data: one row here is one field on the
// screen, in the request and in the curl example.

export interface OptionChoice {
  value: string | number | boolean
  label: string
}

export interface SpeechOption {
  /** Name in the request. A dot nests it: "voice_settings.speed". */
  field: string
  label: string
  type: 'number' | 'select' | 'switch' | 'text'
  min?: number
  max?: number
  step?: number
  choices?: OptionChoice[]
  /** What the provider does without this field. That value is never sent. */
  default?: string | number | boolean
  placeholder?: string
  help?: string
  /** Shown at once. The others wait under "More options". */
  common?: boolean
  /** Only for these audio formats. */
  formats?: string[]
}

export type OptionValues = Record<string, string | boolean>

/** Choices whose label is the value itself. */
export const plain = (...values: Array<string | number>): OptionChoice[] =>
  values.map((value) => ({ value, label: String(value) }))

export const hertz = (...rates: number[]): OptionChoice[] =>
  rates.map((value) => ({ value, label: `${value} Hz` }))

export function optionError(option: SpeechOption, values: OptionValues): string {
  const text = String(values[option.field] ?? '').trim()
  if (option.type !== 'number' || !text) return ''
  const value = Number(text)
  if (!Number.isFinite(value)) return 'Enter a number.'
  if (option.step === 1 && !Number.isInteger(value)) return 'Enter a whole number.'
  if ((option.min !== undefined && value < option.min) || (option.max !== undefined && value > option.max)) {
    return `Enter a number from ${option.min} to ${option.max}.`
  }
  return ''
}

/** The value to send, or undefined when the provider's default stays in place. */
export function sentValue(option: SpeechOption, values: OptionValues): string | number | boolean | undefined {
  const raw = values[option.field]
  let value: string | number | boolean | undefined
  if (option.type === 'switch') {
    value = raw === true
    return value === (option.default ?? false) ? undefined : value
  }
  const text = String(raw ?? '').trim()
  if (!text) return undefined
  if (option.type === 'number') value = Number(text)
  else if (option.type === 'select') value = option.choices?.find((choice) => String(choice.value) === text)?.value
  else value = text
  return value === option.default ? undefined : value
}

/** The changed options as a JSON body, nested where a field name has a dot. */
export function optionBody(options: SpeechOption[], values: OptionValues): Record<string, unknown> {
  const body: Record<string, unknown> = {}
  for (const option of options) {
    const value = sentValue(option, values)
    if (value === undefined) continue
    const [name, child] = option.field.split('.')
    if (child) body[name] = { ...(body[name] as Record<string, unknown> | undefined), [child]: value }
    else body[name] = value
  }
  return body
}

/** The changed options as multipart fields. */
export function optionFields(options: SpeechOption[], values: OptionValues): Array<[string, string]> {
  return options.flatMap((option): Array<[string, string]> => {
    const value = sentValue(option, values)
    return value === undefined ? [] : [[option.field, String(value)]]
  })
}

const quote = (text: string) => `'${text.replaceAll("'", `'\\''`)}'`

export function speechCurl(url: string, key: string, body: unknown, output: string | null): string {
  const lines = [
    `curl -X POST ${quote(url)}`,
    `-H 'Content-Type: application/json'`,
    `-H ${quote(`Authorization: Bearer ${key}`)}`,
    `-d ${quote(JSON.stringify(body))}`,
  ]
  if (output) lines.push(`--output ${output}`)
  return lines.join(' \\\n  ')
}

export function transcriptionCurl(url: string, key: string, fileName: string, fields: Array<[string, string]>): string {
  const file = fileName.replaceAll('\\', '\\\\').replaceAll('"', '\\"')
  return [
    `curl -X POST ${quote(url)}`,
    `-H ${quote(`Authorization: Bearer ${key}`)}`,
    `-F ${quote(`file=@"${file}"`)}`,
    // --form-string, because -F reads a value that starts with @ or < as a file name.
    ...fields.map(([name, value]) => `--form-string ${quote(`${name}=${value}`)}`),
  ].join(' \\\n  ')
}

const TRANSCRIPT_FORMATS: OptionChoice[] = [
  { value: 'json', label: 'JSON' },
  { value: 'text', label: 'Text' },
  { value: 'verbose_json', label: 'JSON with details' },
]

/** Every transcription field. A model shows the ones its `params` name. */
const STT_OPTIONS: SpeechOption[] = [
  { field: 'language', label: 'Language', type: 'text', placeholder: 'Detected automatically', help: 'A code such as en', common: true },
  {
    field: 'response_format', label: 'Format', type: 'select', default: 'json', common: true,
    choices: [...TRANSCRIPT_FORMATS, ...plain('srt', 'vtt')],
  },
  {
    field: 'mode', label: 'Mode', type: 'select', default: 'transcribe', common: true,
    choices: [
      { value: 'transcribe', label: 'Transcribe' },
      { value: 'codemix', label: 'Mixed languages' },
      { value: 'translit', label: 'Latin script' },
      { value: 'translate', label: 'Translate to English' },
      { value: 'verbatim', label: 'Word for word' },
    ],
  },
  { field: 'prompt', label: 'Prompt', type: 'text', placeholder: 'Background that helps with names and terms', common: true },
  { field: 'keyterms', label: 'Key terms', type: 'text', help: 'Separate them with commas', common: true },
  { field: 'diarize', label: 'Label speakers', type: 'switch', common: true },
  { field: 'num_speakers', label: 'Speaker count', type: 'number', min: 1, max: 32, step: 1, placeholder: 'Detected automatically' },
  { field: 'temperature', label: 'Temperature', type: 'number', min: 0, max: 1, step: 0.1, placeholder: 'Provider decides' },
  {
    field: 'timestamps_granularity', label: 'Timestamps', type: 'select',
    choices: [{ value: 'word', label: 'Per word' }, { value: 'character', label: 'Per character' }, { value: 'none', label: 'None' }],
  },
  { field: 'word_timestamps', label: 'Word timestamps', type: 'switch' },
  { field: 'tag_audio_events', label: 'Tag sounds', type: 'switch', help: 'Marks sounds such as [laughter]' },
  { field: 'no_verbatim', label: 'Skip filler words', type: 'switch' },
  {
    field: 'numbers_format', label: 'Numbers', type: 'select',
    choices: [{ value: 'digits', label: 'As digits' }, { value: 'words', label: 'As words' }],
  },
  { field: 'transcript_edit', label: 'Transcript edit', type: 'text' },
  { field: 'seed', label: 'Seed', type: 'number', min: 0, max: 4294967295, step: 1, placeholder: 'Random' },
  { field: 'redact_pii', label: 'Hide personal data', type: 'switch' },
  { field: 'redact_pci', label: 'Hide card data', type: 'switch' },
  { field: 'emotion_detection', label: 'Detect emotion', type: 'switch' },
  { field: 'gender_detection', label: 'Detect gender', type: 'switch' },
]

/** Where a provider differs from the row above. */
const STT_DIFFERENCES: Record<string, Record<string, Partial<SpeechOption>>> = {
  elevenlabs: { temperature: { max: 2 } },
  soniox: {
    response_format: { choices: TRANSCRIPT_FORMATS },
    language: { help: 'One code or several, such as hi,en' },
  },
  smallest: { response_format: { choices: TRANSCRIPT_FORMATS } },
  sarvam: {
    response_format: { choices: TRANSCRIPT_FORMATS },
    language: { help: 'A code such as hi-IN' },
  },
}

export const STT_FILE_NOTES: Record<string, string> = {
  sarvam: 'Sarvam takes at most 30 seconds of audio.',
}

export function sttOptions(providerId: string, params: string[]): SpeechOption[] {
  return STT_OPTIONS.filter((option) => params.includes(option.field)).map((option) => ({
    ...option,
    ...STT_DIFFERENCES[providerId]?.[option.field],
  }))
}

const LIVE_STT_MODELS: Record<string, string> = {
  soniox: 'stt-rt-v6',
  smallest: 'pulse',
  sarvam: 'saaras:v4',
  elevenlabs: 'scribe_v2_realtime',
  deepgram: 'nova-3',
}
const LIVE_TTS_PROVIDERS = ['soniox', 'smallest', 'sarvam', 'elevenlabs']

/** The WebSocket path of live speech, or '' when the provider has none. */
export function livePath(kind: 'stt' | 'tts', providerId: string, model = '', voice = ''): string {
  if (kind === 'stt') {
    const live = LIVE_STT_MODELS[providerId]
    return live ? `/v1/audio/transcriptions/stream?model=${providerId}/${live}` : ''
  }
  if (!LIVE_TTS_PROVIDERS.includes(providerId) || !model) return ''
  // ElevenLabs v3 and v4 name their voices in the messages, the others in the address.
  const inAddress = providerId === 'elevenlabs' && !/^eleven_v[34]/.test(model)
  const chosen = inAddress ? `&voice=${encodeURIComponent(voice || 'VOICE_ID')}` : ''
  return `/v1/audio/speech/stream?model=${providerId}/${model}${chosen}`
}
