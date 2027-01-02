// Probe verdicts for one provider's models, and the bounded sweep that fills them.

import { api } from '../../api/client'
import {
  formatCheckAllSummary,
  parseModelTestVerdict,
  type ModelTestStatus,
} from './modelCheckAll'

export class ModelTests {
  statuses = $state<Record<string, ModelTestStatus>>({})
  errors = $state<Record<string, string | null>>({})
  /** Round trip in ms. Absent means never measured, which the latency sort puts last. */
  latency = $state<Record<string, number | undefined>>({})
  /** When each verdict landed, so a newer real failure can mark it stale. */
  at = $state<Record<string, number>>({})
  banner = $state<string | null>(null)
  progress = $state<{ done: number; total: number } | null>(null)
  /** Set when the panel is torn down: queued probes must not spend more quota. */
  stopped = false

  set(id: string, status: ModelTestStatus, error: string | null, latencyMs?: number) {
    this.statuses[id] = status
    this.errors[id] = error
    this.latency[id] = latencyMs
    this.at[id] = Date.now()
  }

  async probe(alias: string, id: string, kind?: string, silent = false) {
    this.statuses[id] = 'testing'
    this.errors[id] = null
    if (!silent) this.banner = null
    const model = `${alias}/${id}`
    try {
      const res = await (kind ? api.testModel(model, kind) : api.testModel(model))
      const verdict = parseModelTestVerdict(res)
      this.set(id, verdict.status, verdict.error, res.latencyMs)
      if (!silent && verdict.error) this.banner = `${id}: ${verdict.error}`
    } catch (err) {
      const msg = err instanceof Error ? err.message : 'Model test failed'
      this.set(id, 'error', msg)
      if (!silent) this.banner = `${id}: ${msg}`
    }
  }

  /** Each probe is a real request that spends quota, so at most `concurrency` run at once. */
  async sweep(alias: string, items: Array<{ id: string; kind?: string }>, concurrency: number) {
    if (this.progress || items.length === 0) return
    this.progress = { done: 0, total: items.length }
    let cursor = 0
    const workers = Array.from({ length: Math.min(concurrency, items.length) }, async () => {
      while (cursor < items.length && !this.stopped) {
        const item = items[cursor++]
        await this.probe(alias, item.id, item.kind, true)
        if (this.progress) this.progress.done++
      }
    })
    await Promise.allSettled(workers)
    this.progress = null
    this.banner = formatCheckAllSummary(this.statuses).message
  }
}
