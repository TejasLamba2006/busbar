import { describe, expect, test } from 'bun:test'
import { filterVoices, voiceList, voiceRows, type VoiceRow } from './voices'

const rows: VoiceRow[] = [
  { id: 'a1', name: 'Asha', lang: 'hi', langName: 'Hindi', gender: 'Female' },
  { id: 'a1', name: 'Asha', lang: 'en', langName: 'English', gender: 'Female' },
  { id: 'm1', name: 'Maya', lang: 'multi', langName: 'Every language', gender: 'female' },
  { id: 'r1', name: 'Rahul', lang: 'hi', langName: 'Hindi', gender: 'male' },
]
const none = { search: '', language: '', gender: '' }
const ids = (list: Array<{ id: string }>) => list.map((voice) => voice.id)

describe('voice list', () => {
  test('lists a voice once and finds it under each of its languages', () => {
    const { voices, languages } = voiceList(rows, '')
    expect(ids(voices)).toEqual(['a1', 'm1', 'r1'])
    expect(languages.map((language) => language.name)).toEqual(['English', 'Hindi'])
    expect(ids(filterVoices(voices, { ...none, language: 'en' }))).toEqual(['a1', 'm1'])
  })

  test('combines search, language and gender', () => {
    const { voices } = voiceList(rows, '')
    expect(ids(filterVoices(voices, { ...none, search: ' RAH' }))).toEqual(['r1'])
    expect(ids(filterVoices(voices, { search: 'a', language: 'hi', gender: 'female' }))).toEqual(['a1', 'm1'])
  })

  test('keeps the voices of the chosen model', () => {
    const bound = [
      { id: 'anu', model: 'bulbul:v3', lang: 'multi' },
      { id: 'anu', model: 'bulbul:v4-flash', lang: 'hi-IN' },
      { id: 'dev', model: 'bulbul:v4-flash', lang: 'hi-IN' },
    ]
    expect(ids(voiceList(bound, 'bulbul:v3').voices)).toEqual(['anu'])
    expect(voiceList(bound, 'bulbul:v4-flash').voices.map((voice) => voice.model)).toEqual(['bulbul:v4-flash', 'bulbul:v4-flash'])
  })

  test('reads an answer that only has language groups', () => {
    expect(ids(voiceRows({ byLang: { hi: { voices: [rows[0]] }, en: { voices: [rows[1]] } } }))).toEqual(['a1', 'a1'])
  })
})
