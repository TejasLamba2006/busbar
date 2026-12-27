<script lang="ts">
  import { Download, Play, Plus, Search, Server } from 'lucide-svelte'
  import { api, type ProviderConnection, type ProviderNode } from '../../api/client'
  import Button from '../../lib/ui/Button.svelte'
  import { PROVIDER_CATALOG } from '../../lib/providers'
  import { BUILTIN_MODELS_BY_PROVIDER } from '../../lib/models'
  import ProviderCard from './ProviderCard.svelte'
  import ConnectionBatchTestModal from './ConnectionBatchTestModal.svelte'
  import type { ConnectionTestMode } from './modelToolsApi'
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
    onSelectProvider,
    onToggleAll,
    onAddCustom,
    onImport,
    onRefresh = () => {},
  }: Props = $props()

  const APIKEY_INITIAL_VISIBLE = 20
  const DISPLAY_MODE_LABELS: Record<DisplayMode, string> = { all: 'All', configured: 'Configured', compact: 'Compact' }
  const TEST_MODES: Record<string, ConnectionTestMode> = { custom: 'compatible', oauth: 'oauth', free: 'free', apikey: 'apikey' }
  const GRID = 'grid grid-cols-1 gap-3 sm:grid-cols-2 sm:gap-4 lg:grid-cols-3 xl:grid-cols-4'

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
    `inline-flex h-7 items-center gap-1.5 rounded-full border px-2.5 text-xs font-medium transition-colors cursor-pointer focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand-500/40 ${active ? 'border-brand-500/50 bg-brand-500/10 text-brand-600 dark:text-brand-400' : 'border-border bg-surface text-text-muted hover:text-text-main'}`
  const fieldClass =
    'w-full pl-9 pr-4 py-1.5 text-xs rounded-xl bg-surface border border-border text-text-main placeholder:text-text-muted focus:outline-none focus:border-brand-500 transition-colors'
</script>

{#snippet card(e: (typeof visible)[number])}
  <ProviderCard
    id={e.id}
    name={e.name}
    apiType={e.apiType}
    stats={e.stats}
    noAuth={e.noAuth}
    modelMatch={e.match}
    onClick={() => onSelectProvider(e.id)}
    onToggleAll={(active) => onToggleAll(e.id, active)}
  />
{/snippet}

<div class="flex min-w-0 flex-col gap-6 animate-fade-in">
  <div class="flex flex-col gap-3">
    <div class="flex flex-col gap-2 lg:flex-row lg:items-center">
      <label class="relative flex-1">
        <span class="sr-only">Search providers</span>
        <Search class="w-4 h-4 text-text-muted absolute left-3 top-1/2 -translate-y-1/2" aria-hidden="true" />
        <input type="search" bind:value={searchQuery} placeholder="Search providers..." class={fieldClass} />
      </label>
      <label class="relative flex-1">
        <span class="sr-only">Search by model</span>
        <span class="material-symbols-outlined pointer-events-none absolute left-3 top-1/2 -translate-y-1/2 text-[16px] text-text-muted" aria-hidden="true">deployed_code</span>
        <input type="search" bind:value={modelQuery} placeholder="Search by model..." class={fieldClass} />
      </label>
      <div class="flex flex-wrap items-center gap-2">
        <select
          bind:value={statusFilter}
          aria-label="Connection status"
          class="h-8 rounded-lg border border-border bg-surface px-2 text-xs text-text-main outline-none transition-colors hover:border-brand-500/40 cursor-pointer focus-visible:ring-2 focus-visible:ring-brand-500/40"
        >
          <option value="all">All statuses</option>
          <option value="connected">Connected</option>
          <option value="error">Error</option>
          <option value="disabled">Disabled</option>
          <option value="not_connected">Not Connected</option>
        </select>
        <fieldset class="flex items-center rounded-lg border border-border p-0.5">
          <legend class="sr-only">Provider display mode</legend>
          {#each DISPLAY_MODES as mode (mode)}
            <label class="cursor-pointer">
              <input type="radio" name="provider-display-mode" value={mode} checked={displayMode === mode} onchange={() => chooseMode(mode)} class="peer sr-only" />
              <span class="inline-flex h-7 items-center rounded-md px-2.5 text-xs font-medium text-text-muted peer-checked:bg-brand-500/10 peer-checked:text-brand-600 peer-focus-visible:ring-2 peer-focus-visible:ring-brand-500/40">{DISPLAY_MODE_LABELS[mode]}</span>
            </label>
          {/each}
        </fieldset>
        <Button size="sm" variant="outline" onclick={() => (testMode = 'all')}>
          <Play class="w-3.5 h-3.5" aria-hidden="true" /> Test all
        </Button>
      </div>
    </div>

    <div class="flex flex-wrap gap-1.5" role="group" aria-label="Provider category">
      {#each CATEGORY_FILTERS as chip (chip.id)}
        <button type="button" aria-pressed={category === chip.id} class={chipClass(category === chip.id)} onclick={() => (category = chip.id)}>
          {#if chip.dot}<span class="size-1.5 rounded-full {chip.dot}" aria-hidden="true"></span>{/if}
          {chip.label}
          <span class="text-[10px] opacity-70">{categoryCounts[chip.id]}</span>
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
    <p class="rounded-xl border border-dashed border-border py-8 text-center text-sm text-text-muted">No providers match your search or filters.</p>
  {/if}

  {#if displayMode === 'compact'}
    <div class="grid grid-cols-1 gap-3 sm:grid-cols-3 lg:grid-cols-4">
      {#each visible as e (e.id)}{@render card(e)}{/each}
    </div>
  {:else}
    {#each sections as section (section.id)}
      {@const truncated = section.id === 'apikey' && !filtering && !showAllApikey && section.items.length > APIKEY_INITIAL_VISIBLE}
      <div class="flex flex-col gap-4">
        <div class="flex flex-col gap-3 sm:flex-row sm:items-center sm:justify-between">
          <h2 class="text-lg sm:text-xl font-semibold leading-tight text-text-main">
            {SECTION_TITLES[section.id]}
            <span class="ml-1 text-xs font-normal text-text-muted">{section.items.length}</span>
          </h2>
          <div class="flex flex-col gap-2 sm:flex-row sm:w-auto">
            {#if section.id === 'custom'}
              <Button size="sm" onclick={onAddCustom} class="w-full sm:w-auto">
                <Plus class="w-4 h-4 mr-1" /> Add Custom Provider
              </Button>
              {#if onImport}
                <Button size="sm" variant="secondary" onclick={onImport} class="w-full sm:w-auto">
                  <Download class="w-4 h-4 mr-1" /> Import
                </Button>
              {/if}
            {/if}
            {#if TEST_MODES[section.id] && section.items.length > 0}
              <Button size="sm" variant="outline" class="text-xs w-full sm:w-auto text-text-muted hover:text-text-main" onclick={() => (testMode = TEST_MODES[section.id])}>
                <Play class="w-3.5 h-3.5 mr-1 text-text-muted" aria-hidden="true" /> Test All
              </Button>
            {/if}
          </div>
        </div>
        {#if section.items.length === 0}
          <div class="flex items-center justify-center gap-2 py-4 border border-dashed border-border rounded-xl text-text-muted text-xs">
            <Server class="w-4 h-4" />
            <span>No custom providers — use “Add Custom Provider” to register an OpenAI, Anthropic, or embedding endpoint</span>
          </div>
        {:else}
          <div class={GRID}>
            {#each truncated ? section.items.slice(0, APIKEY_INITIAL_VISIBLE) : section.items as e (e.id)}{@render card(e)}{/each}
          </div>
        {/if}
        {#if truncated}
          <button
            type="button"
            onclick={() => (showAllApikey = true)}
            class="flex w-full items-center justify-center gap-1.5 rounded-xl border border-dashed border-border py-2.5 text-xs font-medium text-text-muted hover:text-brand-500 hover:border-brand-500/40 transition-colors cursor-pointer"
          >
            Show all {section.items.length} providers
          </button>
        {/if}
      </div>
    {/each}
  {/if}
</div>

<ConnectionBatchTestModal
  mode={testMode}
  title="Test connections"
  onClose={() => (testMode = null)}
  onDone={onRefresh}
/>
