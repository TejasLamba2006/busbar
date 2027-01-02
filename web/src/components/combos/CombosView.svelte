<script lang="ts">
  import { api, type Combo, type ProviderConnection, type ProviderNode, type SmartRule } from '../../api/client'
  import {
    clearJudgeModel,
    comboStrategyOptions,
    getComboModels,
    INHERIT_STRATEGY,
    parseCapacityAdapterSettings,
    updateComboStrategy,
    updateComboBudgetCalls,
    updateComboBudgetWindow,
    updateComboContextWindowMode,
    updateComboContextWindow,
    updateFirstTokenGrace,
    updateFirstTokenTimeout,
    updateJudgeModel,
    updateRouterModel,
    updateSmartPolicy,
    type CapacityAdapterState,
    type ComboStrategyInfo
  } from './types'
  import SmartPolicyModal from './SmartPolicyModal.svelte'
  import Button from '../../lib/ui/Button.svelte'
  import Card from '../../lib/ui/Card.svelte'
  import ComboCard from './ComboCard.svelte'
  import ComboRoutingModal from './ComboRoutingModal.svelte'
  import CombosHeader from './CombosHeader.svelte'
  import CreateComboModal from './CreateComboModal.svelte'
  import ModelPickerModal from './ModelPickerModal.svelte'
  import CapacityAdapterSection from './CapacityAdapterSection.svelte'
  import ConfirmModal from '../../lib/ui/ConfirmModal.svelte'
  import { copyToClipboard } from '../../lib/clipboard'
  import Skeleton from '../Skeleton.svelte'
  import type { Settings } from '../../api/client'
  interface Props {
    combos?: Combo[]
    connections?: ProviderConnection[]
    providerNodes?: ProviderNode[]
    settings?: Settings
    combosLoading?: boolean
    combosError?: string
    retryCombos?: () => void
    settingsLoading?: boolean
    settingsError?: string
    retrySettings?: () => void
    onRefresh: () => void
    isCreatingOpen?: boolean
  }

  let {
    combos = [],
    connections = [],
    providerNodes = [],
    settings = {},
    combosLoading = false,
    combosError = '',
    retryCombos,
    settingsLoading = false,
    settingsError = '',
    retrySettings,
    onRefresh,
    isCreatingOpen = $bindable(false),
  }: Props = $props()

  // Upstream parity (combos page.js fetchData): webSearch/webFetch combos
  // (notably search-combo) live under media-providers/web, not here. The
  // auto-generated kinds are llm combos too and stay visible here.
  function isLlmCombo(c: Combo): boolean {
    if (c.kind && c.kind !== 'llm' && !c.kind.startsWith('auto-')) return false
    if (c.name === 'search-combo' || c.name.startsWith('search-combo-')) return false
    return true
  }
  let llmCombos = $derived(combos.filter(isLlmCombo))

  let comboStrategies = $state<Record<string, ComboStrategyInfo>>({})
  let capacityAdapter = $state<CapacityAdapterState>({
    vision: { enabled: true, roundRobin: false, models: ['ag/gemini-3.8-flash-high'] },
    audioInput: { enabled: true, roundRobin: false, models: [] },
  })
  let settingsInitialized = $state(false)
  // Writes still queued: a reload that started before them would undo them.
  let pendingSaves = 0
  // True until the map held here is known to match the server.
  let strategiesStale = true

  $effect(() => {
    if (settingsLoading || settingsError) return
    settingsInitialized = true
    // Read before the early return, or the effect stops tracking `settings`.
    const loaded = settings
    if (pendingSaves > 0) return
    comboStrategies = (loaded.comboStrategies ?? {}) as Record<string, ComboStrategyInfo>
    strategiesStale = false
    if (loaded.capacityAdapter && typeof loaded.capacityAdapter === 'object') {
      capacityAdapter = parseCapacityAdapterSettings(loaded.capacityAdapter as Record<string, unknown>)
    }
  })
  // Upstream #4576: the inherit option has to name what it inherits, and an
  // inheriting combo still routes with the global mode, so the value has to be
  // here even though nothing else on this page reads it.
  let globalComboStrategy = $state('first-model')
  $effect(() => {
    if (typeof settings.comboStrategy === 'string') globalComboStrategy = settings.comboStrategy
  })
  let copiedId = $state<string | null>(null)
  let showInitialSkeleton = $state(false)
  let settingsLoadTimer: ReturnType<typeof setTimeout> | undefined
  let initialSkeletonTimer: ReturnType<typeof setTimeout> | undefined
  $effect(() => {
    clearTimeout(settingsLoadTimer)
    if (settingsLoading && !settingsInitialized) {
      settingsLoadTimer = setTimeout(() => (showInitialSkeleton = true), 150)
    }
    return () => clearTimeout(settingsLoadTimer)
  })
  $effect(() => () => clearTimeout(initialSkeletonTimer))
  $effect(() => {
    if (combosLoading && combos.length === 0) {
      initialSkeletonTimer = setTimeout(() => (showInitialSkeleton = true), 150)
    } else {
      clearTimeout(initialSkeletonTimer)
    }
    return () => clearTimeout(initialSkeletonTimer)
  })

  // Edit / Create Modal state
  let editingCombo = $state<Combo | null>(null)
  let modalModels = $state<string[]>([])
  let isSavingCombo = $state(false)
  let comboSaveError = $state('')
  let modalNameResetKey = $state(0)

  // Model Picker Modal state
  let showModelPicker = $state(false)
  let modelPickerTarget = $state<'combo' | 'vision' | 'audio' | 'judge' | 'router'>('combo')
  let policyCombo = $state<Combo | null>(null)
  let pickerCombo = $state<Combo | null>(null)
  let routingId = $state<string | null>(null)
  let routingCombo = $derived(llmCombos.find((c) => c.id === routingId) ?? null)
  /** The edited combo's strategy entry as the dialog was seeded with it. */
  let editingStrategy = $state.raw<ComboStrategyInfo | undefined>(undefined)

  // Confirm Delete Modal state (upstream confirmState parity). Carries the ids
  // to remove.
  let confirmState = $state<{ name: string; ids: string[] } | null>(null)
  let isSavingAdapter = $state(false)

  // Selection drives the bulk bar, which only exists while something is
  // selected. The Set is re-created on every change so Svelte 5 sees it (mutating in place is
  // not tracked).
  let selectedIds = $state<Set<string>>(new Set())

  // Upstream 9b4ea9eb: the list takes a search box filtering on the combo name
  // and its member model ids, case-insensitively, so both "deepseek" and
  // "deepseek-v4.1-flash" find the right rows.
  let searchQuery = $state('')
  let normalizedQuery = $derived(searchQuery.trim().toLowerCase())
  let testingCombos = $state<Record<string, boolean>>({})
  let comboTestResults = $state<
    Record<
      string,
      {
        results?: Record<string, { ok: boolean; latencyMs: number; error?: string }>
        summary?: { total: number; alive: number; dead: number }
        activeModel?: string | null
      }
    >
  >({})

  async function handleTestCombo(combo: Combo) {
    if (!combo?.id || testingCombos[combo.id]) return
    const models = getComboModels(combo)
    if (models.length === 0) return

    testingCombos[combo.id] = true
    const currentResults: Record<string, { ok: boolean; latencyMs: number; error?: string }> = {}

    try {
      for (const model of models) {
        comboTestResults[combo.id] = {
          ...comboTestResults[combo.id],
          activeModel: model,
        }

        try {
          const res = await api.testComboModels(combo.id, { models: [model], kind: combo.kind || 'llm' })
          if (res?.results?.[0]) {
            currentResults[model] = res.results[0]
          } else {
            currentResults[model] = {
              ok: false,
              latencyMs: 0,
              error: 'Failed',
            }
          }
        } catch (err) {
          currentResults[model] = {
            ok: false,
            latencyMs: 0,
            error: err instanceof Error ? err.message : String(err),
          }
        }

        const alive = Object.values(currentResults).filter((r) => r.ok).length
        const totalTested = Object.values(currentResults).length
        comboTestResults[combo.id] = {
          results: { ...currentResults },
          summary: {
            total: models.length,
            alive,
            dead: totalTested - alive,
          },
        }
      }
    } finally {
      testingCombos[combo.id] = false
      if (comboTestResults[combo.id]) {
        comboTestResults[combo.id].activeModel = null
      }
    }
  }
  let filteredCombos = $derived(
    normalizedQuery
      ? llmCombos.filter(
          (c) =>
            (c.name || '').toLowerCase().includes(normalizedQuery) ||
            getComboModels(c).some((m) => m.toLowerCase().includes(normalizedQuery))
        )
      : llmCombos
  )

  function toggleSelect(combo: Combo) {
    const next = new Set(selectedIds)
    if (next.has(combo.id)) next.delete(combo.id)
    else next.add(combo.id)
    selectedIds = next
  }

  let selectedCombos = $derived(llmCombos.filter((c) => selectedIds.has(c.id)))
  // Select-all follows the search: with a query active it must only reach the
  // rows on screen, otherwise a bulk Delete would take out hidden combos.
  let allSelected = $derived(
    filteredCombos.length > 0 && filteredCombos.every((c) => selectedIds.has(c.id))
  )

  function toggleSelectAll() {
    selectedIds = allSelected ? new Set() : new Set(filteredCombos.map((c) => c.id))
  }

  let hiddenSelected = $derived(selectedCombos.filter((c) => !filteredCombos.includes(c)).length)

  function clearSelection() {
    selectedIds = new Set()
  }

  // Reset the create form once per open. Unguarded, this looped forever: the
  // effect bumps `modalNameResetKey`, which the `{#key}` block below reads, that
  // block re-creates CreateComboModal, and that re-queues the effect. Svelte
  // aborted the flush with effect_update_depth_exceeded after 1000 rounds, so
  // "Add Model" never opened the picker at all.
  let createSessionOpen = $state(false)
  $effect(() => {
    if (!isCreatingOpen) {
      createSessionOpen = false
      return
    }
    if (editingCombo || createSessionOpen) return
    createSessionOpen = true
    modalModels = []
    modalNameResetKey += 1
  })

  function copyName(name: string, id: string) {
    copyToClipboard(name)
    copiedId = id
    setTimeout(() => {
      if (copiedId === id) copiedId = null
    }, 2000)
  }

  // Every settings write replaces the whole comboStrategies map, so writes run
  // one at a time: each builds on the last and a rollback is exact.
  let saveQueue: Promise<unknown> = Promise.resolve()
  function queueSave(job: () => Promise<void>): Promise<void> {
    pendingSaves++
    const run = saveQueue.then(job).finally(() => {
      if (--pendingSaves === 0) onRefresh()
    })
    saveQueue = run.catch(() => {})
    return run
  }

  let saveError = $state('')
  function fail(what: string, e: unknown) {
    saveError = `${what}: ${e instanceof Error ? e.message : String(e)}`
    console.error(what, e)
  }

  // A rename or delete moves entries on the server. Writing the map held here
  // before reading it again would bring the old name back.
  async function freshenStrategies() {
    if (!strategiesStale) return
    const fresh = await api.getSettings()
    comboStrategies = (fresh.comboStrategies ?? {}) as Record<string, ComboStrategyInfo>
    strategiesStale = false
  }

  function saveStrategies(
    change: (current: Record<string, ComboStrategyInfo>) => Record<string, ComboStrategyInfo>,
    then?: () => Promise<void>
  ) {
    return queueSave(async () => {
      saveError = ''
      let previous = comboStrategies
      const optimistic = change(previous)
      if (optimistic === previous) return
      // Shown before the first await, so a failure visibly puts the old value back.
      comboStrategies = optimistic
      try {
        if (strategiesStale) {
          await freshenStrategies()
          previous = comboStrategies
          comboStrategies = change(previous)
        }
        await api.patchSettings({ comboStrategies })
        if (then) {
          try {
            await then()
          } catch (e) {
            await api.patchSettings({ comboStrategies: previous })
            throw e
          }
        }
      } catch (e) {
        comboStrategies = previous
        fail('Could not save the routing setting', e)
      }
    })
  }

  // `inherit` is dashboard-only: it removes the override, and the server would
  // read the literal string as a strategy the router does not implement.
  async function writeRowStrategies(targets: Combo[], strategy: string) {
    if (strategy === INHERIT_STRATEGY) return
    const done: Combo[] = []
    try {
      for (const combo of targets) {
        await api.updateCombo(combo.id, { strategy })
        done.push(combo)
      }
    } catch (e) {
      for (const combo of done) await api.updateCombo(combo.id, { strategy: combo.strategy })
      throw e
    }
  }

  function handleSetStrategy(combo: Combo, strategy: string) {
    return saveStrategies(
      (s) => updateComboStrategy(s, combo.name, strategy),
      () => writeRowStrategies([combo], strategy)
    )
  }

  function handleToggleStoredOrder(combo: Combo, respect: boolean) {
    return saveStrategies((s) => ({ ...s, [combo.name]: { ...s[combo.name], respectStoredOrder: respect } }))
  }

  const handleSetResponseTimeout = (combo: Combo, timeoutMs: number) =>
    saveStrategies((s) => updateFirstTokenTimeout(s, combo.name, timeoutMs))
  const handleSetBudgetCalls = (combo: Combo, calls: number) =>
    saveStrategies((s) => updateComboBudgetCalls(s, combo.name, calls))
  const handleSetBudgetWindow = (combo: Combo, windowMs: number) =>
    saveStrategies((s) => updateComboBudgetWindow(s, combo.name, windowMs))
  const handleSetContextWindowMode = (combo: Combo, mode: 'min' | 'max' | 'custom') =>
    saveStrategies((s) => updateComboContextWindowMode(s, combo.name, mode))
  const handleSetContextWindow = (combo: Combo, contextWindow: number) =>
    saveStrategies((s) => updateComboContextWindow(s, combo.name, contextWindow))
  const handleSetJudge = (comboName: string, judgeModel: string) =>
    saveStrategies((s) => updateJudgeModel(s, comboName, judgeModel))
  const clearJudge = (comboName: string) => saveStrategies((s) => clearJudgeModel(s, comboName))
  const handleSetRouterModel = (comboName: string, routerModel: string) =>
    saveStrategies((s) => updateRouterModel(s, comboName, routerModel))
  const handleSaveSmartPolicy = (
    comboName: string,
    cfg: { smartPolicy: string; sessionSticky: boolean; confidenceThreshold: number }
  ) => saveStrategies((s) => updateSmartPolicy(s, comboName, cfg))

  async function saveCapacityAdapter(next: CapacityAdapterState) {
    if (isSavingAdapter) return
    const previous = capacityAdapter
    capacityAdapter = next
    isSavingAdapter = true
    saveError = ''
    try {
      await api.patchSettings({ capacityAdapter: next })
      onRefresh()
    } catch (e) {
      capacityAdapter = previous
      fail('Could not save the adapter', e)
    } finally {
      isSavingAdapter = false
    }
  }

  function openCreateModal() {
    editingCombo = null
    editingStrategy = undefined
    modalModels = []
    comboSaveError = ''
    isCreatingOpen = true
  }

  function openEditModal(combo: Combo) {
    editingCombo = combo
    editingStrategy = comboStrategies[combo.name]
    modalModels = [...getComboModels(combo)]
    comboSaveError = ''
    isCreatingOpen = true
  }

  function closeModal() {
    isCreatingOpen = false
    editingCombo = null
    editingStrategy = undefined
    comboSaveError = ''
  }

  async function handleSaveCombo(
    name: string,
    models: string[],
    matchRules: SmartRule[],
    timeoutMs: number,
    graceMs: number | undefined,
    customPrompt: string
  ) {
    isSavingCombo = true
    comboSaveError = ''
    const editing = editingCombo
    const before = editing ? editingStrategy : undefined
    await queueSave(async () => {
      try {
        if (editing) {
          await api.updateCombo(editing.id, { name, models, matchRules, customPrompt })
          if (editing.name !== name) strategiesStale = true
        } else {
          await api.createCombo({ name, models, strategy: 'fallback', matchRules, customPrompt })
        }
        await freshenStrategies()
        // Only the fields changed in the dialog are written, over the current
        // entry, so a plain save never creates or overwrites a strategy row.
        let updated = comboStrategies
        if ((before?.firstTokenTimeoutMs ?? 0) !== timeoutMs) {
          updated = updateFirstTokenTimeout(updated, name, timeoutMs)
        }
        if (before?.firstTokenGraceMs !== graceMs) {
          updated = updateFirstTokenGrace(updated, name, graceMs)
        }
        if (updated !== comboStrategies) {
          await api.patchSettings({ comboStrategies: updated })
          comboStrategies = updated
        }
        closeModal()
      } catch (e) {
        // A refused write (the name already addresses a combo, a model alias or
        // a custom model id) must be visible, or the guard looks inert.
        comboSaveError = e instanceof Error ? e.message : String(e)
        console.error('Failed to save combo:', e)
      }
    })
    isSavingCombo = false
  }

  // Applying the rules on demand covers what no model write announces: a
  // catalogue sync that published new models, or a restore.
  let isReconciling = $state(false)
  let reconcileNote = $state('')

  async function handleReconcile() {
    isReconciling = true
    reconcileNote = 'Updating smart rules…'
    saveError = ''
    try {
      const res = await api.reconcileCombos()
      const parts: string[] = [`${res.reconciled} combo${res.reconciled === 1 ? '' : 's'} updated`]
      if (res.added?.length) parts.push(`+${res.added.length} added`)
      if (res.removed?.length) parts.push(`-${res.removed.length} removed`)
      reconcileNote = parts.join(' · ')
      onRefresh()
    } catch (e) {
      reconcileNote = ''
      fail('Could not update smart rules', e)
    } finally {
      isReconciling = false
    }
  }

  function openModelPicker(target: 'combo' | 'vision' | 'audio' | 'judge' | 'router') {
    modelPickerTarget = target
    showModelPicker = true
  }

  let addedModelValues = $derived.by(() => {
    if (modelPickerTarget === 'combo') return modalModels
    if (modelPickerTarget === 'vision') return capacityAdapter.vision.models
    if (modelPickerTarget === 'audio') return capacityAdapter.audioInput.models
    const info = pickerCombo ? comboStrategies[pickerCombo.name] : undefined
    const model = modelPickerTarget === 'judge' ? info?.judgeModel : info?.routerModel
    return model ? [model] : []
  })

  function handleSelectModel(val: string) {
    if (modelPickerTarget === 'combo') {
      if (!modalModels.includes(val)) modalModels = [...modalModels, val]
    } else if (modelPickerTarget === 'vision') {
      const cur = capacityAdapter.vision.models
      if (!cur.includes(val)) {
        saveCapacityAdapter({ ...capacityAdapter, vision: { ...capacityAdapter.vision, models: [...cur, val] } })
      }
    } else if (modelPickerTarget === 'audio') {
      const cur = capacityAdapter.audioInput.models
      if (!cur.includes(val)) {
        saveCapacityAdapter({ ...capacityAdapter, audioInput: { ...capacityAdapter.audioInput, models: [...cur, val] } })
      }
    } else if (modelPickerTarget === 'judge' && pickerCombo) {
      handleSetJudge(pickerCombo.name, val)
      showModelPicker = false
    } else if (modelPickerTarget === 'router' && pickerCombo) {
      handleSetRouterModel(pickerCombo.name, val)
      showModelPicker = false
    }
  }

  function handleDeselectModel(val: string) {
    if (modelPickerTarget === 'combo') {
      modalModels = modalModels.filter((m) => m !== val)
    } else if (modelPickerTarget === 'vision') {
      const cur = capacityAdapter.vision.models
      saveCapacityAdapter({ ...capacityAdapter, vision: { ...capacityAdapter.vision, models: cur.filter((m) => m !== val) } })
    } else if (modelPickerTarget === 'audio') {
      const cur = capacityAdapter.audioInput.models
      saveCapacityAdapter({ ...capacityAdapter, audioInput: { ...capacityAdapter.audioInput, models: cur.filter((m) => m !== val) } })
    } else if (modelPickerTarget === 'judge' && pickerCombo) {
      clearJudge(pickerCombo.name)
      showModelPicker = false
    } else if (modelPickerTarget === 'router' && pickerCombo) {
      handleSetRouterModel(pickerCombo.name, '')
      showModelPicker = false
    }
  }

  let isDeleting = $state(false)

  async function handleDeleteCombos() {
    if (!confirmState || isDeleting) return
    const ids = confirmState.ids
    isDeleting = true
    saveError = ''
    let deleted = 0
    let lastError: unknown
    for (const id of ids) {
      try {
        await api.deleteCombo(id)
        deleted++
      } catch (e) {
        lastError = e
        console.error(`Failed to delete combo ${id}:`, e)
      }
    }
    strategiesStale = true
    isDeleting = false
    confirmState = null
    clearSelection()
    onRefresh()
    if (deleted < ids.length) {
      fail(`Deleted ${deleted} of ${ids.length} combos. The rest could not be removed`, lastError)
    }
  }

  function handleDeleteSelected() {
    if (selectedCombos.length === 0) return
    confirmState = {
      name: selectedCombos.map((c) => c.name).join(', '),
      ids: selectedCombos.map((c) => c.id),
    }
  }

  let bulkStrategy = $state('')

  async function handleApplyBulkStrategy() {
    if (!bulkStrategy || selectedCombos.length === 0) return
    const targets = selectedCombos
    const strategy = bulkStrategy
    await saveStrategies(
      (s) => targets.reduce((next, c) => updateComboStrategy(next, c.name, strategy), s),
      () => writeRowStrategies(targets, strategy)
    )
    if (!saveError) bulkStrategy = ''
  }
</script>

<div class="flex min-w-0 flex-col gap-4 px-1 sm:px-0">
  <CombosHeader bind:searchQuery {isReconciling} onCreateClick={openCreateModal} onReconcile={handleReconcile} />
  <p class="text-xs text-text-muted empty:-mt-4" role="status">{reconcileNote}</p>
  {#if saveError}<p class="text-xs text-danger" role="alert">{saveError}</p>{/if}
  {#if combosError && combos.length > 0}<p class="text-xs text-danger" role="alert">{combosError}</p>{/if}
  {#if settingsError && settingsInitialized}<p class="text-xs text-danger" role="alert">{settingsError}</p>{/if}

  {#if selectedCombos.length > 0}
    <div class="flex min-w-0 flex-wrap items-center gap-2 rounded-panel bg-strip px-3 py-2 text-on-strip" role="group" aria-label="Selected combos">
      <label class="flex min-h-10 cursor-pointer items-center gap-2 text-xs sm:min-h-8">
        <input
          type="checkbox"
          checked={allSelected}
          indeterminate={!allSelected}
          onchange={toggleSelectAll}
          aria-label="Select all {filteredCombos.length} shown"
          class="size-[18px] cursor-pointer accent-brand-500"
        />
        <span>{selectedCombos.length} selected{hiddenSelected > 0 ? `, ${hiddenSelected} not shown` : ''}</span>
      </label>
      <select
        bind:value={bulkStrategy}
        aria-label="Strategy for selected combos"
        class="h-10 min-w-0 flex-1 cursor-pointer rounded-control border border-field bg-surface px-2.5 text-xs text-text-main sm:h-8 sm:flex-none"
      >
        <option value="" disabled>Set strategy…</option>
        {#each comboStrategyOptions(globalComboStrategy) as strategy (strategy.value)}
          <option value={strategy.value}>{strategy.label}</option>
        {/each}
      </select>
      <Button size="sm" variant="secondary" onclick={handleApplyBulkStrategy} disabled={!bulkStrategy}>Apply strategy</Button>
      <Button icon="delete" size="sm" variant="danger" onclick={handleDeleteSelected}>Delete ({selectedCombos.length})</Button>
      <Button size="sm" variant="secondary" onclick={clearSelection}>Clear</Button>
    </div>
  {/if}

  {#if combosLoading && combos.length === 0}
    {#if showInitialSkeleton}<Skeleton variant="grid" rows={3} />{:else}<div class="min-h-72" aria-busy="true"><span class="sr-only">Loading</span></div>{/if}
  {:else if combosError && combos.length === 0}
    <div class="flex items-center justify-between gap-3 border border-danger/30 bg-surface p-4 text-sm" role="alert">
      <p class="text-text-muted">{combosError}</p>
      {#if retryCombos}<Button variant="secondary" size="sm" disabled={combosLoading} onclick={retryCombos}>Retry</Button>{/if}
    </div>
  {:else if llmCombos.length === 0}
    <Card>
      <div class="max-w-prose">
        <p class="mb-1 font-semibold text-text-main">No combos yet</p>
        <p class="text-sm text-text-muted">A combo is one model name that tries several models in order until one answers.</p>
      </div>
    </Card>
  {:else if filteredCombos.length === 0}
    <Card>
      <div class="text-center py-10">
        <p class="text-text-main font-medium mb-1">No combos match “{searchQuery.trim()}”</p>
        <p class="text-sm text-text-muted mb-4">
          Try a shorter query, or clear the search to see all {llmCombos.length} combos.
        </p>
        <Button variant="secondary" onclick={() => (searchQuery = '')}>Clear search</Button>
      </div>
    </Card>
  {:else}
    <!-- svelte-ignore a11y_no_redundant_roles (the roles survive the display change on phones) -->
    <div class="min-w-0 rounded-panel border border-border-subtle bg-surface">
      <table role="table" class="block w-full sm:table">
        <caption class="sr-only">Combos</caption>
        <thead class="sr-only">
          <tr><th scope="col">Select</th><th scope="col">Combo and models</th><th scope="col">Strategy</th><th scope="col">Actions</th></tr>
        </thead>
        <tbody role="rowgroup" class="block sm:table-row-group">
          {#each filteredCombos as combo (combo.id)}
            <ComboCard
              {combo}
              strategyInfo={comboStrategies[combo.name]}
              globalStrategy={globalComboStrategy}
              {copiedId}
              onSetStrategy={handleSetStrategy}
              onCopy={copyName}
              onEdit={openEditModal}
              onAdvanced={(c) => { saveError = ''; routingId = c.id }}
              onDelete={(c) => (confirmState = { name: c.name, ids: [c.id] })}
              onTest={handleTestCombo}
              isTesting={!!testingCombos[combo.id]}
              testData={comboTestResults[combo.id]}
              isSelected={selectedIds.has(combo.id)}
              onToggleSelect={toggleSelect}
              {providerNodes}
            />
          {/each}
        </tbody>
      </table>
    </div>
  {/if}

  {#if settingsLoading && !settingsInitialized}
    {#if showInitialSkeleton}<Skeleton variant="lines" rows={2} />{:else}<div class="min-h-24" aria-busy="true"><span class="sr-only">Loading</span></div>{/if}
  {:else if settingsError && !settingsInitialized}
    <div class="flex items-center justify-between gap-3 border border-danger/30 bg-surface p-4 text-sm" role="alert">
      <p class="text-text-muted">{settingsError}</p>
      {#if retrySettings}<Button variant="secondary" size="sm" disabled={settingsLoading} onclick={retrySettings}>Retry</Button>{/if}
    </div>
  {:else}
    <CapacityAdapterSection
      {capacityAdapter}
      {isSavingAdapter}
      onSaveAdapter={saveCapacityAdapter}
      onOpenModelPicker={openModelPicker}
    />
  {/if}
</div>

<!-- Create / Edit Combo Modal (key forces remount = upstream remount reset) -->
{#key editingCombo?.id || modalNameResetKey}
  <CreateComboModal
    isOpen={isCreatingOpen}
    {editingCombo}
    models={modalModels}
    isSaving={isSavingCombo}
    saveError={comboSaveError}
    responseTimeoutMs={editingStrategy?.firstTokenTimeoutMs ?? 0}
    responseGraceMs={editingStrategy?.firstTokenGraceMs}
    onClose={closeModal}
    onSave={handleSaveCombo}
    onOpenModelPicker={() => openModelPicker('combo')}
    onUpdateModels={(newModels) => (modalModels = newModels)}
  />
{/key}

<!-- Model Picker Modal -->
<ModelPickerModal
  isOpen={showModelPicker}
  target={modelPickerTarget}
  {connections}
  combos={llmCombos}
  {providerNodes}
  currentComboName={modelPickerTarget === 'combo' ? editingCombo?.name : pickerCombo?.name}
  {addedModelValues}
  onSelect={handleSelectModel}
  onDeselect={handleDeselectModel}
  onClose={() => (showModelPicker = false)}
/>

<ComboRoutingModal
  combo={routingCombo}
  strategyInfo={routingCombo ? comboStrategies[routingCombo.name] : undefined}
  globalStrategy={globalComboStrategy}
  error={saveError}
  onClose={() => (routingId = null)}
  onSetResponseTimeout={handleSetResponseTimeout}
  onToggleStoredOrder={handleToggleStoredOrder}
  onSetBudgetCalls={handleSetBudgetCalls}
  onSetBudgetWindow={handleSetBudgetWindow}
  onSetContextWindowMode={handleSetContextWindowMode}
  onSetContextWindow={handleSetContextWindow}
  onOpenJudgePicker={(c) => { pickerCombo = c; openModelPicker('judge') }}
  onClearJudge={clearJudge}
  onOpenRouterPicker={(c) => { pickerCombo = c; openModelPicker('router') }}
  onOpenPolicyModal={(c) => (policyCombo = c)}
/>

<!-- Smart Router policy editor (upstream SmartPolicyModal parity) -->
<SmartPolicyModal
  isOpen={!!policyCombo}
  onClose={() => (policyCombo = null)}
  comboName={policyCombo?.name || ''}
  currentPolicy={policyCombo ? comboStrategies[policyCombo.name]?.smartPolicy : undefined}
  currentThreshold={policyCombo ? comboStrategies[policyCombo.name]?.confidenceThreshold : undefined}
  onSave={(cfg) => policyCombo && handleSaveSmartPolicy(policyCombo.name, cfg)}
/>

<!-- Confirm Delete Modal (upstream ConfirmModal parity) -->
<ConfirmModal
  isOpen={!!confirmState}
  title="Delete combo"
  loading={isDeleting}
  message={
    confirmState
      ? confirmState.ids.length === 1
        ? `Delete combo "${confirmState.name}"?`
        : `Delete ${confirmState.ids.length} combo(s)? (${confirmState.name})`
      : 'Delete this combo?'
  }
  onClose={() => (confirmState = null)}
  onConfirm={handleDeleteCombos}
/>
