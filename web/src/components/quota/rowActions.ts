import type { ProviderConnection } from '../../api/client'
import type { NormalizedQuota } from './types'

export interface RowActions {
  refresh: (conn: ProviderConnection) => void
  edit: (conn: ProviderConnection) => void
  remove: (conn: ProviderConnection) => void
  setActive: (id: string, active: boolean) => void
  schedule: (conn: ProviderConnection) => void
  redeem: (kind: 'codex' | 'glm' | 'zcode', conn: ProviderConnection) => void
  hide: (provider: string, row: NormalizedQuota) => void
  show: (provider: string, row: NormalizedQuota) => void
  move: (provider: string, delta: -1 | 1) => void
}
