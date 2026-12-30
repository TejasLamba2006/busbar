// The voice list of a speech provider, ready for the picker.

/** A row as the server sends it. A voice comes once per language. */
export interface VoiceRow {
  id: string
  name?: string
  lang?: string
  langName?: string
  gender?: string
  description?: string
  accent?: string
  countryName?: string
  category?: string
  preview_url?: string
  /** Set when the voice works with this model only. */
  model?: string
}

export interface Voice {
  id: string
  name: string
  gender: string
  /** Accent, category and description in one line. */
  about: string
  previewUrl: string
  model: string
  languages: string[]
  search: string
}

export interface VoiceList {
  voices: Voice[]
  languages: Array<{ code: string; name: string }>
}

export interface VoiceFilter {
  search: string
  language: string
  gender: string
}

/** The code of a voice that speaks every language of its provider. */
const EVERY_LANGUAGE = 'multi'

const sentence = (text: string) => text.charAt(0).toUpperCase() + text.slice(1)

/** One entry per voice, for `model` when rows are bound to one. */
export function voiceList(rows: VoiceRow[], model: string): VoiceList {
  const voices = new Map<string, Voice>()
  const languages = new Map<string, string>()
  for (const row of rows) {
    if (!row.id || (row.model && model && row.model !== model)) continue
    const lang = row.lang || ''
    if (lang && lang !== EVERY_LANGUAGE) languages.set(lang, row.langName || lang)
    const known = voices.get(row.id)
    if (known) {
      if (!known.languages.includes(lang)) known.languages.push(lang)
      continue
    }
    const name = row.name || row.id
    voices.set(row.id, {
      id: row.id,
      name,
      gender: (row.gender || '').toLowerCase(),
      about: [row.accent || row.countryName, row.category, row.description]
        .flatMap((part) => (part ? [sentence(part)] : []))
        .join('. '),
      previewUrl: row.preview_url || '',
      model: row.model || '',
      languages: [lang],
      search: `${name} ${row.id}`.toLowerCase(),
    })
  }
  return {
    voices: [...voices.values()],
    languages: [...languages].map(([code, name]) => ({ code, name })).sort((a, b) => a.name.localeCompare(b.name)),
  }
}

export function filterVoices(voices: Voice[], { search, language, gender }: VoiceFilter): Voice[] {
  const wanted = search.trim().toLowerCase()
  return voices.filter(
    (voice) =>
      (!wanted || voice.search.includes(wanted)) &&
      (!gender || voice.gender === gender) &&
      (!language || voice.languages.includes(language) || voice.languages.includes(EVERY_LANGUAGE)),
  )
}

/** The rows of a voices answer. Some providers only fill the groups. */
export function voiceRows(answer: { voices?: VoiceRow[]; byLang?: Record<string, { voices?: VoiceRow[] }> }): VoiceRow[] {
  if (answer.voices?.length) return answer.voices
  return Object.values(answer.byLang ?? {}).flatMap((group) => group.voices ?? [])
}
