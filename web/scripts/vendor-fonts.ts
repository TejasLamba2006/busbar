/**
 * Copies the dashboard's text fonts from their packages into `src/assets/fonts`,
 * so the gateway serves them itself: a blocked font CDN held the first paint
 * for 21 s. The output is committed. Run it after a dependency bump:
 *
 *   bun run vendor:fonts
 *
 * The icon font is drawn for this dashboard; `scripts/icon-font.py` builds it.
 */

import { copyFileSync, mkdirSync } from 'node:fs'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

const webRoot = join(dirname(fileURLToPath(import.meta.url)), '..')
const fontRoot = join(webRoot, 'src', 'assets', 'fonts')

/** Fontsource files copied verbatim into `src/assets/fonts`. */
const VENDORED = [
  {
    from: '@fontsource-variable/archivo/files/archivo-latin-wght-normal.woff2',
    to: 'archivo-latin-wght-normal.woff2',
  },
  {
    from: '@fontsource-variable/archivo/files/archivo-latin-ext-wght-normal.woff2',
    to: 'archivo-latin-ext-wght-normal.woff2',
  },
  {
    from: '@fontsource-variable/archivo/LICENSE',
    to: 'LICENSE-Archivo.txt',
  },
  {
    from: '@fontsource-variable/jetbrains-mono/files/jetbrains-mono-latin-wght-normal.woff2',
    to: 'jetbrains-mono-latin-wght-normal.woff2',
  },
  {
    from: '@fontsource-variable/jetbrains-mono/files/jetbrains-mono-latin-ext-wght-normal.woff2',
    to: 'jetbrains-mono-latin-ext-wght-normal.woff2',
  },
  {
    from: '@fontsource-variable/jetbrains-mono/LICENSE',
    to: 'LICENSE-JetBrainsMono.txt',
  },
]

mkdirSync(fontRoot, { recursive: true })
for (const { from, to } of VENDORED) {
  copyFileSync(join(webRoot, 'node_modules', from), join(fontRoot, to))
  console.log(to)
}
