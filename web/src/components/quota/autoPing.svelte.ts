// Auto-ping settings for the accounts that support it.
import { api, type ProviderConnection } from '../../api/client'
import type { AutoPingSaveResult, AutoPingSchedule } from './pingschedule'

/**
 * The shape one provider's auto-ping settings key holds on the server.
 * `connections` says which accounts opt into the reactive ping, `schedules`
 * says when each account is pinged. Every write carries both halves, so
 * changing one never deletes the other.
 */
interface AutoPingSettings {
  connections?: Record<string, boolean>
  schedules?: Record<string, unknown>
}

const KEYS: Record<string, string> = {
  claude: 'claudeAutoPing',
  codex: 'codexAutoPing',
  'commandcode-goat': 'commandcode-goatAutoPing',
}

export function createAutoPing() {
  let settings = $state<Record<string, Required<AutoPingSettings>>>({})
  const of = (provider: string) => settings[provider] ?? { connections: {}, schedules: {} }

  async function write(provider: string, next: Required<AutoPingSettings>): Promise<void> {
    const key = KEYS[provider]
    if (!key) return
    settings[provider] = next
    try {
      await api.updateSettings({ [key]: next })
    } catch (err) {
      console.error('Failed to update autoPing:', err)
    }
  }

  return {
    hydrate(raw: Record<string, unknown>): void {
      for (const [provider, key] of Object.entries(KEYS)) {
        const config = raw?.[key] as AutoPingSettings | undefined
        settings[provider] = { connections: config?.connections || {}, schedules: config?.schedules || {} }
      }
    },
    isOn: (conn: ProviderConnection) => of(conn.provider).connections[conn.id] === true,
    schedule: (conn: ProviderConnection) =>
      (of(conn.provider).schedules[conn.id] as AutoPingSchedule | undefined) ?? null,
    toggle(conn: ProviderConnection): Promise<void> {
      const { connections, schedules } = of(conn.provider)
      return write(conn.provider, {
        connections: { ...connections, [conn.id]: connections[conn.id] !== true },
        schedules,
      })
    },
    save(conn: ProviderConnection, result: AutoPingSaveResult): Promise<void> {
      const { connections, schedules } = of(conn.provider)
      return write(conn.provider, {
        connections: { ...connections, [conn.id]: result.reactive },
        schedules: { ...schedules, [conn.id]: result.schedule },
      })
    },
  }
}

export type AutoPing = ReturnType<typeof createAutoPing>
