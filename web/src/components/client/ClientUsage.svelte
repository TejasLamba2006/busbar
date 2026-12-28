<script lang="ts">
  // Usage of the client's own key: the same cards, chart and breakdown the owner sees, without
  // the live map, recent requests and payloads, which the server keeps to the owner.
  import { api } from '../../api/client'
  import { costIn } from '../../lib/currency.svelte'
  import Card from '../../lib/ui/Card.svelte'
  import Button from '../../lib/ui/Button.svelte'
  import PeriodSelect from '../analytics/PeriodSelect.svelte'
  import SummaryKpiCards from '../analytics/SummaryKpiCards.svelte'
  import UsageBreakdownTable from '../analytics/UsageBreakdownTable.svelte'
  import UsageChart from '../analytics/UsageChart.svelte'
  import { formatLocalTimestamp, type Period, type RequestDetailItem, type StatsData } from '../analytics/types'

  const PAGE = 20

  let period = $state<Period>('today')
  let stats = $state<StatsData>({})
  let details = $state<RequestDetailItem[]>([])
  let total = $state(0)
  let offset = $state(0)
  let error = $state('')

  $effect(() => {
    const wanted = period
    const from = offset
    Promise.all([api.getUsageStats(wanted), api.getRequestDetails(PAGE, from, wanted)]).then(
      ([next, page]) => {
        stats = next
        details = page.details
        total = page.total
        error = ''
      },
      (err) => (error = err instanceof Error ? err.message : String(err)),
    )
  })
</script>

<div class="flex min-w-0 flex-col gap-4">
  <div class="flex justify-end">
    <PeriodSelect
      value={period}
      onChange={(next) => {
        period = next
        offset = 0
      }}
    />
  </div>
  {#if error}<p role="alert" class="text-sm text-danger">{error}</p>{/if}
  <SummaryKpiCards {stats} />
  <Card title="Usage trend"><UsageChart {period} /></Card>
  <UsageBreakdownTable {stats} />
  <Card title="Requests">
    {#if !details.length}
      <p class="text-sm text-text-muted">No requests in this period.</p>
    {:else}
      <div class="overflow-x-auto">
        <table class="w-full text-left text-xs">
          <thead class="text-text-muted">
            <tr><th class="py-2 pr-3">Time</th><th class="pr-3">Model</th><th class="pr-3">Status</th><th class="pr-3">Cost</th></tr>
          </thead>
          <tbody class="divide-y divide-border-subtle">
            {#each details as d (d.id)}
              <tr>
                <td class="py-2 pr-3 whitespace-nowrap">{formatLocalTimestamp(d.timestamp)}</td>
                <td class="pr-3 font-code">{d.model}</td>
                <td class="pr-3">{d.status}</td>
                <td class="pr-3">{costIn(d.cost || 0)}</td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
      <div class="mt-3 flex items-center gap-3 text-xs text-text-muted">
        <Button variant="secondary" size="sm" disabled={offset === 0} onclick={() => (offset -= PAGE)}>Previous</Button>
        <span>{offset + 1} to {Math.min(offset + PAGE, total)} of {total}</span>
        <Button variant="secondary" size="sm" disabled={offset + PAGE >= total} onclick={() => (offset += PAGE)}>Next</Button>
      </div>
    {/if}
  </Card>
</div>
