/**
 * The icon font is drawn for this dashboard and holds only the icons it uses,
 * as ligatures. A name without a glyph shows up as the word itself, so every
 * name in the source has to be in `scripts/icons.json`.
 */

import { readdirSync, readFileSync, statSync } from 'node:fs'
import { join } from 'node:path'
import { describe, expect, it } from 'bun:test'
import drawn from '../../scripts/icons.json'

const SRC = join(import.meta.dirname, '..')
const ICON_FONT = join(SRC, 'assets', 'icons.woff2')
const NAMES = new Set([...Object.keys(drawn.icons), ...Object.keys(drawn.aliases)])

describe('icon font', () => {
  it('is a woff2 file under 40 KB', () => {
    expect(readFileSync(ICON_FONT).toString('latin1', 0, 4)).toBe('wOF2')
    expect(statSync(ICON_FONT).size).toBeLessThan(40 * 1024)
  })

  it('has a glyph for every icon the dashboard names', () => {
    const missing = new Set<string>()
    let seen = 0
    for (const file of readdirSync(SRC, { recursive: true, encoding: 'utf8' })) {
      if (!file.endsWith('.svelte')) continue
      const source = readFileSync(join(SRC, file), 'utf8')
      const names = [
        ...source.matchAll(/material-symbols-outlined[^>]*>\s*([a-z0-9_]+)\s*</g),
        ...source.matchAll(/\bicon(?:=|: )["']([a-z0-9_]+)["']/g),
      ]
      for (const [, name] of names) {
        seen += 1
        if (!NAMES.has(name)) missing.add(`${file}: ${name}`)
      }
    }
    expect(seen).toBeGreaterThan(300)
    expect([...missing]).toEqual([])
  })
})
