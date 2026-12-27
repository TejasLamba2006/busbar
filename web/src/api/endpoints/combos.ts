import type { Combo, ComboRulesPreview, SmartRule } from '../types'
import { request } from '../runtime'

const combosEndpoints = {
  // Combos
  getCombos: async () => {
    const res = await request<any>('/api/combos')
    return Array.isArray(res) ? res : (res.combos || [])
  },
  createCombo: (payload: { id?: string; name: string; kind?: string; models: string | string[]; strategy?: string; matchRules?: SmartRule[]; customPrompt?: string }) =>
    request<{ success: boolean; id: string }>('/api/combos', {
      method: 'POST',
      body: JSON.stringify(payload),
    }),
  updateCombo: (id: string, payload: Partial<Combo> | any) =>
    request<{ success: boolean }>(`/api/combos/${encodeURIComponent(id)}`, {
      method: 'PUT',
      body: JSON.stringify(payload),
    }),
  deleteCombo: (id: string) =>
    request<{ success: boolean }>(`/api/combos/${encodeURIComponent(id)}`, {
      method: 'DELETE',
    }),
  /** Dry-run a rule list: what it would add, remove and own. Writes nothing. */
  previewComboRules: (id: string, matchRules: SmartRule[]) =>
    request<ComboRulesPreview>(`/api/combos/${encodeURIComponent(id)}/smart/preview`, {
      method: 'POST',
      body: JSON.stringify({ matchRules }),
    }),
  /** Materialise the previewed rules into the combo's membership (merge). */
  loadComboRules: (id: string, matchRules: SmartRule[]) =>
    request<{
      combo: string
      added: string[]
      removed: string[]
      models: string[]
      changed: boolean
    }>(`/api/combos/${encodeURIComponent(id)}/smart/load`, {
      method: 'POST',
      body: JSON.stringify({ matchRules }),
    }),
  /** Apply every combo's rules now, or just the named one. */
  reconcileCombos: (id?: string) =>
    request<{ status: string; reconciled: number; added: string[]; removed: string[] }>(
      id ? `/api/combos/reconcile?id=${encodeURIComponent(id)}` : '/api/combos/reconcile',
      { method: 'POST' },
    ),
  /** Everything the combo editor's sort dropdown knows about each model. */
  getModelMeta: () =>
    request<{
      meta: Record<
        string,
        {
          provider: string
          model: string
          ttftMs: number
          totalMs: number
          samples: number
          contextWindow: number
          kind: string
          vision: boolean
          reasoning: boolean
          audioInput: boolean
        }
      >
    }>('/api/models/meta'),
}

export default combosEndpoints
