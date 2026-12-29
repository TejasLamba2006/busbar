<script lang="ts">
  import Card from '../../lib/ui/Card.svelte'
  import Skeleton from '../Skeleton.svelte'
  import ProviderArtwork from '../providers/ProviderArtwork.svelte'
  import { api, normalizeLastError, type UsageByAPIKeyItem } from '../../api/client'
  import { fmtTokens } from '../../lib/compactNumber'
  import { costIn } from '../../lib/currency.svelte'
  import { emailPrivacy, formatEmailLabel } from '../../lib/privacy'
  import { fmt, providerDisplayName, timeAgo, TABLE_OPTIONS, type StatsData, type TableView } from './types'
  import { openRows, searchNodes, sortNodes, usageCsv, usageTree, type UsageSortKey } from './usageTree'

  interface Props {
    stats?: StatsData
    /** Custom provider nodes, so a synthetic id renders as its configured name. */
    providerNodes?: { id: string; name?: string }[]
    /** The window to read the caller keys of; without it there is no API key view. */
    period?: string
  }

  let { stats = {}, providerNodes = [], period }: Props = $props()

  const STORAGE_KEY = 'usageBreakdown'
  const REFRESH_MS = 30_000
  const PAGE = 100
  const COLUMNS: { key: UsageSortKey; label: string; hide?: string }[] = [
    { key: 'requests', label: 'Requests' },
    { key: 'promptTokens', label: 'Input', hide: 'hidden md:table-cell' },
    { key: 'completionTokens', label: 'Output', hide: 'hidden md:table-cell' },
    { key: 'cachedTokens', label: 'Cached', hide: 'hidden lg:table-cell' },
    { key: 'cost', label: 'Cost' },
    { key: 'avgTps', label: 'Speed', hide: 'hidden lg:table-cell' },
    { key: 'lastUsed', label: 'Last used', hide: 'hidden sm:table-cell' },
  ]
  const NAME_HEADER: Record<TableView, string> = {
    apiKey: 'API key',
    provider: 'Provider',
    model: 'Model',
    account: 'Account',
    endpoint: 'Endpoint',
  }

  const views = $derived(TABLE_OPTIONS.filter((option) => option.value !== 'apiKey' || period))

  function stored(): { view?: unknown; sort?: unknown; dir?: unknown } {
    try {
      return JSON.parse(localStorage.getItem(STORAGE_KEY) ?? '{}') ?? {}
    } catch {
      return {}
    }
  }
  const saved = stored()
  // svelte-ignore state_referenced_locally
  let view = $state<TableView>(views.find((option) => option.value === saved.view)?.value ?? views[0].value)
  let sort = $state<UsageSortKey>(COLUMNS.find((column) => column.key === saved.sort)?.key ?? 'cost')
  let dir = $state<1 | -1>(saved.dir === 1 ? 1 : -1)
  $effect(() => localStorage.setItem(STORAGE_KEY, JSON.stringify({ view, sort, dir })))

  let search = $state('')
  let limit = $state(PAGE)
  let opened = $state<Record<string, boolean>>({})

  let keys = $state.raw<UsageByAPIKeyItem[]>([])
  let keysPeriod = $state<string>()
  let keysError = $state('')
  let retries = $state(0)
  $effect(() => {
    if (view !== 'apiKey' || !period) return
    void retries
    const wanted = period
    let cancelled = false
    const read = () =>
      api.getUsageByAPIKey(wanted).then(
        (res) => {
          if (cancelled) return
          keys = res.keys
          keysPeriod = wanted
          keysError = ''
        },
        (err) => {
          if (!cancelled) keysError = normalizeLastError(err) || 'The server did not answer.'
        }
      )
    void read()
    const timer = setInterval(() => !document.hidden && void read(), REFRESH_MS)
    return () => {
      cancelled = true
      clearInterval(timer)
    }
  })

  const nodeIds = $derived(new Map(providerNodes.map((node) => [node.name, node.id])))
  const names = $derived({
    providerId: (provider: string) => nodeIds.get(provider) ?? provider,
    providerName: (provider: string) => providerDisplayName(provider, providerNodes),
    account: (name: string) => formatEmailLabel(name, $emailPrivacy),
  })
  const loading = $derived(view === 'apiKey' ? keysPeriod !== period && !keysError : stats.totalRequests === undefined)
  const tree = $derived(sortNodes(usageTree(view, stats, keys, names), sort, dir))
  const found = $derived(searchNodes(tree, search))
  const searching = $derived(search.trim() !== '')
  const rows = $derived(openRows(found.slice(0, limit), (id) => opened[id] ?? searching))
  const total = $derived(tree.reduce((sum, node) => sum + node.cost, 0))
  const totalTokens = $derived(tree.reduce((sum, node) => sum + node.promptTokens + node.completionTokens, 0))
  const expandable = $derived(found.some((node) => node.children.length > 0))
  const anyOpen = $derived(found.some((node) => opened[node.id]))

  /** Share of everything in the table: by cost, or by tokens when nothing was charged. */
  function share(node: { cost: number; promptTokens: number; completionTokens: number }): number {
    if (total > 0) return (node.cost / total) * 100
    return totalTokens > 0 ? ((node.promptTokens + node.completionTokens) / totalTokens) * 100 : 0
  }

  function sortBy(key: UsageSortKey) {
    if (sort === key) dir = dir === 1 ? -1 : 1
    else {
      sort = key
      dir = key === 'label' ? 1 : -1
    }
  }

  function exportCsv() {
    const url = URL.createObjectURL(new Blob([usageCsv(found)], { type: 'text/csv' }))
    const link = document.createElement('a')
    link.href = url
    link.download = `usage-by-${view}${period ? `-${period}` : ''}.csv`
    link.click()
    URL.revokeObjectURL(url)
  }

  const ariaSort = (key: UsageSortKey) => (sort === key ? (dir === 1 ? 'ascending' : 'descending') : 'none')
  const TOOL =
    'inline-flex h-10 items-center gap-1.5 rounded-control border border-border px-3 text-xs font-medium text-text-main hover:bg-surface-2 disabled:opacity-50 sm:h-8'
</script>

{#snippet sortButton(key: UsageSortKey, label: string, right: boolean)}
  <button
    type="button"
    onclick={() => sortBy(key)}
    class="inline-flex items-center gap-1 whitespace-nowrap font-semibold hover:text-text-main {sort === key ? 'text-text-main' : 'text-text-muted'} {right ? 'justify-end' : ''}"
  >
    {#if right && sort === key}<span aria-hidden="true">{dir === 1 ? '↑' : '↓'}</span>{/if}
    {label}
    {#if !right && sort === key}<span aria-hidden="true">{dir === 1 ? '↑' : '↓'}</span>{/if}
  </button>
{/snippet}

<Card padding="none" class="overflow-hidden border border-border">
  <div class="flex flex-col gap-3 border-b border-border bg-surface-2 px-4 py-3">
    <div class="flex flex-wrap items-center justify-between gap-2">
      <h2 class="font-headline text-sm font-bold text-text-main">Usage breakdown</h2>
      <div class="flex max-w-full overflow-x-auto rounded-control border border-border bg-surface p-0.5" role="group" aria-label="Group usage by">
        {#each views as option (option.value)}
          <button
            type="button"
            aria-pressed={view === option.value}
            onclick={() => {
              view = option.value
              limit = PAGE
            }}
            class="h-9 shrink-0 rounded-md px-3 text-xs font-semibold sm:h-7 {view === option.value ? 'bg-strip text-on-strip' : 'text-text-muted hover:text-text-main'}"
          >{option.label}</button>
        {/each}
      </div>
    </div>
    <div class="flex flex-wrap items-center gap-2">
      <input
        type="search"
        bind:value={search}
        placeholder="Filter by name or model"
        aria-label="Filter usage by name or model"
        class="h-10 min-w-0 flex-1 rounded-control border border-field bg-surface px-3 text-xs text-text-main placeholder:text-text-muted sm:h-8 sm:max-w-64"
      />
      {#if expandable}
        <button type="button" class={TOOL} onclick={() => (opened = anyOpen ? {} : Object.fromEntries(found.map((node) => [node.id, true])))}>
          {anyOpen ? 'Close all' : 'Open all'}
        </button>
      {/if}
      <button type="button" class={TOOL} onclick={exportCsv} disabled={found.length === 0}>
        <span class="material-symbols-outlined text-[16px]" aria-hidden="true">download</span>CSV
      </button>
      <span class="ml-auto text-2xs text-text-muted">{fmtTokens(totalTokens)} tokens, {costIn(total)}</span>
    </div>
  </div>

  {#if view === 'apiKey' && keysError}
    <p role="alert" class="px-4 py-3 text-xs text-danger">
      Usage per API key could not be loaded. {keysError}
      <button type="button" class="underline" onclick={() => retries++}>Retry</button>
    </p>
  {/if}
  {#if loading}
    <div class="p-4"><Skeleton variant="table" /></div>
  {:else if rows.length === 0}
    {#if searching}
      <p class="p-8 text-center text-sm text-text-muted">Nothing here matches "{search.trim()}".</p>
    {:else if !(view === 'apiKey' && keysError)}
      <p class="p-8 text-center text-sm text-text-muted">No usage recorded for this period.</p>
    {/if}
  {:else}
    <div class="overflow-x-auto">
      <table class="w-full border-collapse text-left text-xs">
        <thead class="border-b border-border">
          <tr>
            <th class="px-4 py-2.5" aria-sort={ariaSort('label')}>{@render sortButton('label', NAME_HEADER[view], false)}</th>
            {#each COLUMNS as column (column.key)}
              <th class="px-3 py-2.5 text-right {column.hide ?? ''}" aria-sort={ariaSort(column.key)}>{@render sortButton(column.key, column.label, true)}</th>
            {/each}
          </tr>
        </thead>
        <tbody>
          {#each rows as { node, depth } (node.id)}
            {@const isOpen = opened[node.id] ?? searching}
            {@const part = share(node)}
            <tr class="border-b border-border-subtle hover:bg-surface-2/60 {depth ? 'bg-surface-2/25' : ''}">
              <td class="py-2.5 pl-4 pr-1 max-sm:w-full max-sm:max-w-0 sm:pr-4">
                <div class="flex min-w-0 items-center gap-2" style:padding-left="{depth * 16}px">
                  {#if node.children.length}
                    <button
                      type="button"
                      aria-expanded={isOpen}
                      aria-label="{isOpen ? 'Close' : 'Open'} {node.label}"
                      onclick={() => (opened[node.id] = !isOpen)}
                      class="-m-1 inline-flex size-7 shrink-0 items-center justify-center rounded text-text-muted hover:bg-surface-3 hover:text-text-main"
                    >
                      <span class="material-symbols-outlined text-[18px] transition-transform motion-reduce:transition-none {isOpen ? 'rotate-90' : ''}" aria-hidden="true">chevron_right</span>
                    </button>
                  {:else}
                    <span class="w-5 shrink-0"></span>
                  {/if}
                  {#if node.provider}<ProviderArtwork id={node.provider} alt="" class="size-5 shrink-0 rounded object-contain" />{/if}
                  <div class="min-w-0">
                    <div class="flex items-center gap-2">
                      <span class="min-w-0 text-text-main max-sm:line-clamp-2 max-sm:break-words sm:max-w-80 sm:truncate {depth ? '' : 'font-medium'}" title={node.label}>{node.label}</span>
                      {#if node.state}<span class="rounded bg-surface-3 px-1.5 py-0.5 text-2xs text-text-muted">{node.state}</span>{/if}
                    </div>
                    {#if node.note && node.note !== node.label}<div class="truncate text-2xs text-text-muted sm:max-w-80">{node.note}</div>{/if}
                  </div>
                </div>
              </td>
              <td class="px-3 py-2.5 text-right tabular-nums text-text-main">
                {fmt(node.requests)}
                {#if node.errors > 0}<div class="text-2xs text-danger">{fmt(node.errors)} failed</div>{/if}
              </td>
              <td class="hidden px-3 py-2.5 text-right tabular-nums text-text-main md:table-cell" title={fmt(node.promptTokens)}>{fmtTokens(node.promptTokens)}</td>
              <td class="hidden px-3 py-2.5 text-right tabular-nums text-text-main md:table-cell" title={fmt(node.completionTokens)}>{fmtTokens(node.completionTokens)}</td>
              <td class="hidden px-3 py-2.5 text-right tabular-nums text-text-muted lg:table-cell" title={fmt(node.cachedTokens)}>{fmtTokens(node.cachedTokens)}</td>
              <td class="px-3 py-2.5 text-right tabular-nums">
                <div class="font-semibold text-text-main">{node.unpriced && node.cost === 0 ? 'No price' : costIn(node.cost)}</div>
                <div class="ml-auto mt-1 flex items-center justify-end gap-1.5 sm:w-20">
                  <div class="hidden h-1 flex-1 rounded-full bg-surface-3 sm:block"><div class="h-1 rounded-full bg-brand-500" style:width="{part}%"></div></div>
                  <span class="w-8 text-2xs text-text-muted">{part > 0 && part < 1 ? '<1' : Math.round(part)}%</span>
                </div>
              </td>
              <td class="hidden whitespace-nowrap px-3 py-2.5 text-right tabular-nums text-text-muted lg:table-cell">{node.avgTps ? `${node.avgTps.toFixed(1)} tok/s` : '-'}</td>
              <td class="hidden whitespace-nowrap px-3 py-2.5 text-right text-text-muted sm:table-cell">{node.lastUsed ? timeAgo(node.lastUsed) : '-'}</td>
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
    {#if found.length > limit}
      <button type="button" class="w-full py-3 text-xs font-medium text-text-main hover:bg-surface-2" onclick={() => (limit += PAGE)}>
        Show {Math.min(PAGE, found.length - limit)} more of {found.length - limit}
      </button>
    {/if}
  {/if}
</Card>
