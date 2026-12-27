import { describe, expect, it } from 'bun:test'
import { readdirSync, readFileSync } from 'node:fs'
import { join, relative } from 'node:path'

const SRC = join(import.meta.dirname, '..')

/** 9router spellings that are identifiers: renaming them would lose a user's data or break a config. */
const IDENTIFIERS = [
  /9router[_.-](?:auth|key|pending_add|pending_import|mask_email|theme|locale|nav-\w+|oauth-(?:success|error))\b/g,
  /9router:\/\//g, // share link scheme
  /\.9router(?:\.json)?(?=[<",'\s])/g, // share file format
  /JCODE_9ROUTER_API_KEY|9ROUTER_API_KEY/g,
  /providers\.9router\b|providers\?\.\['9router'\]|["']9router["']\s*:|\\n\s*9router:|"_managedBy":"9router"/g,
  /(?:--provider|active model to) 9router\b/g, // provider id inside the user's crush.json
  /['"]9router(?:-(?:chat|image|tts|stt|video|embeddings|web-search|web-fetch))?['"]/g, // skill directory ids
  /has9Router|isKnown9RouterEndpoint/g,
]

function components(dir: string): string[] {
  return readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
    const path = join(dir, entry.name)
    if (entry.isDirectory()) return components(path)
    return entry.name.endsWith('.svelte') ? [path] : []
  })
}

function visibleText(source: string): string {
  const uncommented = source
    .replace(/<!--[\s\S]*?-->/g, '')
    .replace(/\/\*[\s\S]*?\*\//g, '')
    .replace(/(^|\s)\/\/.*$/gm, '$1')
  return IDENTIFIERS.reduce((text, identifier) => text.replace(identifier, ''), uncommented)
}

describe('Busbar mode names', () => {
  it('leaves no 9router in a component outside lib/brand.ts and the identifiers', () => {
    const hits = components(SRC).flatMap((path) =>
      visibleText(readFileSync(path, 'utf8'))
        .split('\n')
        .filter((line) => /9router/i.test(line))
        .map((line) => `${relative(SRC, path)}: ${line.trim()}`),
    )
    expect(hits).toEqual([])
  })

  it('gives Busbar its own names, commands and links', async () => {
    const previous = globalThis.document
    globalThis.document = { querySelector: () => ({ getAttribute: () => 'Busbar' }) } as never
    try {
      // The query makes a second module instance that reads the stubbed meta tag.
      const { BRAND, IS_BUSBAR } = await import(`./brand.ts?busbar`)
      expect(IS_BUSBAR).toBe(true)
      expect(JSON.stringify(BRAND)).not.toMatch(/9router/i)
      expect(BRAND.updateCommand).toBe('npm install -g busbar-ai@next && busbar restart')
      expect(BRAND.port).toBe(20128)
      expect(BRAND.changelogRawUrl).toContain('TejasLamba2006/busbar')
    } finally {
      globalThis.document = previous
    }
  })
})
