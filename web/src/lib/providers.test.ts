import assert from 'node:assert'
import { readdirSync, readFileSync } from 'node:fs'
import { join } from 'node:path'
import { afterEach, beforeEach, describe, it } from 'node:test'
import {
  getProvidersByKind,
  getReservedPrefixes,
  isChatProvider,
  MEDIA_PROVIDER_KINDS,
  PROVIDER_CATALOG,
  __setProviderCatalogForTest,
} from './providers'
import { getArtworkPath, getProviderGlyph } from '../components/connections/types'
import { registryItems } from './providers.registry-test'
import { PROVIDER_ID_TO_ALIAS } from './models'
import { pathToTab, TAB_ROUTES } from './router'

__setProviderCatalogForTest(registryItems)

describe('providers & media separation', () => {
  beforeEach(() => {
    __setProviderCatalogForTest(registryItems)
  })

  it('correctly classifies chat vs pure media providers', () => {
    const openai = PROVIDER_CATALOG.find((p) => p.id === 'openai')
    const anthropic = PROVIDER_CATALOG.find((p) => p.id === 'anthropic')
    const elevenlabs = PROVIDER_CATALOG.find((p) => p.id === 'elevenlabs')
    const deepgram = PROVIDER_CATALOG.find((p) => p.id === 'deepgram')
    const bfl = PROVIDER_CATALOG.find((p) => p.id === 'black-forest-labs')
    const voyage = PROVIDER_CATALOG.find((p) => p.id === 'voyage-ai')
    const runway = PROVIDER_CATALOG.find((p) => p.id === 'runwayml')
    const brave = PROVIDER_CATALOG.find((p) => p.id === 'brave-search')

    assert.ok(openai && isChatProvider(openai))
    assert.ok(anthropic && isChatProvider(anthropic))
    assert.ok(elevenlabs && !isChatProvider(elevenlabs))
    assert.ok(deepgram && !isChatProvider(deepgram))
    assert.ok(bfl && !isChatProvider(bfl))
    assert.ok(voyage && !isChatProvider(voyage))
    assert.ok(runway && !isChatProvider(runway))
    assert.ok(brave && !isChatProvider(brave))
  })

  it('retrieves providers by kind', () => {
    const ttsProviders = getProvidersByKind('tts')
    assert.ok(ttsProviders.some((p) => p.id === 'elevenlabs'))
    assert.ok(ttsProviders.some((p) => p.id === 'fish-audio'))
    assert.ok(ttsProviders.some((p) => p.id === 'openai'))
    assert.strictEqual(ttsProviders.some((p) => p.id === 'anthropic'), false)

    const sttProviders = getProvidersByKind('stt')
    assert.ok(sttProviders.some((p) => p.id === 'assemblyai'))
    assert.ok(sttProviders.some((p) => p.id === 'deepgram'))
    assert.ok(sttProviders.some((p) => p.id === 'openai'))

    const imageProviders = getProvidersByKind('image')
    assert.ok(imageProviders.some((p) => p.id === 'black-forest-labs'))
    assert.ok(imageProviders.some((p) => p.id === 'fal-ai'))
    assert.ok(imageProviders.some((p) => p.id === 'runwayml'))

    const videoProviders = getProvidersByKind('video')
    assert.ok(videoProviders.some((p) => p.id === 'runwayml'))

    const embeddingProviders = getProvidersByKind('embedding')
    assert.ok(embeddingProviders.some((p) => p.id === 'voyage-ai'))
    assert.ok(embeddingProviders.some((p) => p.id === 'openai'))

    assert.ok(MEDIA_PROVIDER_KINDS.length >= 6)
  })

  it('maps media router routes correctly', () => {
    assert.strictEqual(pathToTab('/dashboard/media-providers/embedding'), 'media-embedding')
    assert.strictEqual(pathToTab('/dashboard/media-providers/image'), 'media-image')
    assert.strictEqual(pathToTab('/dashboard/media-providers/tts'), 'media-tts')
    assert.strictEqual(pathToTab('/dashboard/media-providers/stt'), 'media-stt')
    assert.strictEqual(pathToTab('/dashboard/media-providers/video'), 'media-video')
    assert.strictEqual(pathToTab('/dashboard/media-providers/web'), 'media-web')

    assert.strictEqual(TAB_ROUTES['media-embedding'], '/dashboard/media-providers/embedding')
    assert.strictEqual(TAB_ROUTES['media-image'], '/dashboard/media-providers/image')
    assert.strictEqual(TAB_ROUTES['media-tts'], '/dashboard/media-providers/tts')
    assert.strictEqual(TAB_ROUTES['media-stt'], '/dashboard/media-providers/stt')
    assert.strictEqual(TAB_ROUTES['media-video'], '/dashboard/media-providers/video')
    assert.strictEqual(TAB_ROUTES['media-web'], '/dashboard/media-providers/web')
  })

  it('carries upstream display links (website/notice) for all registry providers', () => {
    // No upstream registry counterpart (Go-only entries), or no display link
    // upstream by design (mimo-free, mmf, opencode).
    const exempt = new Set(['freebuff', 'kimi-coding', 'mimo-free', 'mmf', 'opencode'])
    for (const p of PROVIDER_CATALOG) {
      if (exempt.has(p.id)) continue
      assert.ok(
        p.website || p.notice || p.authType || p.authHint,
        `${p.id} missing upstream display data (website/notice/authType/authHint)`
      )
    }
    const grokWeb = PROVIDER_CATALOG.find((p) => p.id === 'grok-web')
    assert.strictEqual(grokWeb?.authType, 'cookie')
    assert.ok(grokWeb?.authHint)
    const openai = PROVIDER_CATALOG.find((p) => p.id === 'openai')
    assert.strictEqual(openai?.notice?.apiKeyUrl, 'https://platform.openai.com/api-keys')
  })

  it('resolves every provider alias to a catalog with an entry', () => {
    const missing = Object.keys(PROVIDER_ID_TO_ALIAS).filter(
      (id) => !PROVIDER_CATALOG.some((p) => p.id === id || p.alias === id)
    )
    assert.deepStrictEqual(missing, [])
  })

  it('draws a shipped logo or a tile with initials for every provider', () => {
    const dir = join(import.meta.dirname, '../../public/providers')
    const files = new Set(readdirSync(dir))
    let logos = 0
    for (const { id } of PROVIDER_CATALOG) {
      if (getArtworkPath(id, undefined, files)) logos += 1
      else assert.match(getProviderGlyph(id).initials, /^[\p{L}\p{N}]{1,2}$/u, id)
    }
    assert.ok(logos > 100, 'the listing must reach the catalog')

    const broken = [...files].filter((file) => {
      const bytes = readFileSync(join(dir, file))
      return file.endsWith('.svg')
        ? // The tile behind a logo is light in both themes, so a logo that turns white would vanish.
          !bytes.toString('utf8').includes('</svg>') || bytes.includes('prefers-color-scheme')
        : bytes.toString('latin1', 1, 4) !== 'PNG' || !bytes.includes('IEND')
    })
    assert.deepStrictEqual(broken, [], `artwork that would not show: ${broken.join(', ')}`)
  })
})

describe('reserved prefixes served with the catalog', () => {
  afterEach(() => {
    __setProviderCatalogForTest(registryItems)
  })

  it('exposes the guard set as a lookup the dialog can consult', () => {
    __setProviderCatalogForTest([], [], ['anthropic', 'gh', 'openai-compatible'])
    const reserved = getReservedPrefixes()
    assert.ok(reserved.has('gh'), 'a registry alias belongs to the reserved set')
    assert.ok(!reserved.has('acme-prod'), 'a free namespace is not reserved')
  })

  it('is empty before a catalog is installed, rather than guessing', () => {
    __setProviderCatalogForTest([], [], [])
    assert.strictEqual(getReservedPrefixes().size, 0)
  })

  it('replaces the previous set on reload instead of merging it', () => {
    __setProviderCatalogForTest([], [], ['gh'])
    __setProviderCatalogForTest([], [], ['ant'])
    const reserved = getReservedPrefixes()
    assert.ok(reserved.has('ant'))
    assert.ok(!reserved.has('gh'), 'the earlier boot\'s set must not leak into the next')
  })
})
