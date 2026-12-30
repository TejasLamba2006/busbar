import type { APIKey } from '../api/types'

/** The key an example request uses: one without model or endpoint limits, else any active one. */
export function exampleKey(keys: APIKey[]): string {
  const active = keys.filter((k) => k.isActive !== 0 && k.key)
  const open = active.find((k) => !k.access?.restricted && !k.allowedEndpoints?.length)
  return (open ?? active[0])?.key ?? ''
}
