<script lang="ts">
  import { onDestroy, onMount, untrack, type Snippet } from 'svelte'
  import { SvelteSet } from 'svelte/reactivity'
  import { api, type ProviderConnection, type ProviderNode, type ModelCaps } from '../../api/client'
  import Button from '../../lib/ui/Button.svelte'
  import Modal from '../../lib/ui/Modal.svelte'
  import { loadProviderCatalog, providerCatalog } from '../../lib/providers'
  import { getModelsByProviderId, PROVIDER_ID_TO_ALIAS } from '../../lib/models'
  import { copyToClipboard } from '../../lib/clipboard'
  import { inferModelKind, customModelKeyFor } from '../../lib/modelKindInference'
  import { buildEditedRow, pruneDisabledAfterDelete } from '../../lib/customModelEdit'
  import type { CustomModelType } from './modelTypeOptions'
  import { notifyCustomModelsChanged } from '../../lib/customModels'
  import {
    loadDeprecations,
    refreshDeprecations,
    subscribeDeprecations,
    deprecationFor,
  } from '../../lib/modelDeprecations.svelte'
  import {
    buildAvailableModels,
    fetchProviderModelsData,
    fetchSuggestedModels,
    isChatModel,
    providerDisplayPrefix,
    type CustomModelData,
    type SuggestedModel,
  } from './types'
  import {
    formatCheckAllSummary,
    getBlockedModelIds,
    isProbeStale,
    latestLiveRequestOutcome,
    type RequestDetailListRow,
  } from './modelCheckAll'
  import {
    applyModelListFilter,
    EMPTY_MODEL_LIST_FILTER,
    isModelListFilterEmpty,
    type ModelListFilter,
    type ModelRowView,
    type SortMode,
  } from './modelListFilter'
  import { buildModelRow, columnsWithData, type ModelRowInput, type ModelTableRow } from './modelRows'
  import { ModelTests } from './modelTests.svelte'
  import { getModelPrices, type BatchResult, type ResolvedPrice } from './modelToolsApi'
  import {
    computeProviderThinkingOptions,
    formatThinkingOptionLabel,
    resolveProviderThinkingSuffix,
  } from './providerThinking'
  import { availableModelActions, newCatalogModels } from './modelActions'
  import ModelRow from './ModelRow.svelte'
  import ModelSearchBar from './ModelSearchBar.svelte'
  import ModelFilterChips from './ModelFilterChips.svelte'
  import ModelBatchBar from './ModelBatchBar.svelte'
  import ModelBatchTestPanel from './ModelBatchTestPanel.svelte'
  import ModelImportStaging from './ModelImportStaging.svelte'
  import ModelPageMenu from './ModelPageMenu.svelte'
  import AddCustomModelModal from './AddCustomModelModal.svelte'
  import ModelCapsEditorModal from './ModelCapsEditorModal.svelte'
  import PricingEditorModal from '../models/PricingEditorModal.svelte'

  interface Props {
    providerId: string
    providerConnections: ProviderConnection[]
    selectedNode: ProviderNode | undefined
    catalogAlias?: string
    modelPrefix?: string
    modelsFetcher?: { url: string; type: string }
    isCompatibleNode: boolean
    isAnthropicCompatibleNode: boolean
    checkIsActiveSession: (modelId: string) => boolean
    freePiBanner?: Snippet
    freebuffBanner?: Snippet<[Array<{ id: string; name: string }>]>
  }

  let {
    providerId,
    providerConnections,
    selectedNode,
    catalogAlias,
    modelPrefix,
    modelsFetcher,
    isCompatibleNode,
    isAnthropicCompatibleNode,
    checkIsActiveSession,
    freePiBanner,
    freebuffBanner,
  }: Props = $props()

  // The parent keys this component by provider. A destroyed instance still reads
  // the new props, so the id it was built for is kept for the late writes.
  const ownProvider = untrack(() => providerId)
  const tests = new ModelTests()
  onDestroy(() => (tests.stopped = true))

  let storageAlias = $derived(
    selectedNode?.id || catalogAlias || PROVIDER_ID_TO_ALIAS[providerId] || providerId,
  )
  let displayAlias = $derived(providerDisplayPrefix(providerId, selectedNode, modelPrefix))

  // ── Data ──
  let loaded = $state(false)
  let loadError = $state('')
  let customModels = $state<CustomModelData[]>([])
  let disabledModelIds = $state<string[]>([])
  let modelAliases = $state<Record<string, string>>({})
  // Resolved server-side (GET /api/models/caps): caps depend on the provider
  // registry, the capability tables and the synced models.dev catalog.
  let modelCaps = $state.raw<Record<string, ModelCaps>>({})
  let prices = $state.raw<Record<string, ResolvedPrice | null>>({})
  let providerThinking = $state<Record<string, { mode?: string }>>({})
  let thinkingLevel = $state('auto')
  let suggestedModels = $state<SuggestedModel[]>([])

  let builtInModels = $derived(getModelsByProviderId(providerId).filter(isChatModel))
  let providerCustomModels = $derived(
    customModels.filter(
      (m) => (m.providerAlias === storageAlias || m.providerAlias === providerId) && isChatModel(m),
    ),
  )

  // A compatible node lists its custom models of every kind plus legacy aliases:
  // this is the only screen that can test or delete them.
  function compatibleInputs(): ModelRowInput[] {
    const inputs: ModelRowInput[] = []
    const seen = new Set<string>()
    customModels.forEach((cm, index) => {
      if (!cm.id || cm.providerAlias !== storageAlias) return
      const full = `${displayAlias}/${cm.id}`
      if (seen.has(full)) return
      seen.add(full)
      // The API returns keys in insertion order, so the position is the add date.
      inputs.push({ id: cm.id, source: 'custom', addedAt: customModels.length - index, kind: cm.type || 'llm' })
    })
    const prefix = `${storageAlias}/`
    for (const [alias, full] of Object.entries(modelAliases)) {
      if (typeof full !== 'string' || !full.startsWith(prefix)) continue
      const id = full.slice(prefix.length)
      if (!id || seen.has(full)) continue
      seen.add(full)
      inputs.push({ id, source: 'legacyAlias', alias })
    }
    return inputs.sort((a, b) => a.id.localeCompare(b.id, undefined, { sensitivity: 'base' }))
  }

  function registeredInputs(): ModelRowInput[] {
    const types = new Map(providerCustomModels.map((c) => [c.id, c.type]))
    return buildAvailableModels(builtInModels, providerCustomModels).map((m) => ({
      id: m.id,
      name: m.name,
      source: m.isCustom ? 'custom' : 'registry',
      kind: m.isCustom ? types.get(m.id) : undefined,
      caps: m.caps,
    }))
  }

  // Registry order, with custom models after the catalog.
  let rows = $derived<ModelTableRow[]>(
    (isCompatibleNode
      ? compatibleInputs()
      : registeredInputs()
    ).map((m) => buildModelRow(m, modelCaps[m.id], prices[m.id], deprecationFor(providerId, m.id) !== null)),
  )
  let disabledSet = $derived(new Set(disabledModelIds))
  let enabledRows = $derived(rows.filter((r) => !disabledSet.has(r.id)))
  // Switched-off ids that no row stands for still need a way back on.
  let orphanOff = $derived.by(() => {
    if (!loaded) return []
    const listed = new Set(rows.map((r) => r.id))
    return disabledModelIds.filter((id) => !listed.has(id))
  })
  let columns = $derived(columnsWithData(rows))
  let plain = $derived(rows.length > 0 && rows.length <= 3)
  let dense = $derived(rows.length > 40)

  // ── Search, filter, selection ──
  let filter = $state.raw<ModelListFilter>({ ...EMPTY_MODEL_LIST_FILTER })
  const selected = new SvelteSet<string>()
  let selecting = $state(false)

  function view(r: ModelTableRow): ModelRowView {
    return { ...r, disabled: disabledSet.has(r.id), testStatus: tests.statuses[r.id], latencyMs: tests.latency[r.id] }
  }

  function applyFilter(next: ModelListFilter): ModelTableRow[] {
    if (isModelListFilterEmpty(next)) return rows
    const byId = new Map(rows.map((r) => [r.id, r]))
    return applyModelListFilter(rows.map(view), next).map((v) => byId.get(v.id)!)
  }

  let shown = $derived(plain ? rows : applyFilter(filter))
  let filtered = $derived(shown.length !== rows.length)
  /** The only rows a selection action may touch: selected and on screen. */
  let picked = $derived(shown.filter((r) => selected.has(r.id)))
  let allPicked = $derived(shown.length > 0 && picked.length === shown.length)
  let shownOnRows = $derived(shown.filter((r) => !disabledSet.has(r.id)))

  function setFilter(next: ModelListFilter) {
    const visible = new Set(applyFilter(next).map((r) => r.id))
    for (const id of selected) if (!visible.has(id)) selected.delete(id)
    filter = next
  }

  function toggleSelected(id: string) {
    if (selected.has(id)) selected.delete(id)
    else selected.add(id)
  }

  function selectAll(on: boolean) {
    selected.clear()
    if (on) for (const r of shown) selected.add(r.id)
  }

  function clearSelection() {
    selected.clear()
    selecting = false
  }

  function startSelecting(id?: string) {
    selecting = true
    if (id) selected.add(id)
  }

  let availableCaps = $derived({
    thinking: rows.some((r) => r.caps.reasoning || r.thinkingLevels.length > 0),
    vision: rows.some((r) => r.caps.vision),
    search: rows.some((r) => r.caps.search),
    free: rows.some((r) => r.caps.free),
    jailbreak: rows.some((r) => r.caps.jailbreak),
  })

  const SORTS: Array<[SortMode, string]> = [
    ['registry', 'Provider order'],
    ['added-desc', 'Added: newest'],
    ['added-asc', 'Added: oldest'],
    ['az', 'A to Z'],
    ['za', 'Z to A'],
    ['latency-asc', 'Latency: fastest'],
    ['latency-desc', 'Latency: slowest'],
  ]

  // Compatible nodes always offer auto/off/on; built-in providers include "off"
  // whenever a model can disable thinking.
  let providerThinkingLevels = $derived(
    computeProviderThinkingOptions({
      modelThinkingLevels: rows.map((r) => r.thinkingLevels),
      isCompatibleNode,
      currentMode: thinkingLevel,
    }),
  )

  // ── Layout ──
  let phone = $state(false)
  let headHeight = $state(0)

  // ── Loading ──
  async function loadModels() {
    loadError = ''
    try {
      await loadProviderCatalog().catch(() => {})
      const [modelsData, aliasesData, capsData, settingsData] = await Promise.all([
        fetchProviderModelsData(providerId, storageAlias),
        api.getModelAliases().catch(() => ({ aliases: {} as Record<string, string> })),
        providerCatalog().some((p) => p.id === providerId || p.id === storageAlias) || isCompatibleNode
          ? api.getModelCaps(providerId).catch(() => ({ caps: {} as Record<string, ModelCaps> }))
          : Promise.resolve({ caps: {} as Record<string, ModelCaps> }),
        api.getSettings().catch((): Record<string, unknown> => ({})),
      ])
      if (tests.stopped) return
      let caps = capsData?.caps || {}
      if (storageAlias && storageAlias !== providerId) {
        const aliasCaps = await api
          .getModelCaps(storageAlias)
          .catch(() => ({ caps: {} as Record<string, ModelCaps> }))
        if (tests.stopped) return
        caps = { ...(aliasCaps?.caps || {}), ...caps }
      }
      customModels = modelsData.customModels
      disabledModelIds = modelsData.disabledModelIds
      modelAliases = aliasesData?.aliases || {}
      modelCaps = caps

      const thinkingMap = (settingsData as { providerThinking?: Record<string, { mode?: string }> })?.providerThinking || {}
      providerThinking = thinkingMap
      thinkingLevel = thinkingMap[providerId]?.mode || 'auto'

      if (modelsFetcher?.url && modelsFetcher?.type) {
        void fetchSuggestedModels(modelsFetcher).then((list) => (suggestedModels = list))
      }
    } catch (err) {
      loadError = err instanceof Error ? err.message : String(err)
      console.error('Failed to load provider models:', err)
    } finally {
      loaded = true
    }
  }

  async function loadPrices() {
    const ids = rows.filter((r) => !r.media).map((r) => r.id)
    if (ids.length === 0) return
    try {
      prices = await getModelPrices(providerId, ids)
    } catch (err) {
      console.error('Failed to load prices:', err)
    }
  }
  // Keyed on the id list, so a test verdict or a toggle does not refetch.
  let priceKey = $derived(loaded ? rows.map((r) => r.id).join('\n') : '')
  $effect(() => {
    if (priceKey) untrack(() => void loadPrices())
  })

  // Newest real-request rows, for marking a passed test stale.
  let latestRequestDetails = $state.raw<RequestDetailListRow[]>([])
  let requestDetailsOff = $state(false)

  async function refreshLatestRequestDetails() {
    try {
      const res = await api.getRequestDetails(100, 0)
      if (tests.stopped) return
      if (Array.isArray(res?.details)) latestRequestDetails = res.details
      requestDetailsOff = res?.recording === false
    } catch {
      // Keep the last page: a failed poll must not blank a true stale mark.
    }
  }

  function staleAt(id: string): string | null {
    if (tests.statuses[id] !== 'ok') return null
    const outcome =
      latestLiveRequestOutcome(latestRequestDetails, providerId, id) ??
      latestLiveRequestOutcome(latestRequestDetails, storageAlias, id)
    return isProbeStale(outcome, tests.at[id]) ? outcome!.at : null
  }

  onMount(() => {
    const media = window.matchMedia('(max-width: 767px)')
    const onMedia = () => (phone = media.matches)
    onMedia()
    media.addEventListener('change', onMedia)

    void loadModels()

    let timer: ReturnType<typeof setInterval> | undefined
    const resume = () => {
      clearInterval(timer)
      timer = undefined
      if (document.hidden) return
      void refreshLatestRequestDetails()
      timer = setInterval(() => void refreshLatestRequestDetails(), 10_000)
    }
    resume()
    document.addEventListener('visibilitychange', resume)
    return () => {
      clearInterval(timer)
      document.removeEventListener('visibilitychange', resume)
      media.removeEventListener('change', onMedia)
    }
  })

  // ── Messages ──
  let alertMessage = $state('')
  function showAlert(message: string) {
    alertMessage = message
  }
  const errorText = (err: unknown) => (err instanceof Error ? err.message : String(err))

  // ── Row actions ──
  let copiedModelId = $state<string | null>(null)

  // A picked level applies only to a model that supports it.
  function thinkingSuffix(row: ModelTableRow): string | null {
    return resolveProviderThinkingSuffix(thinkingLevel, row.thinkingLevels)
  }

  function fullId(row: ModelTableRow, level: string | null): string {
    return `${displayAlias}/${row.id}${level ? `(${level})` : ''}`
  }

  function copyModelId(modelId: string) {
    const row = rows.find((r) => r.id === modelId)
    if (!row) return
    copyToClipboard(fullId(row, thinkingSuffix(row)))
    copiedModelId = modelId
    setTimeout(() => (copiedModelId = null), 2000)
  }

  function testRow(row: ModelTableRow) {
    void tests.probe(storageAlias, row.id, row.media ? row.kind : undefined)
  }

  function sweep(targets: ModelTableRow[]) {
    return tests
      .sweep(
        storageAlias,
        targets.map((r) => ({ id: r.id, kind: r.media ? r.kind : undefined })),
        // A compatible node is someone's own endpoint: probe it gently.
        isCompatibleNode ? 2 : 6,
      )
      .then(refreshLatestRequestDetails)
  }

  async function saveDisabled(next: string[]) {
    const previous = disabledModelIds
    disabledModelIds = next
    try {
      await api.saveDisabledModels(storageAlias, next)
    } catch (err) {
      disabledModelIds = previous
      showAlert(`Failed to save: ${errorText(err)}`)
    }
  }

  const turnOn = (ids: string[]) => {
    const on = new Set(ids)
    return saveDisabled(disabledModelIds.filter((id) => !on.has(id)))
  }

  function turnOff(ids: string[], question: string) {
    if (ids.length === 0 || !confirm(question)) return
    void saveDisabled([...new Set([...disabledModelIds, ...ids])])
  }

  function toggleModel(id: string, on: boolean) {
    void (on ? turnOn([id]) : saveDisabled([...new Set([...disabledModelIds, id])]))
  }

  // The delete endpoint parks the id in disabledModels; drop it so a deleted
  // custom model does not linger as switched off.
  async function pruneDeletedFromDisabled(deletedIds: string[]) {
    const fresh = await fetchProviderModelsData(providerId, storageAlias)
    customModels = fresh.customModels
    const kept = pruneDisabledAfterDelete(
      fresh.disabledModelIds,
      deletedIds,
      builtInModels.map((m) => m.id),
    )
    disabledModelIds = kept
    if (kept.length !== fresh.disabledModelIds.length) await api.saveDisabledModels(storageAlias, kept)
  }

  async function refreshModels() {
    try {
      const [modelsData, aliasesData] = await Promise.all([
        fetchProviderModelsData(providerId, storageAlias),
        api.getModelAliases().catch(() => ({ aliases: {} as Record<string, string> })),
      ])
      customModels = modelsData.customModels
      disabledModelIds = modelsData.disabledModelIds
      modelAliases = aliasesData?.aliases || {}
    } catch (err) {
      console.error('Failed to refresh models:', err)
    }
  }

  /** Deletes custom and alias rows; returns what could not be deleted. */
  async function deleteRows(targets: ModelTableRow[]): Promise<string[]> {
    const alias = storageAlias
    const failures: string[] = []
    const deletedCustom: string[] = []
    for (const row of targets) {
      try {
        if (row.source === 'legacyAlias' && row.alias) await api.deleteModelAlias(row.alias)
        else {
          await api.deleteCustomModel(customModelKeyFor(alias, row.id, row.kind))
          deletedCustom.push(row.id)
        }
        selected.delete(row.id)
      } catch (err) {
        failures.push(`${row.id}: ${errorText(err)}`)
      }
    }
    if (tests.stopped) return failures
    await pruneDeletedFromDisabled(deletedCustom).catch((err) => console.error('prune disabled failed:', err))
    await refreshModels()
    notifyCustomModelsChanged()
    return failures
  }

  async function deleteModel(row: ModelTableRow) {
    if (!confirm(`Delete model "${row.id}"?`)) return
    const failures = await deleteRows([row])
    if (failures.length) showAlert(`Failed to delete model: ${failures[0]}`)
  }

  async function deleteSelected() {
    const targets = picked
    const removable = targets.filter((r) => r.source !== 'registry')
    const builtIn = targets.filter((r) => r.source === 'registry')
    const parts = [`Delete ${targets.length} selected model(s)?`]
    if (removable.length) parts.push(`${removable.length} custom/imported model(s) are removed permanently.`)
    if (builtIn.length) parts.push(`${builtIn.length} built-in model(s) cannot be deleted and are turned off instead.`)
    if (!confirm(parts.join(' '))) return
    if (builtIn.length) await saveDisabled([...new Set([...disabledModelIds, ...builtIn.map((r) => r.id)])])
    const failures = await deleteRows(removable)
    clearSelection()
    const summary = [`${removable.length - failures.length} deleted`]
    if (builtIn.length) summary.push(`${builtIn.length} turned off`)
    if (failures.length) summary.push(`${failures.length} failed`)
    showAlert(`${summary.join(', ')}.${failures.length ? `\n\n${failures.join('\n')}` : ''}`)
  }

  let removing = $state(false)
  let shownImported = $derived(isCompatibleNode ? shown.length : 0)

  async function removeImported() {
    if (removing || tests.progress) return
    const targets = shown
    if (
      targets.length === 0 ||
      !confirm(
        `Remove ${filtered ? `the ${targets.length} shown` : `all ${targets.length}`} model(s) from ${displayAlias}? Imported models and any aliases pointing at them are deleted. Models that ship with the build stay. This cannot be undone.`,
      )
    )
      return
    removing = true
    try {
      if (filtered) {
        const failures = await deleteRows(targets)
        if (failures.length) showAlert(`Not removed:\n${failures.join('\n')}`)
        return
      }
      const res = await api.deleteProviderModels(storageAlias)
      clearSelection()
      await refreshModels()
      notifyCustomModelsChanged()
      if (!res || res.count === 0) {
        showAlert('Nothing was removed: this node has no imported models of its own.')
      }
    } catch (err) {
      showAlert(`Remove failed: ${errorText(err)}`)
    } finally {
      removing = false
    }
  }

  // The server merges the ids into the stored list, so two open tabs cannot
  // undo each other. A model never tested is not included.
  async function turnOffFailed() {
    const alias = storageAlias
    const failedIds = shownOnRows
      .filter((r) => tests.statuses[r.id] === 'error' || tests.statuses[r.id] === 'blocked')
      .map((r) => r.id)
    if (failedIds.length === 0) {
      showAlert('No failed models: every tested model passed, or nothing has been tested yet.')
      return
    }
    const preview = await api.autoDisableModels(alias, failedIds, true).catch(() => null)
    const alreadyOff = preview?.alreadyDisabled.length ?? 0
    const parts = [`Turn off ${preview?.disabled.length ?? failedIds.length} failed model(s)?`]
    if (alreadyOff > 0) parts.push(`${alreadyOff} already off.`)
    parts.push('They stop appearing in /v1/models and every model picker, and leave the combos they were in.')
    if (!confirm(parts.join(' '))) return
    try {
      const res = await api.autoDisableModels(alias, failedIds)
      if (tests.stopped) return
      await refreshModels()
      notifyCustomModelsChanged()
      clearSelection()
      const summary = [`${res.disabled.length} turned off`]
      if (res.alreadyDisabled.length > 0) summary.push(`${res.alreadyDisabled.length} already off`)
      showAlert(`${summary.join(', ')}.`)
    } catch (err) {
      showAlert(`Turning off failed models did not work: ${errorText(err)}`)
    }
  }

  // ── Add / edit ──
  let showAddCustomModelModal = $state(false)
  let editingModel = $state<CustomModelData | null>(null)

  function addModel() {
    editingModel = null
    showAddCustomModelModal = true
  }

  function editModel(row: ModelTableRow) {
    editingModel =
      customModels.find(
        (c) => c.id === row.id && (c.providerAlias === storageAlias || c.providerAlias === providerId),
      ) ?? null
    showAddCustomModelModal = !!editingModel
  }

  async function submitAddCustomModel(
    modelId: string,
    caps?: { vision?: boolean; reasoning?: boolean; jailbreak?: boolean },
    limits?: { contextWindow?: number; maxOutput?: number },
    modelType?: CustomModelType,
    extraBody?: Record<string, unknown>,
  ) {
    // The modal picks the kind; the id is only consulted for a caller that adds
    // a model without going through it.
    const kind = modelType ?? inferModelKind(modelId)
    try {
      if (editingModel) {
        const stored = editingModel
        const renamed = modelId !== stored.id
        if (renamed && customModels.some((c) => c.id === modelId && (c.type || 'llm') === (stored.type || 'llm'))) {
          showAlert(`A custom model "${modelId}" already exists`)
          return
        }
        // A rename is save-new then delete-old: the key embeds the id.
        await api.saveCustomModel(
          customModelKeyFor(storageAlias, modelId, stored.type),
          buildEditedRow({ ...stored, id: modelId }, {
            caps: { vision: false, reasoning: false, jailbreak: false, ...caps },
            contextWindow: limits?.contextWindow ?? 0,
            maxOutput: limits?.maxOutput ?? 0,
            extraBody,
          }),
        )
        if (renamed) {
          await api.deleteCustomModel(customModelKeyFor(storageAlias, stored.id, stored.type))
          await pruneDeletedFromDisabled([stored.id])
        }
      } else if (isCompatibleNode && rows.some((r) => r.id === modelId)) {
        showAlert('Model already exists for this provider.')
        return
      } else await api.saveCustomModel(customModelKeyFor(storageAlias, modelId, kind), {
        id: modelId,
        providerAlias: storageAlias,
        type: kind,
        ...(kind !== 'llm' ? {} : caps ? { caps } : {}),
        ...(limits?.contextWindow ? { contextWindow: limits.contextWindow } : {}),
        ...(limits?.maxOutput ? { maxOutput: limits.maxOutput } : {}),
        ...(extraBody ? { extraBody } : {}),
      })
      showAddCustomModelModal = false
      editingModel = null
      await refreshModels()
      notifyCustomModelsChanged()
    } catch (err) {
      showAlert(`Failed to save custom model: ${errorText(err)}`)
    }
  }

  async function handleBulkModelsSaved() {
    await refreshModels()
    notifyCustomModelsChanged()
  }

  // ── Capabilities, prices, thinking ──
  let capsEditorModel = $state('')
  let showCapsEditor = $state(false)
  let showPricing = $state(false)

  function editCaps(id: string) {
    capsEditorModel = id
    showCapsEditor = true
  }

  async function refreshModelCaps() {
    try {
      const data = await api.getModelCaps(providerId)
      modelCaps = { ...modelCaps, ...(data?.caps || {}) }
    } catch {
      // The edit already succeeded; the last known values stay.
    }
  }

  async function changeThinking(level: string) {
    const previous = thinkingLevel
    thinkingLevel = level
    const updated = { ...providerThinking }
    if (level && level !== 'auto') updated[providerId] = { mode: level }
    else delete updated[providerId]
    try {
      await api.updateSettings({ providerThinking: updated })
      providerThinking = updated
    } catch (err) {
      thinkingLevel = previous
      console.error('Error saving provider thinking:', err)
    }
  }

  // ── Import, sync, test all ──
  let staging: ReturnType<typeof ModelImportStaging> | undefined = $state()
  let importLoading = $state(false)
  let showTestDialog = $state(false)
  let batchRunning = $state<AbortController | null>(null)
  let batchProgress = $state('')
  let testableIds = $derived(shownOnRows.filter((r) => !r.media).map((r) => r.id))
  let selectedTestableIds = $derived(picked.filter((r) => !r.media && !disabledSet.has(r.id)).map((r) => r.id))

  function batchResult(result: BatchResult) {
    // Neither says anything about the model, so the last verdict stays.
    if (result.classification === 'skipped' || result.classification === 'inconclusive') return
    tests.set(
      result.modelId,
      result.ok ? 'ok' : result.classification === 'rate_limited' ? 'blocked' : 'error',
      result.ok ? null : result.message || result.classification,
      result.latencyMs,
    )
    tests.banner = formatCheckAllSummary(tests.statuses).message
  }

  let hasActiveConnection = $derived(providerConnections.some((c) => c.isActive !== 0))
  let modelActions = $derived(
    availableModelActions({
      providerId,
      isCompatibleNode,
      hasActiveConnection,
      hasCustomModelsUrl: providerConnections.some((c) => {
        const url = c.providerSpecificData?.modelsUrl
        return c.isActive !== 0 && typeof url === 'string' && url.trim().length > 0
      }),
      hasVisibleModels: enabledRows.length > 0,
      hasModels: rows.length > 0,
    }),
  )
  let canImport = $derived(isCompatibleNode || modelActions.canImport)

  let isSyncingModels = $state(false)
  let deprecations = $state.raw<Awaited<ReturnType<typeof loadDeprecations>>>({})
  let modelDeprecationCount = $derived(
    Object.values(deprecations).filter((d) => d.provider === ownProvider && enabledRows.some((m) => m.id === d.model)).length,
  )
  let latestModels = $state<Array<{ id: string; name?: string }>>([])
  let latestError = $state<string | null>(null)
  let suggestedNotAdded = $derived(
    suggestedModels.filter(
      (m) => !builtInModels.some((b) => b.id === m.id) && !providerCustomModels.some((c) => c.id === m.id),
    ),
  )

  async function handleAddLatestModel(id: string, name?: string) {
    try {
      await api.saveCustomModel(customModelKeyFor(storageAlias, id), {
        id,
        providerAlias: storageAlias,
        type: inferModelKind(id),
        ...(name ? { name } : {}),
      })
      latestModels = latestModels.filter((m) => m.id !== id)
      await refreshModels()
      notifyCustomModelsChanged()
    } catch (err) {
      showAlert(`Failed to add model: ${errorText(err)}`)
    }
  }

  async function reloadDeprecations() {
    const deps = await loadDeprecations()
    if (!tests.stopped) deprecations = deps
  }

  /** Refresh deprecation badges and list models discovered upstream. */
  async function handleSyncModels() {
    if (isSyncingModels) return
    isSyncingModels = true
    latestError = null
    latestModels = []
    try {
      const res = await api.syncProviderModels(providerId)
      if (tests.stopped) return
      await refreshDeprecations()
      await reloadDeprecations()
      if (tests.stopped) return
      latestModels = newCatalogModels(res.models || [], [
        ...builtInModels.map((m) => m.id),
        ...providerCustomModels.map((m) => m.id),
      ])
      if (latestModels.length === 0) latestError = 'Catalog is up to date. No new models found.'
      const messages: string[] = []
      if (res.revived > 0) messages.push(`${res.revived} model(s) are serving again and no longer marked Deprecated.`)
      if (latestModels.length > 0) messages.push(`${latestModels.length} new model(s) found.`)
      if (messages.length === 0) {
        messages.push('Models the provider no longer serves stay marked until a live request confirms they are gone.')
      }
      showAlert(`Sync complete. ${messages.join(' ')}`)
    } catch (err) {
      if (tests.stopped) return
      latestError = errorText(err)
      showAlert(`Model sync failed: ${errorText(err)}`)
    } finally {
      isSyncingModels = false
    }
  }

  onMount(() => {
    const unsubscribe = subscribeDeprecations(reloadDeprecations)
    void reloadDeprecations()
    return unsubscribe
  })

  let summary = $derived(tests.banner ? formatCheckAllSummary(tests.statuses) : null)
  let blockedRows = $derived.by(() => {
    if (!tests.banner) return []
    const blocked = new Set(getBlockedModelIds(tests.statuses))
    return shownOnRows.filter((r) => blocked.has(r.id))
  })

  const thClass = 'z-10 bg-surface px-2 py-1.5 font-semibold md:sticky md:top-[calc(var(--head)-1.5rem)] lg:top-[calc(var(--head)-2rem)]'
</script>

<div class="rounded-panel border border-border-subtle bg-surface p-3 sm:p-6" style="--head:{headHeight}px">
  <div class="z-20 bg-surface pb-2 md:sticky md:-top-6 md:pt-2 lg:-top-8" bind:clientHeight={headHeight}>
    <div class="flex flex-wrap items-center justify-between gap-2">
      <div class="flex min-w-0 flex-wrap items-center gap-2">
        <h2 class="text-lg font-semibold">Models</h2>
        {#if loaded && rows.length > 0}
          <span class="text-xs text-text-muted">{rows.length}, {enabledRows.length === rows.length ? 'all on' : `${enabledRows.length} on`}</span>
        {/if}
        {#if modelDeprecationCount > 0}
          <span class="inline-flex items-center gap-1 rounded border border-warning/25 bg-warning/10 px-2 py-0.5 text-2xs font-medium text-warning" title="These models were retired by the provider and cannot serve a request">
            <span class="material-symbols-outlined text-[13px] leading-none" aria-hidden="true">error</span>
            {modelDeprecationCount} deprecated
          </span>
        {/if}
      </div>
      <div class="flex items-center gap-2">
        {#if !phone}
          <Button size="sm" variant="outline" icon="science" disabled={testableIds.length === 0} onclick={() => (showTestDialog = true)}>Test all</Button>
        {/if}
        <Button size="sm" variant="outline" icon="add" onclick={addModel}>{phone ? 'Add' : 'Add model'}</Button>
        <ModelPageMenu
          {providerId}
          {phone}
          {plain}
          {filtered}
          busy={!!tests.progress || removing}
          shownOn={shownOnRows.length}
          shownOff={shown.length - shownOnRows.length}
          {shownImported}
          testable={testableIds.length}
          {canImport}
          canImportFree={isCompatibleNode}
          importDisabled={importLoading || !hasActiveConnection}
          canSync={modelActions.canSync}
          syncing={isSyncingModels}
          sorts={SORTS}
          sort={filter.sort}
          thinkingLevels={providerThinkingLevels}
          {thinkingLevel}
          onTestAll={() => (showTestDialog = true)}
          onSort={(sort) => setFilter({ ...filter, sort })}
          onThinking={changeThinking}
          onSelectModels={() => startSelecting()}
          onImport={(freeOnly) => staging?.open(freeOnly)}
          onSync={handleSyncModels}
          onPrices={() => (showPricing = true)}
          onTurnOffFailed={turnOffFailed}
          onTurnOn={() => turnOn(shown.map((r) => r.id))}
          onTurnOff={() => turnOff(shownOnRows.map((r) => r.id), `Turn off ${shownOnRows.length} model(s)?`)}
          onRemoveImported={removeImported}
        />
      </div>
    </div>
    <div class="mt-2 flex items-center gap-2 empty:hidden">
      {#if !plain && rows.length > 0}
        <div class="min-w-0 flex-1">
          <ModelSearchBar value={filter.query} onSearch={(query) => setFilter({ ...filter, query })} />
        </div>
        <ModelFilterChips {filter} onChange={setFilter} {availableCaps} shown={shown.length} />
        <select
          aria-label="Order"
          value={filter.sort}
          onchange={(e) => setFilter({ ...filter, sort: e.currentTarget.value as SortMode })}
          class="hidden h-8 max-w-40 rounded-control border border-field bg-surface px-2 text-xs text-text-main md:block"
        >
          {#each SORTS as [mode, label] (mode)}
            <option value={mode}>{label}</option>
          {/each}
        </select>
      {/if}
      {#if providerThinkingLevels && !phone}
        <select
          aria-label="Provider thinking mode"
          title="Sets the per-provider thinking override, and adds a (level) suffix to copied ids when supported"
          value={thinkingLevel}
          onchange={(e) => changeThinking(e.currentTarget.value)}
          class="h-8 rounded-control border border-field bg-surface px-2 text-xs text-text-main"
        >
          {#each providerThinkingLevels as opt (opt)}
            <option value={opt}>Thinking: {formatThinkingOptionLabel(opt)}</option>
          {/each}
        </select>
      {/if}
    </div>
    {#if !plain && (picked.length > 0 || (phone && selecting))}
      <div class="mt-2">
        <ModelBatchBar
          count={picked.length}
          busy={!!tests.progress}
          canDisable={picked.some((r) => !disabledSet.has(r.id))}
          canEnable={picked.some((r) => disabledSet.has(r.id))}
          canDelete={picked.some((r) => r.source !== 'registry')}
          onAll={() => selectAll(true)}
          onTest={() => sweep(picked)}
          onDisable={() => turnOff(picked.map((r) => r.id), `Turn off ${picked.length} selected model(s)? They stop appearing in this provider's model list.`)}
          onEnable={() => turnOn(picked.map((r) => r.id))}
          onDelete={deleteSelected}
          onClear={clearSelection}
        />
      </div>
    {/if}
  </div>

  {#if tests.progress || batchRunning || importLoading || isSyncingModels}
    <div role="status" class="mb-2 flex flex-wrap items-center gap-2 text-xs text-text-muted">
      {#if tests.progress}<span>Checking models ({tests.progress.done}/{tests.progress.total}).</span>{/if}
      {#if batchRunning}
        <span>Testing: {batchProgress}.</span>
        <Button size="sm" variant="ghost" icon="stop" onclick={() => batchRunning?.abort()}>Stop test</Button>
      {/if}
      {#if importLoading}<span>Fetching the model catalog.</span>{/if}
      {#if isSyncingModels}<span>Syncing models.</span>{/if}
    </div>
  {/if}

  {#if requestDetailsOff && Object.values(tests.statuses).includes('ok')}
    <p class="mb-2 text-xs text-text-muted" data-testid="last-failed-off">
      Request details are off, so a passed test here does not change when a later request to the model fails. Turn on
      "Enable Observability" in <a href="/dashboard/profile" class="underline">Settings</a> to see "Last failed".
    </p>
  {/if}

  {#if tests.banner}
    {@const blocked = summary?.severity === 'blocked'}
    <div role="alert" class="mb-2 flex items-center gap-2 rounded-control border p-2 text-xs {blocked ? 'border-amber-500/30 bg-amber-500/10 text-amber-700 dark:text-amber-400' : 'border-red-500/30 bg-red-500/10 text-red-700 dark:text-red-400'}">
      <span class="material-symbols-outlined text-base" aria-hidden="true">{blocked ? 'schedule' : 'error'}</span>
      <span class="min-w-0 flex-1 break-words font-medium">{tests.banner}</span>
      {#if blockedRows.length > 0}
        <Button size="sm" variant="ghost" disabled={!!tests.progress} onclick={() => sweep(blockedRows)}>Retry blocked ({blockedRows.length})</Button>
      {/if}
      <button type="button" aria-label="Dismiss" class="inline-flex size-10 shrink-0 cursor-pointer items-center justify-center sm:size-7" onclick={() => (tests.banner = null)}>
        <span class="material-symbols-outlined text-sm" aria-hidden="true">close</span>
      </button>
    </div>
  {/if}

  {@render freePiBanner?.()}
  {@render freebuffBanner?.(enabledRows.filter((r) => !r.media).map((r) => ({ id: r.id, name: r.name ?? r.id })))}

  {#if !loaded}
    <div role="status" aria-label="Loading models" class="rounded-control border border-border-subtle">
      {#each [1, 2, 3, 4, 5] as n (n)}
        <div class="flex h-10 animate-pulse items-center gap-6 border-b border-border-subtle px-3 last:border-b-0">
          <span class="h-2 w-2/5 rounded bg-surface-3"></span>
          <span class="h-2 w-16 rounded bg-surface-3"></span>
          <span class="h-2 w-24 rounded bg-surface-3"></span>
        </div>
      {/each}
    </div>
  {:else if loadError}
    <div role="alert" class="rounded-control border border-red-500/30 p-4 text-sm">
      <p class="font-semibold">Models did not load</p>
      <p class="mb-3 text-xs text-text-muted">{loadError}</p>
      <Button size="sm" variant="outline" icon="refresh" onclick={() => { loaded = false; void loadModels() }}>Try again</Button>
    </div>
  {:else if rows.length === 0}
    <div class="rounded-control border border-border-subtle p-4 text-sm">
      <p class="font-semibold">No models yet</p>
      <p class="mb-3 text-xs text-text-muted">
        {#if isCompatibleNode}
          Import the {isAnthropicCompatibleNode ? 'Anthropic' : 'OpenAI'}-compatible model list from this endpoint, or add a model by its id.
          {#if !hasActiveConnection}Add a connection to enable importing.{/if}
        {:else}
          Add a model by its id.
        {/if}
      </p>
      {#if canImport}
        <Button size="sm" variant="outline" icon="download" disabled={importLoading || !hasActiveConnection} onclick={() => staging?.open(false)}>Import models</Button>
      {/if}
    </div>
  {:else if shown.length === 0}
    <div class="rounded-control border border-border-subtle p-4 text-sm">
      <p class="font-semibold">No model matches the current search and filter</p>
      <p class="mb-3 text-xs text-text-muted">Search looks at ids and names.</p>
      <Button size="sm" variant="outline" onclick={() => setFilter({ ...EMPTY_MODEL_LIST_FILTER, sort: filter.sort })}>Clear search and filter</Button>
    </div>
  {:else}
    <table class="w-full table-fixed border-collapse border border-border-subtle text-left text-xs" aria-label="Models">
      {#if !plain}
        <thead class="hidden text-2xs text-text-muted md:table-header-group">
          <tr>
            <th scope="col" class="{thClass} w-8">
              <input
                type="checkbox"
                checked={allPicked}
                indeterminate={picked.length > 0 && !allPicked}
                onchange={() => selectAll(!allPicked)}
                class="size-3.5 cursor-pointer accent-brand-500"
                aria-label="Select all shown models"
              />
            </th>
            <th scope="col" class="{thClass} truncate">Model id <span class="font-normal">copied as {displayAlias}/…</span></th>
            <th scope="col" class="{thClass} hidden w-44 min-[1400px]:table-cell">Name</th>
            {#if columns.context}<th scope="col" class="{thClass} hidden w-20 text-right lg:table-cell">Context</th>{/if}
            {#if columns.price}<th scope="col" class="{thClass} hidden w-28 text-right xl:table-cell">$ in / out</th>{/if}
            <th scope="col" class="{thClass} hidden w-40 xl:table-cell">Can use</th>
            <th scope="col" class="{thClass} w-24">Last test</th>
            <th scope="col" class="{thClass} w-36 text-right">On</th>
          </tr>
        </thead>
      {/if}
      <tbody>
        {#each shown as row (row.id)}
          {@const level = thinkingSuffix(row)}
          <ModelRow
            {row}
            provider={providerId}
            {level}
            fullId={fullId(row, level)}
            status={tests.statuses[row.id]}
            error={tests.errors[row.id]}
            latency={tests.latency[row.id]}
            off={disabledSet.has(row.id)}
            selected={selected.has(row.id)}
            staleAt={staleAt(row.id)}
            activeSession={checkIsActiveSession(row.id)}
            copied={copiedModelId === row.id}
            showContext={columns.context}
            showPrice={columns.price}
            {dense}
            {plain}
            {phone}
            {selecting}
            onSelect={toggleSelected}
            onStartSelecting={startSelecting}
            onCopy={copyModelId}
            onTest={testRow}
            onToggle={toggleModel}
            onCaps={editCaps}
            onEdit={editModel}
            onDelete={deleteModel}
          />
        {/each}
      </tbody>
    </table>
  {/if}

  {#if orphanOff.length > 0}
    <div class="mt-3 flex flex-wrap items-center gap-2 text-xs text-text-muted">
      <span>Off and not in this list:</span>
      {#each orphanOff as id (id)}
        <Button size="sm" variant="outline" title="Turn on {id}" onclick={() => turnOn([id])}>Turn on {id}</Button>
      {/each}
    </div>
  {/if}

  {#if latestModels.length > 0}
    <div class="mt-3 rounded-control border border-border bg-surface-2 p-3">
      <p class="mb-2 text-xs text-text-muted">{latestModels.length} new model(s) not yet added:</p>
      <ul class="flex flex-col gap-1.5">
        {#each latestModels as m (m.id)}
          <li class="flex items-center gap-2">
            <code class="min-w-0 flex-1 break-all font-mono text-xs">{m.id}</code>
            <Button size="sm" variant="outline" icon="add" onclick={() => handleAddLatestModel(m.id, m.name)}>Add</Button>
          </li>
        {/each}
      </ul>
    </div>
  {:else if latestError}
    <p class="mt-3 text-xs text-text-muted">{latestError}</p>
  {/if}

  {#if suggestedNotAdded.length > 0}
    <div class="mt-3">
      <p class="mb-2 text-xs text-text-muted">Suggested free models (≥200k context):</p>
      <div class="flex flex-wrap gap-2">
        {#each suggestedNotAdded as m (m.id)}
          <Button
            size="sm"
            variant="outline"
            icon="add"
            title={m.contextLength ? `${m.name || m.id}, ${Math.round(m.contextLength / 1000)}k context` : (m.name || m.id)}
            onclick={() => submitAddCustomModel(m.id)}
          >{m.id.split('/').pop()}</Button>
        {/each}
      </div>
    </div>
  {/if}
</div>

<ModelImportStaging
  bind:this={staging}
  bind:loading={importLoading}
  {storageAlias}
  {displayAlias}
  connections={providerConnections}
  {rows}
  customIds={providerCustomModels.map((c) => c.id)}
  builtInIds={builtInModels.map((b) => b.id)}
  onChanged={refreshModels}
  onRemoved={pruneDeletedFromDisabled}
  onNotice={showAlert}
/>

<ModelBatchTestPanel
  isOpen={showTestDialog}
  onClose={() => (showTestDialog = false)}
  {providerId}
  connections={providerConnections}
  noAuth={providerCatalog().find((p) => p.id === providerId)?.noAuth === true}
  modelIds={testableIds}
  selectedIds={selectedTestableIds}
  onResult={batchResult}
  onHidden={refreshModels}
  bind:running={batchRunning}
  bind:progress={batchProgress}
/>

<PricingEditorModal
  isOpen={showPricing}
  {providerId}
  modelIds={shown.filter((r) => !r.media).map((r) => r.id)}
  onClose={() => {
    showPricing = false
    void loadPrices()
  }}
/>

<AddCustomModelModal
  isOpen={showAddCustomModelModal}
  providerAlias={storageAlias}
  editing={editingModel}
  onClose={() => {
    showAddCustomModelModal = false
    editingModel = null
  }}
  onSave={submitAddCustomModel}
  onBulkSaved={handleBulkModelsSaved}
/>

<ModelCapsEditorModal
  isOpen={showCapsEditor}
  {providerId}
  model={capsEditorModel}
  onClose={() => (showCapsEditor = false)}
  onSaved={refreshModelCaps}
/>

<Modal isOpen={alertMessage !== ''} onClose={() => (alertMessage = '')} title="Notice" icon="info" size="sm">
  <p class="whitespace-pre-line text-sm text-text-muted">{alertMessage}</p>
  {#snippet footer()}
    <Button variant="primary" onclick={() => (alertMessage = '')}>OK</Button>
  {/snippet}
</Modal>
