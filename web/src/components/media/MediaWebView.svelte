<script lang="ts">
  import ProviderIcon from '../connections/ProviderIcon.svelte'
  import Skeleton from '../Skeleton.svelte'
  import { api, type Combo, type ProviderConnection, type ProviderNode } from '../../api/client'
  import { getProvidersByKind, type ProviderCatalogItem } from '../../lib/providers'
  import Badge from '../../lib/ui/Badge.svelte'
  import ProviderArtwork from '../providers/ProviderArtwork.svelte'
  import Button from '../../lib/ui/Button.svelte'
  interface Props {
    connections?: ProviderConnection[]
    combos?: Combo[]
    connectionsLoading?: boolean
    connectionsError?: string
    retryConnections?: () => void
    providerNodes?: ProviderNode[]
    providerNodesLoading?: boolean
    providerNodesError?: string
    retryProviderNodes?: () => void
    onRefresh: () => void
    onSelectProvider: (kind: 'webSearch' | 'webFetch', providerId: string) => void
  }

  let { connections = [], combos = [], onRefresh, onSelectProvider, connectionsLoading = false, connectionsError = '', retryConnections, providerNodesLoading = false, providerNodesError = '', retryProviderNodes }: Props = $props()

  let searchProviders = $derived(getProvidersByKind('webSearch'))
  let fetchProviders = $derived(getProvidersByKind('webFetch'))
  let searchCombos = $derived(combos.filter((c) => c.kind === 'webSearch'))
  let fetchCombos = $derived(combos.filter((c) => c.kind === 'webFetch'))
  let creatingKind = $state<'webSearch' | 'webFetch' | null>(null)
  let newComboName = $state('')
  let managingCombo = $state<Combo | null>(null)
  let manageName = $state('')
  let manageModels = $state<string[]>([])
  let isSubmitting = $state(false)

  function parseModels(combo: Combo): string[] {
    if (Array.isArray(combo.models)) return combo.models
    try {
      const p = JSON.parse(combo.models || '[]')
      return Array.isArray(p) ? p : [combo.models]
    } catch {
      return combo.models ? [combo.models] : []
    }
  }

  function getStats(providerId: string, noAuth = false) {
    const list = connections.filter((c) => c.provider === providerId)
    const connected = list.filter((c) => (c.testStatus === 'active' || c.testStatus === 'success' || !c.testStatus) && c.isActive === 1 && !c.lastError).length
    const error = list.filter((c) => c.testStatus === 'error' || !!c.lastError).length
    return { total: list.length, connected, error, allDisabled: list.length > 0 && list.every((c) => c.isActive === 0), noAuth }
  }

  function openCreateDialog(kind: 'webSearch' | 'webFetch') {
    creatingKind = kind
    const base = kind === 'webSearch' ? 'search-combo' : 'fetch-combo'
    let name = base, i = 1
    const existing = new Set(combos.map((c) => c.name))
    while (existing.has(name)) name = `${base}-${i++}`
    newComboName = name
  }

  async function handleCreateCombo() {
    if (!creatingKind || !newComboName.trim()) return
    isSubmitting = true
    try {
      await api.createCombo({ name: newComboName.trim(), kind: creatingKind, models: [] })
      creatingKind = null
      onRefresh()
    } catch (err) {
      alert(`Failed to create combo: ${err instanceof Error ? err.message : String(err)}`)
    } finally {
      isSubmitting = false
    }
  }

  function openManageDialog(combo: Combo) {
    managingCombo = combo
    manageName = combo.name
    const suffix = combo.kind === 'webFetch' ? '/fetch' : '/search'
    manageModels = parseModels(combo).map((m) => (m.includes('/') ? m : `${m}${suffix}`))
  }
  function addModelToManage(p: ProviderCatalogItem) {
    const suffix = managingCombo?.kind === 'webFetch' ? '/fetch' : '/search'
    const id = `${p.id}${suffix}`
    if (!manageModels.includes(id) && !manageModels.includes(p.id)) {
      manageModels = [...manageModels, id]
    }
  }
  function removeModelFromManage(idx: number) {
    manageModels = manageModels.filter((_, i) => i !== idx)
  }

  async function handleSaveCombo() {
    if (!managingCombo || !manageName.trim()) return
    isSubmitting = true
    try {
      await api.updateCombo(managingCombo.id, { name: manageName.trim(), models: manageModels, kind: managingCombo.kind })
      managingCombo = null
      onRefresh()
    } catch (err) {
      alert(`Failed to update combo: ${err instanceof Error ? err.message : String(err)}`)
    } finally {
      isSubmitting = false
    }
  }

  async function handleDeleteCombo() {
    if (!managingCombo || !confirm(`Delete combo "${managingCombo.name}"?`)) return
    isSubmitting = true
    try {
      await api.deleteCombo(managingCombo.id)
      managingCombo = null
      onRefresh()
    } catch (err) {
      alert(`Failed to delete combo: ${err instanceof Error ? err.message : String(err)}`)
    } finally {
      isSubmitting = false
    }
  }
</script>

{#snippet sectionBlock(title: string, icon: string, kind: 'webSearch' | 'webFetch', providers: ProviderCatalogItem[], sectionCombos: Combo[])}
  <div class="space-y-4">
    <div class="flex flex-col sm:flex-row sm:items-center justify-between gap-3">
      <div class="flex items-center gap-2.5">
        <span class="material-symbols-outlined text-[20px]" aria-hidden="true">{icon}</span>
        <div class="flex items-center gap-2">
          <h2 class="text-base font-semibold text-text-main">{title}</h2>
          <span class="text-xs text-text-muted">({providers.length} providers, {sectionCombos.length} combos)</span>
        </div>
      </div>
      <Button size="sm" onclick={() => openCreateDialog(kind)}>
        <span class="material-symbols-outlined text-[16px] mr-1" aria-hidden="true">add</span> Create Combo
      </Button>
    </div>

    {#if sectionCombos.length > 0}
      <div class="flex flex-col gap-2">
        {#each sectionCombos as combo (combo.id)}
          {@const models = parseModels(combo)}
          <div
            role="button"
            tabindex="0"
            onclick={() => openManageDialog(combo)}
            onkeydown={(e) => (e.key === 'Enter' || e.key === ' ') && openManageDialog(combo)}
            class="group cursor-pointer text-left focus:outline-none"
          >
            <div class="p-2.5 border border-border-subtle bg-surface transition-colors hover:bg-surface-2 flex min-w-0 items-center gap-3">
              <span class="material-symbols-outlined text-text-muted text-[16px]" aria-hidden="true">layers</span>
              <code class="text-sm font-mono font-medium flex-1 truncate text-text-main group-hover:text-brand-500 transition-colors">
                {combo.name}
              </code>
              {#if combo.name === (kind === 'webSearch' ? 'search-combo' : 'fetch-combo') || sectionCombos.indexOf(combo) === 0}
                <Badge variant="success" size="sm">Active Default</Badge>
              {/if}
              <div class="flex flex-wrap items-center gap-1 sm:shrink-0">
                {#each models.slice(0, 6) as model}
                  {@const pid = model.includes('/') ? model.split('/')[0] : model}
                  <div class="size-5 rounded flex items-center justify-center bg-surface-2 border border-border/40 overflow-hidden" title={pid}>
                    <ProviderArtwork id={pid} alt={pid} class="size-3.5 object-contain text-2xs leading-none font-semibold" />
                  </div>
                {/each}
                {#if models.length > 6}
                  <span class="text-2xs text-text-muted ml-1">+{models.length - 6}</span>
                {/if}
              </div>
              <span class="text-2xs text-text-muted shrink-0 font-medium">{models.length} {models.length === 1 ? 'model' : 'models'}</span>
              <span class="material-symbols-outlined text-[18px] text-text-muted group-hover:text-text-main transition-colors shrink-0" aria-hidden="true">chevron_right</span>
            </div>
          </div>
        {/each}
      </div>
    {:else}
      <p class="text-xs text-text-muted italic py-1">No combos yet.</p>
    {/if}

    <div class="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 xl:grid-cols-4 gap-4 pt-1">
      {#each providers as p (p.id)}
        {@const stats = getStats(p.id, p.noAuth)}
        <a
          href="/dashboard/media-providers/{kind}/{p.id}"
          onclick={(e) => {
            e.preventDefault()
            onSelectProvider(kind, p.id)
          }}
          class="group block text-left focus:outline-none"
        >
          <div class="p-3 border border-border-subtle bg-surface transition-colors hover:bg-surface-2 {stats.allDisabled ? 'opacity-50' : ''}">
            <div class="flex min-w-0 items-center gap-3">
              <ProviderIcon id={p.id} />
              <div class="min-w-0 flex-1">
                <h3 class="font-semibold text-sm text-text-main truncate">{p.name}</h3>
                <div class="flex items-center gap-1.5 mt-0.5 flex-wrap">
                  {#if p.noAuth}
                    <Badge variant="success" size="sm">Ready</Badge>
                  {:else if stats.allDisabled}
                    <Badge variant="default" size="sm">Disabled</Badge>
                  {:else if stats.total === 0}
                    <span class="text-xs text-text-muted">No connections</span>
                  {:else}
                    {#if stats.connected > 0}
                      <Badge variant="success" size="sm" dot>{stats.connected} Connected</Badge>
                    {/if}
                    {#if stats.error > 0}
                      <Badge variant="error" size="sm" dot>{stats.error} Error</Badge>
                    {/if}
                    {#if stats.connected === 0 && stats.error === 0}
                      <Badge variant="default" size="sm">{stats.total} Added</Badge>
                    {/if}
                  {/if}
                </div>
              </div>
            </div>
          </div>
        </a>
      {/each}
    </div>
  </div>
{/snippet}

<div class="flex flex-col gap-8 animate-fade-in">
  {#if connectionsLoading || providerNodesLoading}
    <Skeleton variant="grid" rows={4} />
  {/if}
  {#if connectionsError || providerNodesError}
    <div class="space-y-1" role="alert">
      {#if connectionsError}<p class="text-xs text-danger">Connections failed: {connectionsError} <button type="button" class="underline" onclick={retryConnections}>Retry</button></p>{/if}
      {#if providerNodesError}<p class="text-xs text-danger">Provider data failed: {providerNodesError} <button type="button" class="underline" onclick={retryProviderNodes}>Retry</button></p>{/if}
    </div>
  {/if}
  {@render sectionBlock('Web Search', 'search', 'webSearch', searchProviders, searchCombos)}
  <div class="border-t border-border"></div>
  {@render sectionBlock('Web Fetch', 'language', 'webFetch', fetchProviders, fetchCombos)}
</div>

{#if creatingKind}
  <div
    class="fixed inset-0 z-50 flex items-center justify-center bg-black/50 p-4"
    role="presentation"
    onclick={(e) => {
      if (e.target === e.currentTarget) creatingKind = null
    }}
  >
    <div class="w-full max-w-md rounded-2xl border border-border bg-surface p-6 shadow-xl space-y-4">
      <div class="flex items-center justify-between">
        <h3 class="text-base font-semibold text-text-main">Create {creatingKind === 'webSearch' ? 'Web Search' : 'Web Fetch'} Combo</h3>
        <button onclick={() => (creatingKind = null)} class="text-text-muted hover:text-text-main cursor-pointer"><span class="material-symbols-outlined text-[20px]" aria-hidden="true">close</span></button>
      </div>
      <div>
        <label for="new-combo-name" class="block text-xs font-medium text-text-muted mb-1">Combo Name <span class="text-red-500">*</span></label>
        <input id="new-combo-name" type="text" bind:value={newComboName} class="w-full px-3 py-2 text-sm rounded-lg text-text-main border border-field bg-surface" placeholder="e.g. search-combo-1" />
      </div>
      <div class="flex justify-end gap-2 pt-2">
        <Button variant="secondary" size="sm" onclick={() => (creatingKind = null)}>Cancel</Button>
        <Button size="sm" loading={isSubmitting} onclick={handleCreateCombo}>Create</Button>
      </div>
    </div>
  </div>
{/if}

{#if managingCombo}
  <div
    class="fixed inset-0 z-50 flex items-center justify-center bg-black/50 p-4"
    role="presentation"
    onclick={(e) => {
      if (e.target === e.currentTarget) managingCombo = null
    }}
  >
    <div class="w-full max-w-lg rounded-2xl border border-border bg-surface p-6 shadow-xl space-y-4 max-h-[90vh] overflow-y-auto">
      <div class="flex items-center justify-between">
        <h3 class="text-base font-semibold text-text-main">Manage Combo</h3>
        <button onclick={() => (managingCombo = null)} class="text-text-muted hover:text-text-main cursor-pointer"><span class="material-symbols-outlined text-[20px]" aria-hidden="true">close</span></button>
      </div>
      <div>
        <label for="edit-combo-name" class="block text-xs font-medium text-text-muted mb-1">Combo Name <span class="text-red-500">*</span></label>
        <input id="edit-combo-name" type="text" bind:value={manageName} class="w-full px-3 py-2 text-sm rounded-lg text-text-main border border-field bg-surface" />
      </div>
      <div>
        <span class="block text-xs font-medium text-text-muted mb-2">Provider Models in Combo</span>
        {#if manageModels.length === 0}
          <p class="text-xs text-text-muted italic mb-2">No provider models in this combo yet.</p>
        {:else}
          <div class="space-y-1.5 mb-3">
            {#each manageModels as model, idx}
              <div class="flex items-center justify-between px-3 py-1.5 rounded-lg border border-border bg-bg text-xs">
                <span class="font-mono">{model}</span>
                <button type="button" onclick={() => removeModelFromManage(idx)} class="text-red-500 hover:text-red-600 cursor-pointer" title="Remove"><span class="material-symbols-outlined text-[18px]" aria-hidden="true">close</span></button>
              </div>
            {/each}
          </div>
        {/if}
        <div class="flex flex-wrap gap-2">
          {#each (managingCombo.kind === 'webFetch' ? fetchProviders : searchProviders) as p}
            {@const suffix = managingCombo.kind === 'webFetch' ? '/fetch' : '/search'}
            {@const isAdded = manageModels.includes(`${p.id}${suffix}`) || manageModels.includes(p.id)}
            <button
              type="button"
              onclick={() => addModelToManage(p)}
              disabled={isAdded}
              class="px-2.5 py-1 text-xs rounded-lg border border-border bg-surface-2 hover:bg-surface-3 text-text-main flex items-center gap-1.5 cursor-pointer disabled:opacity-40 disabled:cursor-not-allowed"
            >
              <span class="material-symbols-outlined text-[16px]" aria-hidden="true">add</span> {p.name}
            </button>
          {/each}
        </div>
      </div>
      <div class="flex items-center justify-between pt-4 border-t border-border">
        <Button variant="danger" size="sm" onclick={handleDeleteCombo}><span class="material-symbols-outlined text-[18px] mr-1" aria-hidden="true">delete</span> Delete</Button>
        <div class="flex gap-2">
          <Button variant="secondary" size="sm" onclick={() => (managingCombo = null)}>Cancel</Button>
          <Button size="sm" loading={isSubmitting} onclick={handleSaveCombo}>Save Changes</Button>
        </div>
      </div>
    </div>
  </div>
{/if}
