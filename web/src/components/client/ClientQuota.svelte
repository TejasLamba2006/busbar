<script lang="ts">
  // Quota of the client's own connections.
  import { api, type ProviderConnection } from '../../api/client'
  import Button from '../../lib/ui/Button.svelte'
  import Card from '../../lib/ui/Card.svelte'
  import LimitCell from '../quota/LimitCell.svelte'
  import { limitRows } from '../quota/limits'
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
        {#if !rows[c.id].note && !limitRows(rows[c.id].quotas).length}
          <p class="text-xs text-text-muted">No quota limits tracked.</p>
        {/if}
        <ul class="flex flex-col gap-3">
          {#each limitRows(rows[c.id].quotas) as q (q.name)}
            <li><LimitCell quota={q} showName /></li>
          {/each}
        </ul>
      {/if}
    </Card>
  {/each}
</div>
