/**
 * The product name to show where the operator has not set their own. The server
 * rewrites this meta tag when it runs as Busbar.
 */
export const DEFAULT_BRAND =
  (typeof document !== 'undefined' &&
    document.querySelector('meta[name="application-name"]')?.getAttribute('content')) ||
  '9router-go'

export const IS_BUSBAR = DEFAULT_BRAND === 'Busbar'

/** The project Busbar is built on, credited where Busbar mode shows its own links. */
export const UPSTREAM = {
  name: '9router-go',
  repository: 'luqman-v1/9router-go',
  url: 'https://github.com/luqman-v1/9router-go',
}

const repository = IS_BUSBAR ? 'TejasLamba2006/busbar' : 'luqman-v1/9router-go'
const repositoryUrl = `https://github.com/${repository}`
const dataDir = IS_BUSBAR ? '~/.busbar' : '~/.9router'

/** Every name, command, path and link that differs between Busbar and 9router-go. */
export const BRAND = {
  name: DEFAULT_BRAND,
  /** The name in running text where 9router-go says "9Router". */
  appName: IS_BUSBAR ? 'Busbar' : '9Router',
  /** The lower-case name in running text and download file names. */
  slug: IS_BUSBAR ? 'busbar' : '9router',
  cli: IS_BUSBAR ? 'busbar' : '9router-go',
  repository,
  repositoryUrl,
  releasesUrl: `${repositoryUrl}/releases`,
  changelogUrl: `${repositoryUrl}/blob/main/CHANGELOG.md`,
  changelogRawUrl: `https://raw.githubusercontent.com/${repository}/main/CHANGELOG.md`,
  dataDir,
  databasePath: IS_BUSBAR
    ? `${dataDir}/db/data.sqlite (Windows: %APPDATA%\\busbar\\db\\data.sqlite)`
    : `${dataDir}/db/data.sqlite`,
  port: IS_BUSBAR ? 20128 : 20130,
  updateCommand: IS_BUSBAR ? 'npm install -g busbar-ai@beta && busbar restart' : '9router-go update',
  // The group invite rotates, so this is the redirect page. Busbar has no group.
  telegramUrl: IS_BUSBAR ? null : 'https://luqman-v1.github.io/9router-go/tg',
}
