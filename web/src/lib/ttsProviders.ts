import { hertz, plain, type SpeechOption } from './speechOptions'

export interface TTSProviderConfig {
  hasLanguageDropdown?: boolean
  hasModelSelector?: boolean
  hasBrowseButton?: boolean
  hasVoiceIdInput?: boolean
  voiceSource?: 'hardcoded' | 'api-language' | 'config' | 'manual'
  modelKey?: string
  voiceKey?: string
  voicesPerModel?: boolean
  apiEndpoint?: string
  defaultVoiceId?: string
  /** The voice goes in its own `voice` field instead of the end of the model id. */
  voiceField?: boolean
  /** What `response_format` accepts, best known first. Without a list the provider has one format. */
  formats?: string[]
  /** The one format of a provider without `formats`. */
  onlyFormat?: string
  options?: SpeechOption[]
  textHelp?: string
}

const language = (help: string): SpeechOption => ({
  field: 'language', label: 'Language', type: 'text', placeholder: 'Provider decides', help, common: true,
})
const speed = (field: string, min: number, max: number, more: Partial<SpeechOption> = {}): SpeechOption => ({
  field, label: 'Speed', type: 'number', min, max, step: 0.05, common: true, ...more,
})

/** Left empty, these keep what is saved with the voice at ElevenLabs. */
const OWN = "Voice's own setting"

const ELEVENLABS_OPTIONS: SpeechOption[] = [
  language('A code such as en'),
  speed('voice_settings.speed', 0.7, 1.2, { placeholder: OWN }),
  { field: 'voice_settings.stability', label: 'Stability', type: 'number', min: 0, max: 1, step: 0.05, placeholder: OWN, common: true },
  { field: 'voice_settings.similarity_boost', label: 'Similarity', type: 'number', min: 0, max: 1, step: 0.05, placeholder: OWN },
  { field: 'voice_settings.style', label: 'Style', type: 'number', min: 0, max: 1, step: 0.05, placeholder: OWN },
  {
    field: 'voice_settings.use_speaker_boost', label: 'Speaker boost', type: 'select', placeholder: OWN,
    choices: [{ value: true, label: 'On' }, { value: false, label: 'Off' }],
  },
  {
    field: 'apply_text_normalization', label: 'Spell out numbers', type: 'select', default: 'auto',
    choices: [{ value: 'auto', label: 'Automatic' }, { value: 'on', label: 'On' }, { value: 'off', label: 'Off' }],
  },
  { field: 'seed', label: 'Seed', type: 'number', min: 0, max: 4294967295, step: 1, placeholder: 'Random' },
  { field: 'previous_text', label: 'Text before', type: 'text', help: 'Keeps the tone when you generate a longer text in parts' },
  { field: 'next_text', label: 'Text after', type: 'text' },
  {
    field: 'output_format', label: 'Exact format', type: 'select', placeholder: 'From the format above',
    help: 'Codec, sample rate and bitrate. It replaces the format above.',
    choices: plain(
      'mp3_22050_32', 'mp3_24000_48', 'mp3_44100_32', 'mp3_44100_64', 'mp3_44100_96', 'mp3_44100_128', 'mp3_44100_192',
      'opus_48000_32', 'opus_48000_64', 'opus_48000_96', 'opus_48000_128', 'opus_48000_192',
      'pcm_8000', 'pcm_16000', 'pcm_22050', 'pcm_24000', 'pcm_32000', 'pcm_44100', 'pcm_48000',
      'wav_8000', 'wav_16000', 'wav_22050', 'wav_24000', 'wav_32000', 'wav_44100', 'wav_48000',
      'ulaw_8000', 'alaw_8000',
    ),
  },
]

const SONIOX_OPTIONS: SpeechOption[] = [
  { ...language('A code such as hi or en. Every voice speaks every language.'), placeholder: 'Hindi or English, by the script of the text' },
  speed('speed', 0.7, 1.3, { default: 1, placeholder: '1' }),
  { field: 'reduce_silence', label: 'Shorten pauses', type: 'switch', common: true },
  { field: 'sample_rate', label: 'Sample rate', type: 'select', choices: hertz(8000, 16000, 24000, 32000, 44100, 48000) },
  {
    field: 'bitrate', label: 'Bitrate', type: 'select', formats: ['mp3', 'opus', 'aac'],
    choices: [16000, 32000, 64000, 96000, 128000, 192000, 256000, 320000].map((value) => ({ value, label: `${value / 1000} kbit/s` })),
  },
]

const SMALLEST_OPTIONS: SpeechOption[] = [
  language('A code such as en or hi'),
  speed('speed', 0.5, 2, { default: 1, placeholder: '1' }),
  { field: 'sample_rate', label: 'Sample rate', type: 'select', default: 24000, choices: hertz(8000, 16000, 24000, 44100) },
]

const SARVAM_OPTIONS: SpeechOption[] = [
  language('A code such as hi-IN'),
  speed('speed', 0.5, 2, { default: 1, placeholder: '1' }),
  { field: 'temperature', label: 'Temperature', type: 'number', min: 0.01, max: 1, step: 0.01, default: 0.6, placeholder: '0.6', help: 'Higher is more expressive', common: true },
  { field: 'speech_sample_rate', label: 'Sample rate', type: 'select', default: 24000, choices: hertz(8000, 16000, 22050, 24000) },
  { field: 'enable_preprocessing', label: 'Spell out numbers', type: 'switch', help: 'Also reads English words and dates as speech' },
  { field: 'dict_id', label: 'Dictionary id', type: 'text', help: 'A pronunciation dictionary from your Sarvam account' },
]

export const TTS_PROVIDER_CONFIG: Record<string, TTSProviderConfig> = {
  'google-tts': {
    hasLanguageDropdown: false,
    hasModelSelector: false,
    hasBrowseButton: true,
    voiceSource: 'hardcoded',
  },
  'openai': {
    hasLanguageDropdown: false,
    hasModelSelector: true,
    hasBrowseButton: false,
    voiceSource: 'hardcoded',
    modelKey: 'openai-tts-models',
    voiceKey: 'openai-tts-voices',
    voicesPerModel: true,
  },
  'openrouter': {
    hasLanguageDropdown: false,
    hasModelSelector: true,
    hasBrowseButton: false,
    voiceSource: 'hardcoded',
    modelKey: 'openrouter-tts-models',
    voiceKey: 'openrouter-tts-voices',
    voicesPerModel: true,
  },
  'elevenlabs': {
    hasLanguageDropdown: false,
    hasModelSelector: true,
    hasBrowseButton: true,
    hasVoiceIdInput: true,
    voiceSource: 'api-language',
    modelKey: 'elevenlabs-tts-models',
    apiEndpoint: '/api/media-providers/tts/voices?provider=elevenlabs',
    voiceField: true,
    formats: ['mp3', 'wav', 'opus', 'pcm'],
    options: ELEVENLABS_OPTIONS,
  },
  'soniox': {
    hasModelSelector: true,
    hasBrowseButton: true,
    hasVoiceIdInput: true,
    voiceSource: 'api-language',
    apiEndpoint: '/api/media-providers/tts/voices?provider=soniox',
    voiceField: true,
    formats: ['mp3', 'wav', 'opus', 'aac', 'flac', 'pcm'],
    options: SONIOX_OPTIONS,
    textHelp: 'You can add tags such as [slowly].',
  },
  'smallest': {
    hasModelSelector: true,
    hasBrowseButton: true,
    hasVoiceIdInput: true,
    voiceSource: 'api-language',
    apiEndpoint: '/api/media-providers/tts/voices?provider=smallest',
    voiceField: true,
    formats: ['mp3', 'wav', 'pcm'],
    options: SMALLEST_OPTIONS,
  },
  'sarvam': {
    hasModelSelector: true,
    hasBrowseButton: true,
    hasVoiceIdInput: true,
    voiceSource: 'api-language',
    apiEndpoint: '/api/media-providers/tts/voices?provider=sarvam',
    voiceField: true,
    formats: ['mp3', 'wav', 'opus', 'flac', 'aac'],
    options: SARVAM_OPTIONS,
  },
  'edge-tts': {
    hasLanguageDropdown: false,
    hasModelSelector: false,
    hasBrowseButton: true,
    voiceSource: 'api-language',
  },
  'selfhosted-tts': {
    hasModelSelector: true,
    hasVoiceIdInput: true,
    hasBrowseButton: false,
    // model and voice are typed by hand; the connected server decides what exists
    voiceSource: 'manual',
  },
  'local-device': {
    hasLanguageDropdown: false,
    hasModelSelector: false,
    hasBrowseButton: true,
    voiceSource: 'api-language',
  },
  'nvidia': {
    hasModelSelector: true,
    hasBrowseButton: false,
    hasVoiceIdInput: true,
    voiceSource: 'config',
  },
  'xai': {
    hasModelSelector: true,
    hasBrowseButton: false,
    hasVoiceIdInput: true,
    voiceSource: 'config',
    defaultVoiceId: 'eve',
  },
  'hyperbolic': {
    hasModelSelector: true,
    hasBrowseButton: false,
    voiceSource: 'config',
  },
  'deepgram': {
    hasModelSelector: false,
    hasBrowseButton: true,
    voiceSource: 'api-language',
    apiEndpoint: '/api/media-providers/tts/deepgram/voices',
  },
  'huggingface': {
    hasModelSelector: true,
    hasBrowseButton: false,
    voiceSource: 'config',
  },
  'cartesia': {
    hasModelSelector: true,
    hasBrowseButton: false,
    hasVoiceIdInput: true,
    voiceSource: 'config',
  },
  'playht': {
    hasModelSelector: true,
    hasBrowseButton: false,
    hasVoiceIdInput: true,
    voiceSource: 'config',
  },
  'coqui': {
    hasModelSelector: true,
    hasBrowseButton: false,
    hasVoiceIdInput: true,
    voiceSource: 'config',
  },
  'tortoise': {
    hasModelSelector: true,
    hasBrowseButton: false,
    hasVoiceIdInput: true,
    voiceSource: 'config',
  },
  'inworld': {
    hasModelSelector: true,
    hasBrowseButton: true,
    hasVoiceIdInput: true,
    voiceSource: 'api-language',
    modelKey: 'inworld-tts-models',
    apiEndpoint: '/api/media-providers/tts/inworld/voices',
  },
  'qwen': {
    hasModelSelector: true,
    hasBrowseButton: false,
    hasVoiceIdInput: true,
    voiceSource: 'config',
  },
  'minimax': {
    hasModelSelector: true,
    hasBrowseButton: true,
    hasVoiceIdInput: true,
    voiceSource: 'api-language',
    apiEndpoint: '/api/media-providers/tts/minimax/voices',
    defaultVoiceId: 'English_expressive_narrator',
  },
  'minimax-cn': {
    hasModelSelector: true,
    hasBrowseButton: true,
    hasVoiceIdInput: true,
    voiceSource: 'api-language',
    apiEndpoint: '/api/media-providers/tts/minimax/voices?provider=minimax-cn',
    defaultVoiceId: 'English_expressive_narrator',
  },
  'gemini': {
    hasLanguageDropdown: false,
    hasModelSelector: true,
    hasBrowseButton: false,
    voiceSource: 'hardcoded',
    options: [language('A code such as en')],
    modelKey: 'gemini-tts-models',
    voiceKey: 'gemini-tts-voices',
    voicesPerModel: true,
  },
  'xiaomi-mimo': {
    hasLanguageDropdown: false,
    hasModelSelector: true,
    hasBrowseButton: false,
    hasVoiceIdInput: false,
    onlyFormat: 'wav',
    options: [
      { field: 'style', label: 'Style', type: 'text', placeholder: 'How to say it', common: true },
      { field: 'language', label: 'Language', type: 'select', choices: plain('Chinese', 'English'), common: true },
    ],
    voiceSource: 'hardcoded',
    modelKey: 'xiaomi-mimo-tts-models',
    voicesPerModel: true,
  },
}

/** The file extension for a finished answer: what was sent decides, then what was asked for. */
export function audioExtension(contentType: string, asked: string): string {
  const type = contentType.split(';')[0].trim().toLowerCase()
  if (type === 'audio/ogg') return asked === 'opus' ? 'opus' : 'ogg'
  const known: Record<string, string> = {
    'audio/mpeg': 'mp3', 'audio/mp3': 'mp3', 'audio/wav': 'wav', 'audio/x-wav': 'wav', 'audio/wave': 'wav',
    'audio/opus': 'opus', 'audio/aac': 'aac', 'audio/flac': 'flac', 'audio/x-flac': 'flac', 'audio/pcm': 'pcm', 'audio/l16': 'pcm',
  }
  return known[type] ?? asked
}

/** Headerless audio, which a browser cannot play. */
export const isRawAudio = (extension: string) => ['pcm', 'ulaw', 'alaw'].includes(extension)
