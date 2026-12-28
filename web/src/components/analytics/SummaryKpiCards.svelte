<script lang="ts">
  import { fmtTokens } from '../../lib/compactNumber'
  import { costIn } from '../../lib/currency.svelte'
  import { type StatsData } from './types'

  let { stats = {} }: { stats?: StatsData } = $props()

  /** Nothing has been read yet: a zero here would claim there was no traffic. */
  const loading = $derived(stats.totalRequests === undefined)

  function rateColor(rate?: number | null): string {
    if (rate == null) return 'text-text-muted'
    if (rate >= 95) return 'text-success'
    if (rate >= 80) return 'text-warning'
    return 'text-danger'
  }

  function successNote(s: StatsData): string {
    const total = s.totalRequests ?? 0
    if (total === 0) return 'No requests recorded'
    return `${(total - (s.totalErrors ?? 0)).toLocaleString()} of ${total.toLocaleString()} succeeded`
  }

  const cells = $derived<{ label: string; value: string; note?: string; tone?: string }[]>([
    { label: 'Requests', value: fmtTokens(stats.totalRequests) },
    {
      label: 'Success rate',
      value: stats.successRate == null ? '—' : `${stats.successRate.toFixed(1)}%`,
      note: successNote(stats),
      tone: rateColor(stats.successRate),
    },
    { label: 'Input tokens', value: fmtTokens(stats.totalPromptTokens) },
    { label: 'Cached tokens', value: fmtTokens(stats.totalCachedTokens) },
    { label: 'Output tokens', value: fmtTokens(stats.totalCompletionTokens) },
    { label: 'Estimated cost', value: `~${costIn(stats.totalCost ?? 0)}`, note: 'From list prices' },
  ])
</script>

<div class="grid min-w-0 grid-cols-2 gap-px md:grid-cols-3 lg:grid-cols-6" aria-busy={loading}>
  {#each cells as cell (cell.label)}
    <div class="flex min-w-0 flex-col gap-1 bg-surface px-4 py-3 outline outline-border-subtle">
      <span class="text-xs text-text-muted">{cell.label}</span>
      {#if loading}
        <span class="text-2xl font-semibold text-text-subtle">…</span>
      {:else}
        <span
          class="truncate text-2xl font-semibold tabular-nums {cell.tone ?? 'text-text-main'}"
          title={cell.value}>{cell.value}</span
        >
        {#if cell.note}<span class="truncate text-2xs text-text-muted">{cell.note}</span>{/if}
      {/if}
    </div>
  {/each}
</div>
