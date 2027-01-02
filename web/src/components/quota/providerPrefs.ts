// Per-browser reading preferences of the tracker: provider order, closed
// groups and the sort choice.
import { PROVIDER_ORDER_STORAGE_KEY, QUOTA_SORT_OPTIONS } from './types'

const COLLAPSED_KEY = 'quotaCollapsedProviders'
const SORT_KEY = 'quotaSortMode'

function readList(key: string): string[] {
  try {
    const parsed: unknown = JSON.parse(window.localStorage.getItem(key) ?? '[]')
    return Array.isArray(parsed) ? parsed.filter((id): id is string => typeof id === 'string') : []
  } catch {
    return []
  }
}

function write(key: string, value: string): void {
  try {
    window.localStorage.setItem(key, value)
  } catch {
    // Private mode or a full quota: the choice still holds for this visit.
  }
}

export const readProviderOrder = () => readList(PROVIDER_ORDER_STORAGE_KEY)
export const saveProviderOrder = (order: string[]) => write(PROVIDER_ORDER_STORAGE_KEY, JSON.stringify(order))
export const readCollapsed = (): Record<string, boolean> =>
  Object.fromEntries(readList(COLLAPSED_KEY).map((id) => [id, true]))
export const saveCollapsed = (collapsed: Record<string, boolean>) =>
  write(COLLAPSED_KEY, JSON.stringify(Object.keys(collapsed).filter((id) => collapsed[id])))

/** A saved provider order keeps winning until the operator picks another sort. */
export function readSortMode(): string {
  let stored: string | null = null
  try {
    stored = window.localStorage.getItem(SORT_KEY)
  } catch {
    // Same as nothing saved.
  }
  if (QUOTA_SORT_OPTIONS.some((option) => option.value === stored)) return stored!
  return readProviderOrder().length ? 'mine' : 'least'
}
export const saveSortMode = (mode: string) => write(SORT_KEY, mode)
