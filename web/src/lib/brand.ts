/**
 * The product name to show where the operator has not set their own. The server
 * rewrites this meta tag when it runs as Busbar.
 */
export const DEFAULT_BRAND =
  (typeof document !== 'undefined' &&
    document.querySelector('meta[name="application-name"]')?.getAttribute('content')) ||
  '9router-go'
