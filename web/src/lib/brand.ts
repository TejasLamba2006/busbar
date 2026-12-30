const repository = 'TejasLamba2006/busbar'
const repositoryUrl = `https://github.com/${repository}`

/** The product's name, commands, paths and links. */
export const BRAND = {
  name: 'Busbar',
  /** The lower-case name: provider key, download file names, placeholder keys. */
  slug: 'busbar',
  repository,
  repositoryUrl,
  releasesUrl: `${repositoryUrl}/releases`,
  changelogUrl: `${repositoryUrl}/blob/rust-rewrite/CHANGELOG.md`,
  changelogRawUrl: `https://raw.githubusercontent.com/${repository}/rust-rewrite/CHANGELOG.md`,
  databasePath: '~/.busbar/db/data.sqlite (Windows: %APPDATA%\\busbar\\db\\data.sqlite)',
  port: 20128,
}

/** What to run in a terminal to get from `current` to the newest version. A beta follows the npm tag `beta`; for a stable version that tag may name an older beta. */
export function updateCommand(current: string): string {
  const tag = current.split('+')[0].includes('-') ? 'beta' : 'latest'
  return `npm install -g busbar-ai@${tag} && busbar restart`
}

/** The projects Busbar is built on, credited in the support dialog. */
export const CREDITS = [
  { name: '9router', url: 'https://github.com/decolua/9router' },
  { name: '9router-go', url: 'https://github.com/luqman-v1/9router-go' },
]
