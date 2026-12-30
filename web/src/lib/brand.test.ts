import { describe, expect, it } from 'bun:test'
import { readdirSync, readFileSync } from 'node:fs'
import { join } from 'node:path'
import { BRAND, updateCommand } from './brand'

const WEB = join(import.meta.dirname, '..', '..')

/** Old names nobody sees: stored keys and what an import still accepts. */
const COMPATIBILITY = [
  /['"]9router[_.:-][\w.:-]*['"]/g, // browser storage keys and message names
  /'9router'|,\.9router,/g, // an older Pi config block, the old share file suffix
  /'9router:\/\/'/g, // the old share link scheme
  /decolua\/9router/g,
]

function withoutComments(source: string): string {
  return source
    .replace(/<!--[\s\S]*?-->/g, '')
    .replace(/\/\*[\s\S]*?\*\//g, '')
    .replace(/(^|\s)\/\/.*$/gm, '$1')
}

describe('product name', () => {
  it('is Busbar in everything the dashboard shows', () => {
    const sources = readdirSync(join(WEB, 'src'), { recursive: true, encoding: 'utf8' })
      .filter((file) => /\.(svelte|ts)$/.test(file) && !/test\.ts$/.test(file) && file !== join('lib', 'brand.ts'))
      .map((file) => join('src', file))
    expect(sources.length).toBeGreaterThan(200)

    const pages = ['index.html', 'public/sw.js', 'public/manifest.json', 'public/manifest.webmanifest']
    const hits = [...sources, ...pages].flatMap((file) =>
      COMPATIBILITY.reduce((text, name) => text.replace(name, ''), withoutComments(readFileSync(join(WEB, file), 'utf8')))
        .split('\n')
        .filter((line) => /9.?router/i.test(line) && !/Import from 9Router/.test(line))
        .map((line) => `${file}: ${line.trim()}`),
    )
    expect(hits).toEqual([])
    expect(JSON.stringify(BRAND)).not.toMatch(/9router/i)
  })
})

describe('update command', () => {
  it('names the npm tag that holds the newest version of this kind', () => {
    expect(updateCommand('2.0.0')).toBe('npm install -g busbar-ai@latest && busbar restart')
    expect(updateCommand('2.0.0+build-1')).toContain('@latest')
    expect(updateCommand('2.1.0-beta.1')).toBe('npm install -g busbar-ai@beta && busbar restart')
  })
})
