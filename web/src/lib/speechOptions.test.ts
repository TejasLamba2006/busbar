import { describe, expect, test } from 'bun:test'
import { optionBody, optionError, optionFields, speechCurl, sttOptions, transcriptionCurl } from './speechOptions'
import { audioExtension, TTS_PROVIDER_CONFIG } from './ttsProviders'

const optionsOf = (provider: string) => TTS_PROVIDER_CONFIG[provider].options ?? []

/** Runs the printed command in a shell with curl replaced by a printer of its arguments. */
function shellArguments(command: string): string[] {
  const run = Bun.spawnSync(['bash', '-c', `curl() { printf '%s\\0' "$@"; }\n${command}`])
  return run.stdout.toString().split('\0').slice(0, -1)
}

describe('speech options', () => {
  test('sends only what differs from the provider default', () => {
    const values = { speed: '1', temperature: '0.6', enable_preprocessing: false, dict_id: ' ', speech_sample_rate: '' }
    expect(optionBody(optionsOf('sarvam'), values)).toEqual({})
    expect(optionBody(optionsOf('sarvam'), { ...values, speed: '1.5', enable_preprocessing: true, speech_sample_rate: '8000' }))
      .toEqual({ speed: 1.5, enable_preprocessing: true, speech_sample_rate: 8000 })
  })

  test('nests the ElevenLabs voice settings and keeps zero and false', () => {
    const values = { 'voice_settings.stability': '0', 'voice_settings.use_speaker_boost': 'false', seed: '0' }
    expect(optionBody(optionsOf('elevenlabs'), values))
      .toEqual({ voice_settings: { stability: 0, use_speaker_boost: false }, seed: 0 })
  })

  test('refuses numbers outside the range of the provider', () => {
    const speed = optionsOf('soniox').find((option) => option.field === 'speed')!
    expect(optionError(speed, { speed: '1.3' })).toBe('')
    expect(optionError(speed, { speed: '1.4' })).toBe('Enter a number from 0.7 to 1.3.')
    const seed = optionsOf('elevenlabs').find((option) => option.field === 'seed')!
    expect(optionError(seed, { seed: '1.5' })).toBe('Enter a whole number.')
  })

  test('shows the transcription fields a model names, with the limits of its provider', () => {
    expect(sttOptions('smallest', ['language', 'redact_pii']).map((option) => option.field)).toEqual(['language', 'redact_pii'])
    expect(sttOptions('elevenlabs', ['temperature'])[0].max).toBe(2)
    expect(sttOptions('openai', ['temperature'])[0].max).toBe(1)
  })

  test('leaves out the speaker count while speakers are detected', () => {
    const options = sttOptions('elevenlabs', ['diarize', 'num_speakers'])
    expect(optionFields(options, { num_speakers: '3', diarize: true })).toEqual([['diarize', 'true']])
    expect(optionFields(options, { num_speakers: '3', diarize: false })).toEqual([['num_speakers', '3']])
  })
})

describe('curl examples', () => {
  test('a shell reads back the exact JSON body', () => {
    const body = { model: 'soniox/tts', input: 'It\'s "fine" [slowly] $HOME\nsecond line' }
    const args = shellArguments(speechCurl('http://localhost/v1/audio/speech', 'KEY', body, 'speech.wav'))
    expect(JSON.parse(args[args.indexOf('-d') + 1])).toEqual(body)
    expect(args.slice(-2)).toEqual(['--output', 'speech.wav'])
  })

  test('a shell reads back the exact transcription fields', () => {
    const args = shellArguments(transcriptionCurl('http://localhost/x', 'KEY', "it's.mp3", [['keyterms', '@home, <b>']]))
    expect(args).toContain('file=@"it\'s.mp3"')
    expect(args.slice(-2)).toEqual(['--form-string', 'keyterms=@home, <b>'])
  })
})

test('the download is named after the audio that arrived', () => {
  expect(audioExtension('audio/wav', 'mp3')).toBe('wav')
  expect(audioExtension('audio/mpeg; charset=binary', 'wav')).toBe('mp3')
  expect(audioExtension('audio/ogg', 'opus')).toBe('opus')
  expect(audioExtension('application/octet-stream', 'pcm')).toBe('pcm')
})
