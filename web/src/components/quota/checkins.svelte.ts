// Daily credit claims: MiniMax Code check-in and AutoClaw sign-in.
import { api, type ProviderConnection } from '../../api/client'

export interface CheckinState {
  outcome: string
  credit: number
  streak?: number
  message?: string
}

export function checkinKind(conn: ProviderConnection): 'minimax' | 'autoclaw' | null {
  if (conn.authType !== 'oauth') return null
  if (conn.provider === 'minimax-code' || conn.provider === 'minimax-code-global') return 'minimax'
  return conn.provider === 'autoclaw' ? 'autoclaw' : null
}

export function createCheckins() {
  const results = $state<Record<string, CheckinState>>({})
  const busy = $state<Record<string, boolean>>({})

  return {
    result: (id: string): CheckinState | undefined => results[id],
    busy: (id: string) => busy[id] === true,
    // Only MiniMax has a ledger to read on mount. An AutoClaw read there
    // disturbed the quota fetch cycle, so its outcome comes from the claim alone.
    async load(): Promise<void> {
      try {
        const res = await api.getMiniMaxCheckins()
        Object.assign(results, res.checkins || {})
      } catch {
        // The ledger is best-effort; a missing file just means no outcome yet.
      }
    },
    async claim(conn: ProviderConnection): Promise<void> {
      if (busy[conn.id]) return
      busy[conn.id] = true
      try {
        results[conn.id] =
          checkinKind(conn) === 'autoclaw'
            ? await api.autoClawCheckinNow(conn.id)
            : await api.miniMaxCheckinNow(conn.id)
      } catch (err) {
        results[conn.id] = { outcome: 'failed', credit: 0, message: err instanceof Error ? err.message : String(err) }
      } finally {
        busy[conn.id] = false
      }
    },
  }
}

export type Checkins = ReturnType<typeof createCheckins>
