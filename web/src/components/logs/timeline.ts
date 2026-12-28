import type { TimelineRow } from './types'

export const MAX_ROWS = 2000

const STEPS = [1e3, 2e3, 5e3, 1e4, 15e3, 3e4, 6e4, 12e4, 3e5, 6e5, 9e5, 18e5, 36e5, 72e5]

/** Greedy lane packing, earliest first. `minMs` pads short bars so neighbours do not touch. */
export function allocateLanes(rows: TimelineRow[], minMs = 1000) {
  const laneEnds: number[] = []
  const lanes = new Map<string, number>()
  for (const row of [...rows].sort((a, b) => a.ts - b.ts)) {
    let lane = laneEnds.findIndex((end) => end <= row.ts)
    if (lane < 0) lane = laneEnds.length
    laneEnds[lane] = row.ts + Math.max(row.durationMs, minMs)
    lanes.set(row.id, lane)
  }
  return { lanes, laneCount: laneEnds.length }
}

/** Merges by id (incoming wins) and keeps the newest `cap` by start time. */
export function mergeRows(existing: TimelineRow[], incoming: TimelineRow[], cap = MAX_ROWS): TimelineRow[] {
  const byId = new Map(existing.map((row) => [row.id, row]))
  for (const row of incoming) byId.set(row.id, row)
  const all = [...byId.values()]
  return all.length > cap ? all.sort((a, b) => b.ts - a.ts).slice(0, cap) : all
}

export function visibleRows(rows: TimelineRow[], start: number, end: number): TimelineRow[] {
  return rows.filter((row) => row.ts <= end && row.ts + row.durationMs >= start)
}

/** Tick times aligned to a round step, about `target` across the span. */
export function axisTicks(start: number, end: number, target = 6) {
  const span = end - start
  if (!(span > 0)) return { step: STEPS[0], ticks: [] as number[] }
  const step = STEPS.find((s) => s >= span / target) ?? STEPS[STEPS.length - 1]
  const ticks: number[] = []
  for (let t = Math.ceil(start / step) * step; t <= end; t += step) ticks.push(t)
  return { step, ticks }
}

export function formatTick(ts: number, step: number): string {
  const date = new Date(ts)
  const pad = (n: number) => String(n).padStart(2, '0')
  const hm = `${pad(date.getHours())}:${pad(date.getMinutes())}`
  return step < 6e4 ? `${hm}:${pad(date.getSeconds())}` : hm
}

/**
 * The finished rows plus the running ones as of `now`. A running bar grows with the clock and
 * is gone once the server stops listing it, so it never shows next to its finished row.
 */
export function withRunning(finished: TimelineRow[], running: TimelineRow[], now: number): TimelineRow[] {
  if (!running.length) return finished
  return [...finished, ...running.map((row) => ({ ...row, durationMs: Math.max(0, now - row.ts) }))]
}
