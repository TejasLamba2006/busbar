import type { Settings } from '../api/types'

/**
 * The stored values to show again after `patch` failed to save. Only keys listed in `defaults`
 * roll back, so typed text stays in its field.
 */
export function settingsRollback(patch: Partial<Settings>, stored: Settings, defaults: Settings): Settings {
  const values: Settings = { ...defaults, ...stored }
  return Object.fromEntries(Object.entries(values).filter(([key]) => key in patch && key in defaults))
}
