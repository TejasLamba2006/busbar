<script lang="ts">
  import { fmtTokens } from '../../lib/compactNumber'
  import { costIn } from '../../lib/currency.svelte'
  import { type StatsData } from './types'

  let { stats = {}, live = false }: { stats?: StatsData; live?: boolean } = $props()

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

  /** The exact count under a shortened one, which stands still for thousands of tokens. */
  const exact = (n?: number) => (n ?? 0).toLocaleString()

  const cells = $derived<{ label: string; value: string; note?: string; tone?: string }[]>([
    { label: 'Requests', value: exact(stats.totalRequests), note: live ? 'Updates every 5 seconds' : undefined },
    {
      label: 'Success rate',
      // A failure must not round away into 100%.
      value: stats.successRate == null ? '—' : `${Math.min(stats.successRate, stats.totalErrors ? 99.9 : 100).toFixed(1)}%`,
      note: successNote(stats),
      tone: rateColor(stats.successRate),
    },
    { label: 'Input tokens', value: fmtTokens(stats.totalPromptTokens), note: exact(stats.totalPromptTokens) },
    { label: 'Cached tokens', value: fmtTokens(stats.totalCachedTokens), note: exact(stats.totalCachedTokens) },
    { label: 'Output tokens', value: fmtTokens(stats.totalCompletionTokens), note: exact(stats.totalCompletionTokens) },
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
        {#if cell.note}<span class="truncate text-2xs tabular-nums text-text-muted" title={cell.note}>{cell.note}</span>{/if}
      {/if}
    </div>
  {/each}
</div>
