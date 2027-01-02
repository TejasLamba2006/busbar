<script lang="ts">
  // The accounts, one line each, under a header row per provider.
  import type { ProviderConnection } from '../../api/client'
  import { moveBeforeInList } from '../../lib/orderList'
  import { providerCatalog } from '../../lib/providers'
  import ProviderArtwork from '../providers/ProviderArtwork.svelte'
  import AccountRow from './AccountRow.svelte'
  import type { AutoPing } from './autoPing.svelte'
  import type { Checkins } from './checkins.svelte'
  import ClaudeCacheTtl from './ClaudeCacheTtl.svelte'
  import { exhaustion, limitRows } from './limits'
  import type { RowActions } from './rowActions'
  import { filterQuotasByVisibility, type ProviderConnectionGroup, type QuotaEntry, type QuotaVisibility } from './types'

  interface Props {
    groups: ProviderConnectionGroup<ProviderConnection>[]
    quotaData: Record<string, QuotaEntry>
    quotaLoading: Record<string, boolean>
    quotaErrors: Record<string, string>
    busyIds: (string | null)[]
    redeeming: boolean
    visibility: QuotaVisibility
    collapsed: Record<string, boolean>
    reorderable: boolean
    autoPing: AutoPing
    checkins: Checkins
    actions: RowActions
    onToggleGroup: (provider: string) => void
    onReorder: (providers: string[]) => void
  }
  let {
    groups, quotaData, quotaLoading, quotaErrors, busyIds, redeeming, visibility, collapsed,
    reorderable, autoPing, checkins, actions, onToggleGroup, onReorder,
  }: Props = $props()

  function providerLabel(id: string): string {
    return providerCatalog().find((p) => p.id === id || p.alias === id)?.name || id
  }
  function columnsOf(group: ProviderConnectionGroup<ProviderConnection>): string[] {
    for (const conn of group.connections) {
      const rows = filterQuotasByVisibility(conn.provider, limitRows(quotaData[conn.id]?.quotas ?? []), visibility)
      if (rows.length) return rows.slice(0, 2).map((row) => row.name)
    }
    return []
  }

  let dragged = $state<string | null>(null)
  function drop(event: DragEvent, provider: string) {
    if (!dragged || dragged === provider) return
    event.preventDefault()
    const rect = (event.currentTarget as HTMLElement).getBoundingClientRect()
    const before = event.clientY < rect.top + rect.height / 2
    onReorder(moveBeforeInList(groups.map((g) => g.provider), dragged, provider, before))
    dragged = null
  }
</script>

<div class="min-w-0 rounded-panel border border-border-subtle bg-surface">
  <!-- Explicit roles keep the table semantics when phones restyle it as blocks. -->
  <!-- svelte-ignore a11y_no_redundant_roles, a11y_no_noninteractive_element_interactions -->
  <table class="w-full table-fixed border-collapse max-sm:block" role="table" aria-label="Account quotas">
    <colgroup class="max-sm:hidden">
      <col class="w-[34%]" />
      <col />
      <col />
      <col class="w-28" />
    </colgroup>
    {#each groups as group, index (group.provider)}
      {@const columns = columnsOf(group)}
      {@const name = providerLabel(group.provider)}
      {@const spent = group.connections.filter(
        (c) => c.testStatus === 'quota_exhausted' || exhaustion(limitRows(quotaData[c.id]?.quotas ?? [])),
      ).length}
      <tbody data-provider={group.provider} class="max-sm:block" role="rowgroup">
        <tr
          role="row"
          class="bg-surface-2 max-sm:block {index ? 'border-t border-border-subtle' : ''}"
          ondragover={(event) => dragged && event.preventDefault()}
          ondrop={(event) => drop(event, group.provider)}
        >
          <th scope="col" role="columnheader" class="px-3 py-1 text-left max-sm:block">
            <div class="flex min-w-0 items-center gap-1">
              {#if reorderable}
                <span
                  class="material-symbols-outlined cursor-grab text-[15px] text-text-subtle max-sm:hidden"
                  title="Drag to reorder"
                  aria-hidden="true"
                  draggable="true"
                  ondragstart={(event) => {
                    dragged = group.provider
                    event.dataTransfer?.setData('text/plain', group.provider)
                  }}
                  ondragend={() => (dragged = null)}>drag_indicator</span
                >
              {/if}
              <button
                type="button"
                class="flex min-h-10 min-w-0 flex-1 items-center gap-2 text-left sm:min-h-8"
                aria-expanded={!collapsed[group.provider]}
                onclick={() => onToggleGroup(group.provider)}
              >
                <span class="material-symbols-outlined text-lg text-text-muted {collapsed[group.provider] ? '' : 'rotate-90'}" aria-hidden="true">chevron_right</span>
                <ProviderArtwork id={group.provider} class="h-5 w-5 rounded" />
                <span class="truncate text-sm font-semibold text-text-main" title={name}>{name}</span>
                <span class="text-2xs font-medium text-text-muted">{group.connections.length}</span>
                {#if spent && collapsed[group.provider]}
                  <span class="text-2xs font-medium text-danger">{spent} exhausted</span>
                {/if}
              </button>
            </div>
          </th>
          {#each [0, 1] as i (i)}
            <th scope="col" role="columnheader" class="truncate px-3 text-left text-2xs font-medium text-text-muted max-sm:hidden" title={columns[i]}>
              {collapsed[group.provider] ? '' : (columns[i] ?? '')}
            </th>
          {/each}
          <th scope="col" role="columnheader" class="max-sm:hidden"><span class="sr-only">Actions</span></th>
        </tr>
        {#if group.provider === 'claude' && !collapsed[group.provider]}
          <tr role="row" class="max-sm:block">
            <td role="cell" colspan="4" class="p-2 max-sm:block"><ClaudeCacheTtl /></td>
          </tr>
        {/if}
      </tbody>
      {#if !collapsed[group.provider]}
        {#each group.connections as conn (conn.id)}
          <AccountRow
            {conn}
            quota={quotaData[conn.id]}
            loading={quotaLoading[conn.id] === true}
            error={quotaErrors[conn.id] ?? ''}
            busy={busyIds.includes(conn.id)}
            {redeeming}
            {visibility}
            {columns}
            move={reorderable ? { up: index > 0, down: index < groups.length - 1 } : null}
            {autoPing}
            {checkins}
            {actions}
          />
        {/each}
      {/if}
    {/each}
  </table>
</div>
