<script lang="ts">
  import { api, type ProviderConnection, type ProviderNode } from '../../api/client'
  import Button from '../../lib/ui/Button.svelte'
  import Menu from '../../lib/ui/Menu.svelte'
  import MenuItem from '../../lib/ui/MenuItem.svelte'
  import { providerCatalog } from '../../lib/providers'
  import { BUILTIN_MODELS_BY_PROVIDER } from '../../lib/models'
  import ProviderCard from './ProviderCard.svelte'
  import ConnectionBatchTestModal from './ConnectionBatchTestModal.svelte'
  import type { ConnectionTestMode } from './modelToolsApi'
  import Skeleton from '../Skeleton.svelte'
  import { parseCustomModelsResponse } from '../../lib/customModels'
  import { getProviderStats, matchesFilter, providerAuthTypes } from './types'
  import {
    buildFilterSearch,
    buildModelIndex,
    CATEGORY_FILTERS,
    DISPLAY_MODE_STORAGE_KEY,
    findModelMatches,
    getProviderCategories,
    getSectionId,
    isConfigured,
    matchesCategory,
    matchesMedia,
    matchesProviderSearch,
    MEDIA_FILTERS,
    normalizeDisplayMode,
    readFilterParams,
    SECTION_ORDER,
    SECTION_TITLES,
    type DisplayMode,
    type ModelIndexSources,
    type ProviderGroup,
  } from './providerFiltering'

  interface Props {
    connections: ProviderConnection[]
    providerNodes: ProviderNode[]
    connectionsLoading?: boolean
    providerNodesLoading?: boolean
    providerNodesError?: string
    retryProviderNodes?: () => void
    connectionsError?: string
    retryConnections?: () => void
    onSelectProvider: (id: string) => void
    onToggleAll: (id: string, active: boolean) => void
    /** Opens the unified add-custom-provider dialog; the modal owns the type. */
    onAddCustom: () => void
    /** Opens the import surface. Optional so existing callers keep working. */
    onImport?: () => void
    /** Reloads connections after a group test wrote their statuses. */
    onRefresh?: () => void
  }

  let {
    connections = [],
    providerNodes = [],
    connectionsLoading = false,
    providerNodesLoading = false,
    providerNodesError = '',
    retryProviderNodes,
    connectionsError = '',
    retryConnections,
    onSelectProvider,
    onToggleAll,
    onAddCustom,
    onImport,
    onRefresh = () => {},
  }: Props = $props()

  // Two rows of the widest grid.
  const INITIAL_VISIBLE = 8
  const TEST_GROUPS: Array<{ mode: Exclude<ConnectionTestMode, 'all'>; label: string }> = [
    { mode: 'oauth', label: 'Test sign-in accounts' },
    { mode: 'free', label: 'Test free tier accounts' },
    { mode: 'apikey', label: 'Test API key accounts' },
    { mode: 'compatible', label: 'Test custom provider accounts' },
  ]
  const STATUS_FILTERS = [
    { id: 'connected', label: 'Connected' },
    { id: 'error', label: 'Error' },
    { id: 'disabled', label: 'Disabled' },
    { id: 'not_connected', label: 'Not connected' },
  ] as const
  type StatusFilter = 'all' | (typeof STATUS_FILTERS)[number]['id']
  // Cells share hairlines (an outline each, a 1px gap) instead of floating as separate cards.
  const GRID = 'grid grid-cols-1 gap-px sm:grid-cols-2 lg:grid-cols-3 xl:grid-cols-4'

  const fromUrl = readFilterParams(window.location.search)
  // One box searches names and models; `?model=` links from the two-box page still apply.
  let query = $state(fromUrl.search || fromUrl.model)
  let category = $state(fromUrl.cat)
  let media = $state(fromUrl.media)
  let displayMode = $state<DisplayMode>(
    fromUrl.mode ?? normalizeDisplayMode(localStorage.getItem(DISPLAY_MODE_STORAGE_KEY)),
  )
  let statusFilter = $state<StatusFilter>('all')
  let expanded = $state<Record<string, boolean>>({})
  let testMode = $state<ConnectionTestMode | null>(null)

  // Mirrors the filters to the URL without a navigation.
  $effect(() => {
    const next = buildFilterSearch({ search: query, model: '', mode: displayMode, cat: category, media })
    if (next !== window.location.search) {
      window.history.replaceState(window.history.state, '', `${window.location.pathname}${next}`)
    }
  })

  function chooseMode(mode: DisplayMode) {
    displayMode = mode
    localStorage.setItem(DISPLAY_MODE_STORAGE_KEY, mode)
  }

  function chooseStatus(value: string) {
    // "Ready to use" is the old Configured view, so it is stored as the display mode.
    if (value === 'ready') {
      statusFilter = 'all'
      chooseMode('configured')
      return
    }
    statusFilter = STATUS_FILTERS.find((s) => s.id === value)?.id ?? 'all'
    if (displayMode === 'configured') chooseMode('all')
  }

  function clearFilters() {
    query = ''
    category = 'all'
    media = ''
    chooseStatus('all')
  }

  // Model search reads the live and custom lists once, the first time it is used.
  let extraModels = $state<ModelIndexSources>({})
  let extraRequested = false
  $effect(() => {
    if (!query.trim() || extraRequested) return
    extraRequested = true
    void Promise.allSettled([api.getModelInventory(), api.getCustomModels()]).then(([live, custom]) => {
      extraModels = {
        liveIds:
          live.status === 'fulfilled'
            ? live.value.providers.flatMap((p) => p.models.map((m) => `${p.provider}/${m.id}`))
            : [],
        custom: custom.status === 'fulfilled' ? parseCustomModelsResponse(custom.value) : [],
      }
    })
  })
  let modelIndex = $derived(buildModelIndex({ staticModels: BUILTIN_MODELS_BY_PROVIDER, ...extraModels }))

  let allEntries = $derived.by(() => {
    const custom = providerNodes.map((n) => {
      const info = { id: n.id, name: n.name, alias: n.prefix }
      return {
        id: n.id,
        info,
        name: n.name,
        apiType: n.apiType,
        noAuth: false,
        stats: getProviderStats(connections, n.id),
        cats: getProviderCategories(n.id, info, 'custom'),
        section: 'custom',
      }
    })
    const catalog = providerCatalog().filter((p) => !p.hidden && p.category !== 'custom').map((p) => {
      const group = p.category as ProviderGroup
      const authTypes =
        group === 'oauth'
          ? providerAuthTypes(p, ['oauth'])
          : group === 'apikey' || group === 'webCookie'
            ? providerAuthTypes(p, ['apikey', 'api_key'])
            : undefined
      return {
        id: p.id,
        info: p,
        name: p.name,
        apiType: undefined as string | undefined,
        noAuth: !!p.noAuth,
        stats: getProviderStats(connections, p.id, authTypes),
        cats: getProviderCategories(p.id, p, group),
        section: getSectionId(p, group, p.id),
      }
    })
    return [...custom, ...catalog]
  })

  let categoryCounts = $derived(
    Object.fromEntries(CATEGORY_FILTERS.map((c) => [c.id, allEntries.filter((e) => matchesCategory(e.cats, c.id)).length])),
  )

  let mediaCounts = $derived(
    Object.fromEntries(MEDIA_FILTERS.map((m) => [m.id, allEntries.filter((e) => matchesMedia(e.info, m.id)).length])),
  )
  let statusCounts = $derived(
    Object.fromEntries(
      STATUS_FILTERS.map((s) => [s.id, allEntries.filter((e) => matchesFilter(e.stats, s.id, e.noAuth)).length]),
    ),
  )
  let readyCount = $derived(allEntries.filter((e) => isConfigured(e.stats, e.info)).length)

  let visible = $derived(
    allEntries
      .filter(
        (e) =>
          matchesCategory(e.cats, category) &&
          matchesMedia(e.info, media) &&
          matchesFilter(e.stats, statusFilter, e.noAuth) &&
          (displayMode !== 'configured' || isConfigured(e.stats, e.info)),
      )
      .map((e) => ({
        ...e,
        own: e.section === 'custom' || e.stats.total > 0,
        nameMatch: matchesProviderSearch(e.id, e.info, query),
        match: query.trim()
          ? findModelMatches(modelIndex, [e.info.alias, e.id].filter((k): k is string => !!k), query)
          : undefined,
      }))
      .filter((e) => e.nameMatch || !!e.match?.count)
      .sort(
        (a, b) =>
          Number(b.own) - Number(a.own) ||
          Number(b.nameMatch) - Number(a.nameMatch) ||
          Number(b.stats.errorCount > 0) - Number(a.stats.errorCount > 0) ||
          Number(b.stats.connected > 0 || b.noAuth) - Number(a.stats.connected > 0 || a.noAuth) ||
          a.name.localeCompare(b.name),
      ),
  )

  let filtering = $derived(
    !!query.trim() || statusFilter !== 'all' || category !== 'all' || !!media || displayMode !== 'all',
  )

  let sections = $derived(
    [
      { id: 'yours', title: 'Yours', items: visible.filter((e) => e.own) },
      ...SECTION_ORDER.map((id) => ({
        id,
        title: SECTION_TITLES[id],
        items: visible.filter((e) => !e.own && e.section === id),
      })),
    ].filter((s) => s.items.length > 0 || (s.id === 'yours' && !filtering)),
  )

  // The accounts each test run covers. Mirrors `in_group` in the gateway's
  // providers/test-batch route, which only ever tests accounts that are on.
  let testCounts = $derived.by(() => {
    const categories = new Map(providerCatalog().map((p) => [p.id, p.category]))
    const nodeIds = new Set(providerNodes.map((n) => n.id))
    const counts: Record<ConnectionTestMode, number> = { all: 0, oauth: 0, free: 0, apikey: 0, compatible: 0 }
    for (const c of connections) {
      if (c.isActive !== 1) continue
      counts.all++
      const group = categories.get(c.provider)
      const free = group === 'free' || group === 'freeTier'
      const compatible =
        nodeIds.has(c.provider) ||
        c.provider.startsWith('openai-compatible') ||
        c.provider.startsWith('anthropic-compatible')
      if (free) counts.free++
      if (compatible) counts.compatible++
      if (!free && !compatible && c.authType === 'oauth') counts.oauth++
      if (!free && !compatible && (c.authType === 'apikey' || c.authType === 'api_key')) counts.apikey++
    }
    return counts
  })

  const fieldClass =
    'h-10 w-full rounded-control border border-field bg-surface text-text-main sm:h-9'
  const selectClass = `${fieldClass} min-w-0 cursor-pointer px-2 text-xs transition-colors hover:border-text-subtle sm:w-auto`
</script>

{#snippet card(e: (typeof visible)[number])}
  <ProviderCard
    id={e.id}
    name={e.name}
    apiType={e.apiType}
    stats={e.stats}
    noAuth={e.noAuth}
    tier={'tier' in e.info ? e.info : undefined}
    modelMatch={e.match}
    onClick={() => onSelectProvider(e.id)}
    onToggleAll={(active) => onToggleAll(e.id, active)}
  />
{/snippet}

{#if connectionsLoading || providerNodesLoading}
  <Skeleton variant="grid" rows={6} />
{:else if (connectionsError || providerNodesError) && connections.length === 0}
  <div class="space-y-3" role="alert">
    <p class="text-sm text-danger">Could not load providers.</p>
    <button type="button" class="text-sm font-medium text-primary underline" onclick={() => { retryConnections?.(); retryProviderNodes?.() }}>Retry</button>
  </div>
{:else}
<div class="flex min-w-0 flex-col gap-4 animate-fade-in">
  <div class="flex flex-wrap items-center gap-2">
    <label class="relative min-w-0 basis-full lg:basis-0 lg:grow">
      <span class="sr-only">Search providers or models</span>
      <span class="material-symbols-outlined text-[18px] text-text-muted absolute left-3 top-1/2 -translate-y-1/2" aria-hidden="true">search</span>
      <input type="search" bind:value={query} placeholder="Search providers or models" class="{fieldClass} pl-9 pr-3 text-[16px] placeholder:text-text-muted sm:text-xs" />
    </label>
    <div class="grid w-full grid-cols-3 gap-2 sm:flex sm:w-auto">
      <select bind:value={category} aria-label="Provider type" class={selectClass}>
        {#each CATEGORY_FILTERS as c (c.id)}
          <option value={c.id}>{c.id === 'all' ? 'Any type' : c.label} ({categoryCounts[c.id]})</option>
        {/each}
      </select>
      <select bind:value={media} aria-label="Provider use" class={selectClass}>
        <option value="">Any use</option>
        {#each MEDIA_FILTERS as m (m.id)}
          <option value={m.id}>{m.label} ({mediaCounts[m.id]})</option>
        {/each}
      </select>
      <select
        value={displayMode === 'configured' ? 'ready' : statusFilter}
        onchange={(e) => chooseStatus(e.currentTarget.value)}
        aria-label="Connection status"
        class={selectClass}
      >
        <option value="all">Any status</option>
        <option value="ready">Ready to use ({readyCount})</option>
        {#each STATUS_FILTERS as s (s.id)}
          <option value={s.id}>{s.label} ({statusCounts[s.id]})</option>
        {/each}
      </select>
    </div>
    <Button onclick={onAddCustom} class="grow sm:grow-0">
      <span class="material-symbols-outlined text-[16px]" aria-hidden="true">add</span> Add custom provider
    </Button>
    <div class="ml-auto max-sm:[&_button]:size-10">
      <Menu label="Page actions" triggerIcon="more_horiz" iconOnly hideLabel>
        <MenuItem label="Test all accounts" icon="science" note={String(testCounts.all)} disabled={testCounts.all === 0} onSelect={() => (testMode = 'all')} />
        {#each TEST_GROUPS as group (group.mode)}
          {#if testCounts[group.mode] > 0}
            <MenuItem label={group.label} icon="science" note={String(testCounts[group.mode])} onSelect={() => (testMode = group.mode)} />
          {/if}
        {/each}
        {#if onImport}
          <MenuItem label="Import a provider" icon="download" onSelect={onImport} />
        {/if}
        <MenuItem
          label="Small list without groups"
          icon="notes"
          checkbox
          pressed={displayMode === 'compact'}
          onSelect={() => chooseMode(displayMode === 'compact' ? 'all' : 'compact')}
        />
      </Menu>
    </div>
  </div>

  {#if visible.length === 0 && filtering}
    <div class="flex flex-wrap items-center gap-3 border-t border-border-subtle pt-4">
      <p class="text-sm text-text-muted" role="status">No providers match your search or filters.</p>
      <Button size="sm" variant="outline" onclick={clearFilters}>Clear filters</Button>
    </div>
  {/if}

  {#if displayMode === 'compact'}
    <ul class={GRID} aria-label="Providers">
      {#each visible as e (e.id)}{@render card(e)}{/each}
    </ul>
  {:else}
    {#each sections as section (section.id)}
      {@const collapsible = !filtering && section.items.length > INITIAL_VISIBLE}
      <section class="flex flex-col gap-2" aria-labelledby="providers-{section.id}">
        <h2 id="providers-{section.id}" class="text-base font-semibold text-text-main">
          {section.title}
          <span class="ml-1 text-xs font-normal tabular-nums text-text-subtle">{section.items.length}</span>
        </h2>
        {#if section.items.length === 0}
          <p class="border-t border-border-subtle pt-3 text-xs text-text-muted">
            None yet. Pick a provider below, or add your own endpoint that speaks the OpenAI, Anthropic or embeddings API.
          </p>
        {:else}
          <ul class={GRID} aria-labelledby="providers-{section.id}">
            {#each collapsible && !expanded[section.id] ? section.items.slice(0, INITIAL_VISIBLE) : section.items as e (e.id)}{@render card(e)}{/each}
          </ul>
        {/if}
        {#if collapsible}
          <Button
            size="sm"
            variant="ghost"
            class="self-start"
            icon={expanded[section.id] ? 'expand_less' : 'expand_more'}
            onclick={() => (expanded[section.id] = !expanded[section.id])}
          >
            {expanded[section.id] ? 'Show fewer' : `Show all ${section.items.length}`}<span class="sr-only">&nbsp;in {section.title}</span>
          </Button>
        {/if}
      </section>
    {/each}
  {/if}

{#if connectionsError || providerNodesError}
  <p class="mb-3 text-sm text-danger" role="status">Provider data could not refresh. Showing last loaded data. <button type="button" class="underline" onclick={() => { retryConnections?.(); retryProviderNodes?.() }}>Retry</button></p>
{/if}
</div>
{/if}

<ConnectionBatchTestModal
  mode={testMode}
  title={testMode ? `Test ${testCounts[testMode]} account${testCounts[testMode] === 1 ? '' : 's'}` : 'Test accounts'}
  onClose={() => (testMode = null)}
  onDone={onRefresh}
/>
