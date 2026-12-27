<script lang="ts">
  // Quota of the client's own connections.
  import { api, type ProviderConnection } from '../../api/client'
  import Button from '../../lib/ui/Button.svelte'
  import Card from '../../lib/ui/Card.svelte'
  import { calculatePercentage } from '../quota/format'
  import { parseQuotaData } from '../quota/parse'
  import type { NormalizedQuota } from '../quota/types'
  import { shortName } from './shortName'

  type Row = { quotas: NormalizedQuota[]; note: string }

  let connections = $state<ProviderConnection[]>([])
  let rows = $state<Record<string, Row>>({})
  let loading = $state(true)
  let error = $state('')

  async function quota(c: ProviderConnection, force: boolean) {
    try {
      const data = await api.getConnectionUsage(c.id, force)
      rows[c.id] = { quotas: parseQuotaData(c.provider, data), note: data?.message || '' }
    } catch (err) {
      rows[c.id] = { quotas: [], note: err instanceof Error ? err.message : String(err) }
    }
  }

  async function load(force = false) {
    loading = true
    error = ''
    try {
      const page = await api.getProvidersClientPage('pageSize=500')
      connections = page.connections
      for (const c of connections) await quota(c, force)
    } catch (err) {
      error = err instanceof Error ? err.message : String(err)
    } finally {
      loading = false
    }
  }
  load()

  const left = (q: NormalizedQuota) => Math.round(q.remainingPercentage ?? calculatePercentage(q.used, q.total))
</script>

<div class="flex min-w-0 flex-col gap-4">
  <div class="flex justify-end">
    <Button variant="secondary" size="sm" disabled={loading} onclick={() => load(true)}>Refresh</Button>
  </div>
  {#if error}<p role="alert" class="text-sm text-danger">{error}</p>{/if}
  {#if !loading && !connections.length}
    <p class="text-sm text-text-muted">None of your connections reports a quota.</p>
  {/if}
  {#each connections as c (c.id)}
    <Card title={shortName(c)} subtitle={c.provider}>
      {#if !rows[c.id]}
        <p class="text-sm text-text-muted">Loading...</p>
      {:else}
        {#if rows[c.id].note}<p class="text-xs text-text-muted">{rows[c.id].note}</p>{/if}
        <ul class="flex flex-col gap-3">
          {#each rows[c.id].quotas as q (q.name)}
            <li>
              <div class="flex justify-between gap-3 text-xs"><span class="truncate">{q.name}</span><span>{left(q)}% left</span></div>
              <div class="mt-1 h-2 overflow-hidden rounded-full bg-surface-3" role="progressbar" aria-label={q.name} aria-valuenow={left(q)} aria-valuemin="0" aria-valuemax="100">
                <div class="h-full bg-brand-500" style:width="{left(q)}%"></div>
              </div>
            </li>
          {/each}
        </ul>
      {/if}
    </Card>
  {/each}
</div>
