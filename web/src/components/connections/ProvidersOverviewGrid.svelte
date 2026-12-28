<script lang="ts">
  import { api, type ProviderConnection, type ProviderNode } from '../../api/client'
  import Button from '../../lib/ui/Button.svelte'
  import { PROVIDER_CATALOG } from '../../lib/providers'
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
    DISPLAY_MODES,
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

  const APIKEY_INITIAL_VISIBLE = 20
  const DISPLAY_MODE_LABELS: Record<DisplayMode, string> = { all: 'All', configured: 'Configured', compact: 'Compact' }
  const TEST_MODES: Record<string, ConnectionTestMode> = { custom: 'compatible', oauth: 'oauth', free: 'free', apikey: 'apikey' }
  // Cells share hairlines (an outline each, a 1px gap) instead of floating as separate cards.
  const GRID = 'grid grid-cols-1 gap-px sm:grid-cols-2 lg:grid-cols-3 xl:grid-cols-4'

  const fromUrl = readFilterParams(window.location.search)
  let searchQuery = $state(fromUrl.search)
  let modelQuery = $state(fromUrl.model)
  let category = $state(fromUrl.cat)
  let media = $state(fromUrl.media)
  let displayMode = $state<DisplayMode>(
    fromUrl.mode ?? normalizeDisplayMode(localStorage.getItem(DISPLAY_MODE_STORAGE_KEY)),
  )
  let statusFilter = $state<'all' | 'connected' | 'error' | 'disabled' | 'not_connected'>('all')
  let showAllApikey = $state(false)
  let testMode = $state<ConnectionTestMode | null>(null)

  // Mirrors the filters to the URL without a navigation.
  $effect(() => {
    const next = buildFilterSearch({ search: searchQuery, model: modelQuery, mode: displayMode, cat: category, media })
    if (next !== window.location.search) {
      window.history.replaceState(window.history.state, '', `${window.location.pathname}${next}`)
    }
  })

  function chooseMode(mode: DisplayMode) {
    displayMode = mode
    localStorage.setItem(DISPLAY_MODE_STORAGE_KEY, mode)
  }

  // Model search reads the live and custom lists once, the first time it is used.
  let extraModels = $state<ModelIndexSources>({})
  let extraRequested = false
  $effect(() => {
    if (!modelQuery.trim() || extraRequested) return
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
    const catalog = PROVIDER_CATALOG.filter((p) => !p.hidden && p.category !== 'custom').map((p) => {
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

  let visible = $derived(
    allEntries
      .filter(
        (e) =>
          matchesProviderSearch(e.id, e.info, searchQuery) &&
          matchesCategory(e.cats, category) &&
          matchesMedia(e.info, media) &&
          matchesFilter(e.stats, statusFilter, e.noAuth) &&
          (displayMode !== 'configured' || isConfigured(e.stats, e.info)),
      )
      .map((e) => ({
        ...e,
        match: modelQuery.trim()
          ? findModelMatches(modelIndex, [e.info.alias, e.id].filter((k): k is string => !!k), modelQuery)
          : undefined,
      }))
      .filter((e) => e.match?.count !== 0)
      .sort(
        (a, b) =>
          Number(b.stats.connected > 0 || b.noAuth) - Number(a.stats.connected > 0 || a.noAuth) ||
          a.name.localeCompare(b.name),
      ),
  )

  let filtering = $derived(
    !!searchQuery.trim() || !!modelQuery.trim() || statusFilter !== 'all' || category !== 'all' || !!media || displayMode !== 'all',
  )

  let sections = $derived(
    SECTION_ORDER.map((id) => ({ id, items: visible.filter((e) => e.section === id) })).filter(
      // The custom section carries the add and import buttons, so it stays while nothing narrows the page.
      (s) => s.items.length > 0 || (s.id === 'custom' && !filtering),
    ),
  )

  const chipClass = (active: boolean) =>
    `inline-flex h-9 cursor-pointer items-center gap-1.5 rounded-control px-2.5 text-xs font-medium transition-colors sm:h-7 ${active ? 'bg-strip text-on-strip' : 'text-text-muted hover:bg-surface-2 hover:text-text-main'}`
  const fieldClass =
    'h-10 w-full rounded-control pl-9 pr-3 text-[16px] text-text-main sm:h-9 sm:text-xs placeholder:text-text-muted transition-colors border border-field bg-surface'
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
<div class="flex min-w-0 flex-col gap-6 animate-fade-in">
  <div class="flex flex-col gap-3">
    <div class="flex flex-col gap-2 lg:flex-row lg:items-center">
      <label class="relative flex-1">
        <span class="sr-only">Search providers</span>
        <span class="material-symbols-outlined text-[18px] text-text-muted absolute left-3 top-1/2 -translate-y-1/2" aria-hidden="true">search</span>
        <input type="search" bind:value={searchQuery} placeholder="Search providers" class={fieldClass} />
      </label>
      <label class="relative flex-1">
        <span class="sr-only">Search by model</span>
        <span class="material-symbols-outlined pointer-events-none absolute left-3 top-1/2 -translate-y-1/2 text-[16px] text-text-muted" aria-hidden="true">deployed_code</span>
        <input type="search" bind:value={modelQuery} placeholder="Search by model" class={fieldClass} />
      </label>
      <div class="flex flex-wrap items-center gap-2">
        <select
          bind:value={statusFilter}
          aria-label="Connection status"
          class="h-10 rounded-control px-2 text-xs sm:h-9 text-text-main outline-none transition-colors hover:border-text-subtle cursor-pointer border border-field bg-surface"
        >
          <option value="all">All statuses</option>
          <option value="connected">Connected</option>
          <option value="error">Error</option>
          <option value="disabled">Disabled</option>
          <option value="not_connected">Not connected</option>
        </select>
        <fieldset class="flex h-10 items-center rounded-control border border-border p-0.5 sm:h-9">
          <legend class="sr-only">Provider display mode</legend>
          {#each DISPLAY_MODES as mode (mode)}
            <label class="cursor-pointer">
              <input type="radio" name="provider-display-mode" value={mode} checked={displayMode === mode} onchange={() => chooseMode(mode)} class="peer sr-only" />
              <span class="inline-flex h-8 items-center rounded-sm px-2.5 text-xs font-medium text-text-muted peer-checked:bg-strip peer-checked:text-on-strip peer-focus-visible:outline-2 peer-focus-visible:outline-primary sm:h-7">{DISPLAY_MODE_LABELS[mode]}</span>
            </label>
          {/each}
        </fieldset>
        <Button variant="outline" onclick={() => (testMode = 'all')}>
          <span class="material-symbols-outlined text-[16px]" aria-hidden="true">play_arrow</span> Test all
        </Button>
      </div>
    </div>

    <div class="flex flex-wrap gap-1.5" role="group" aria-label="Provider category">
      {#each CATEGORY_FILTERS as chip (chip.id)}
        <button type="button" aria-pressed={category === chip.id} class={chipClass(category === chip.id)} onclick={() => (category = chip.id)}>
          {chip.label}
          <span class="text-2xs opacity-70">{categoryCounts[chip.id]}</span>
        </button>
      {/each}
    </div>
    <div class="flex flex-wrap gap-1.5" role="group" aria-label="Media kind">
      {#each MEDIA_FILTERS as chip (chip.id)}
        <button type="button" aria-pressed={media === chip.id} class={chipClass(media === chip.id)} onclick={() => (media = media === chip.id ? '' : chip.id)}>
          <span class="material-symbols-outlined text-[14px]" aria-hidden="true">{chip.icon}</span>
          {chip.label}
        </button>
      {/each}
    </div>
  </div>

  {#if visible.length === 0 && filtering}
    <p class="border-t border-border-subtle pt-4 text-sm text-text-muted">No providers match your search or filters.</p>
  {/if}

  {#if displayMode === 'compact'}
    <div class={GRID}>
      {#each visible as e (e.id)}{@render card(e)}{/each}
    </div>
  {:else}
    {#each sections as section (section.id)}
      {@const truncated = section.id === 'apikey' && !filtering && !showAllApikey && section.items.length > APIKEY_INITIAL_VISIBLE}
      <div class="flex flex-col gap-3">
        <div class="flex flex-col gap-2 sm:flex-row sm:items-center sm:justify-between">
          <h2 class="text-base font-semibold text-text-main">
            {SECTION_TITLES[section.id]}
            <span class="ml-1 text-xs font-normal tabular-nums text-text-subtle">{section.items.length}</span>
          </h2>
          <div class="flex flex-col gap-2 sm:flex-row sm:w-auto">
            {#if section.id === 'custom'}
              <Button size="sm" onclick={onAddCustom} class="w-full sm:w-auto">
                <span class="material-symbols-outlined text-[16px]" aria-hidden="true">add</span> Add custom provider
              </Button>
              {#if onImport}
                <Button size="sm" variant="secondary" onclick={onImport} class="w-full sm:w-auto">
                  <span class="material-symbols-outlined text-[16px]" aria-hidden="true">download</span> Import
                </Button>
              {/if}
            {/if}
            {#if TEST_MODES[section.id] && section.items.length > 0}
              <Button size="sm" variant="ghost" onclick={() => (testMode = TEST_MODES[section.id])}>
                <span class="material-symbols-outlined text-[16px]" aria-hidden="true">play_arrow</span> Test all
              </Button>
            {/if}
          </div>
        </div>
        {#if section.items.length === 0}
          <p class="border-t border-border-subtle pt-3 text-xs text-text-muted">
            None yet. Add any endpoint that speaks the OpenAI, Anthropic or embeddings API.
          </p>
        {:else}
          <div class={GRID}>
            {#each truncated ? section.items.slice(0, APIKEY_INITIAL_VISIBLE) : section.items as e (e.id)}{@render card(e)}{/each}
          </div>
        {/if}
        {#if truncated}
          <button
            type="button"
            onclick={() => (showAllApikey = true)}
            class="flex w-full items-center justify-center gap-1.5 rounded-xl border border-dashed border-border py-2.5 text-xs font-medium text-text-muted hover:text-brand-500 hover:border-text-subtle transition-colors cursor-pointer"
          >
            Show all {section.items.length} providers
          </button>
        {/if}
      </div>
    {/each}
  {/if}

{#if connectionsError || providerNodesError}
  <p class="mb-3 text-sm text-danger" role="status">Provider data could not refresh. Showing last loaded data. <button type="button" class="underline" onclick={() => { retryConnections?.(); retryProviderNodes?.() }}>Retry</button></p>
{/if}
</div>
{/if}

<ConnectionBatchTestModal
  mode={testMode}
  title="Test connections"
  onClose={() => (testMode = null)}
  onDone={onRefresh}
/>
