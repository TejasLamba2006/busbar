<script lang="ts">
  // The "Import from /models" staging panel: the fetched catalog lives here, not
  // in the model list, until the operator adds a model.
  import { api, type ProviderConnection } from '../../api/client'
  import { inferModelKind, customModelKeyFor } from '../../lib/modelKindInference'
  import { notifyCustomModelsChanged } from '../../lib/customModels'
  import { parseModelTestVerdict, type ModelTestStatus } from './modelCheckAll'
  import { buildImportPreviewActiveIds, type ImportPreviewModel } from './modelImportPreview'
  import ModelImportPreview from './ModelImportPreview.svelte'

  interface Props {
    storageAlias: string
    displayAlias: string
    connections: ProviderConnection[]
    /** Rows already in the list, so the panel can mark them added and remove them. */
    rows: Array<{ id: string; source: string; alias?: string; kind?: string }>
    customIds: string[]
    builtInIds: string[]
    onChanged: () => Promise<void>
    onRemoved: (ids: string[]) => Promise<void>
    onNotice: (message: string) => void
    loading?: boolean
  }
  let {
    storageAlias,
    displayAlias,
    connections,
    rows,
    customIds,
    builtInIds,
    onChanged,
    onRemoved,
    onNotice,
    loading = $bindable(false),
  }: Props = $props()

  // Each probe is a real completion that spends quota.
  const TEST_CONCURRENCY = 2

  let show = $state(false)
  let models = $state<ImportPreviewModel[]>([])
  let search = $state('')
  let activeIds = $derived(buildImportPreviewActiveIds(rows.map((r) => r.id), customIds, builtInIds))
  let testStatuses = $state<Record<string, ModelTestStatus>>({})
  let testErrors = $state<Record<string, string | null>>({})
  let testLatency = $state<Record<string, number | undefined>>({})
  let testing = $state(false)
  let destroyed = false
  $effect(() => () => {
    destroyed = true
  })

  function close() {
    show = false
    search = ''
    models = []
    testStatuses = {}
    testErrors = {}
    testLatency = {}
    testing = false
  }

  // Mirrors providers.IsFreeTierModel (internal/providers/registry_models.go).
  function isFreeTierModelId(id: string): boolean {
    return id.endsWith(':free') || id.endsWith('/free') || id.endsWith('-free')
  }

  export async function open(freeOnly = false) {
    if (loading) return
    const active = connections.find((c) => c.isActive !== 0)
    if (!active) {
      onNotice('Add an active connection first to fetch models.')
      return
    }
    // Open first, fill second: a large catalogue takes seconds to arrive.
    loading = true
    show = true
    try {
      const res = await api.getConnectionModels(active.id)
      if (destroyed) return
      const fetched = res.models || []
      if (fetched.length === 0) {
        close()
        onNotice('No models returned from /models.')
        return
      }
      const list: ImportPreviewModel[] = []
      for (const m of fetched) {
        const modelId = typeof m === 'string' ? m : (m.id || m.name || m.model || '')
        if (!modelId) continue
        const providerFree =
          typeof m === 'object' && m !== null && 'isFree' in m && m.isFree === true
        if (freeOnly && !isFreeTierModelId(modelId) && !providerFree) continue
        let caps =
          typeof m === 'object' && m !== null && 'capabilities' in m && m.capabilities
            ? ({ ...(m.capabilities as { vision?: boolean; reasoning?: boolean; free?: boolean }) })
            : undefined
        // Qoder does not suffix free models with "-free"; its catalog carries
        // an is_free flag instead. Carry it into caps so the staged add writes
        // the flag /api/models/caps uses for the Free badge.
        if (providerFree) {
          if (caps) caps.free = true
          else caps = { free: true }
        }
        const obj = typeof m === 'object' && m !== null ? m : ({} as Record<string, unknown>)
        const ctxLen =
          typeof obj.context_length === 'number' ? obj.context_length
          : typeof obj.contextLength === 'number' ? obj.contextLength
          : undefined
        const maxOut =
          typeof obj.max_completion_tokens === 'number' ? obj.max_completion_tokens
          : typeof obj.maxOutputTokens === 'number' ? obj.maxOutputTokens
          : undefined
        list.push({
          id: modelId,
          contextWindow: ctxLen || undefined,
          maxOutput: maxOut || undefined,
          ...(caps ? { caps } : {}),
        })
      }
      list.sort((a, b) => a.id.localeCompare(b.id, undefined, { sensitivity: 'base' }))
      models = list
    } catch (err) {
      close()
      onNotice(err instanceof Error ? err.message : 'Failed to fetch models')
    } finally {
      loading = false
    }
  }

  // The kind is inferred from the id, and the endpoint-reported limits travel
  // with the row so /v1/models keeps publishing them.
  async function add(modelId: string) {
    const meta = models.find((m) => m.id === modelId)
    try {
      await api.saveCustomModel(customModelKeyFor(storageAlias, modelId), {
        id: modelId,
        providerAlias: storageAlias,
        type: inferModelKind(modelId),
        ...(meta?.caps ? { caps: meta.caps } : {}),
        ...(meta?.contextWindow ? { contextWindow: meta.contextWindow } : {}),
        ...(meta?.maxOutput ? { maxOutput: meta.maxOutput } : {}),
      })
      await onChanged()
      notifyCustomModelsChanged()
    } catch (err) {
      onNotice(err instanceof Error ? err.message : 'Failed to add model')
    }
  }

  function deleteRow(id: string) {
    const row = rows.find((r) => r.id === id)
    return row?.source === 'legacyAlias' && row.alias
      ? api.deleteModelAlias(row.alias)
      : api.deleteCustomModel(customModelKeyFor(storageAlias, id, row?.kind))
  }

  async function remove(modelId: string) {
    const custom = rows.find((r) => r.id === modelId)?.source !== 'legacyAlias'
    try {
      await deleteRow(modelId)
      if (custom) await onRemoved([modelId])
      await onChanged()
      notifyCustomModelsChanged()
    } catch (err) {
      onNotice(`Failed to remove model: ${err instanceof Error ? err.message : String(err)}`)
    }
  }

  // One request for the whole list, so a refused id cannot stop the ones after it.
  async function addAll(modelIds: string[]) {
    if (loading || modelIds.length === 0) return
    loading = true
    try {
      const byId = new Map(models.map((m) => [m.id, m]))
      const out = await api.saveCustomModelsBulk({
        providerAlias: storageAlias,
        models: modelIds.map((id) => {
          const meta = byId.get(id)
          return {
            id,
            type: inferModelKind(id),
            ...(meta?.caps?.vision ? { vision: true } : {}),
            ...(meta?.caps?.reasoning ? { reasoning: true } : {}),
            ...(meta?.contextWindow ? { contextWindow: meta.contextWindow } : {}),
            ...(meta?.maxOutput ? { maxOutput: meta.maxOutput } : {}),
          }
        }),
      })
      await onChanged()
      notifyCustomModelsChanged()
      if (out.skipped.length > 0) {
        onNotice(
          `Added ${out.added.length} of ${modelIds.length}.\n\nNot added:\n` +
            out.skipped.map((s) => `${s.id}: ${s.reason}`).join('\n'),
        )
      }
    } catch (err) {
      onNotice(err instanceof Error ? err.message : 'Failed to add models')
    } finally {
      loading = false
    }
  }

  async function removeAll(modelIds: string[]) {
    if (loading || modelIds.length === 0) return
    if (!confirm(`Remove ${modelIds.length} model(s) from ${displayAlias}? This cannot be undone.`)) return
    loading = true
    const failures: string[] = []
    const custom = rows.filter((r) => r.source === 'custom' && modelIds.includes(r.id)).map((r) => r.id)
    try {
      for (const id of modelIds) {
        try {
          await deleteRow(id)
        } catch (err) {
          failures.push(`${id}: ${err instanceof Error ? err.message : String(err)}`)
        }
      }
      await onRemoved(custom)
      await onChanged()
      notifyCustomModelsChanged()
      if (failures.length > 0) {
        onNotice(`Removed ${modelIds.length - failures.length} of ${modelIds.length}.\n\nNot removed:\n` + failures.join('\n'))
      }
    } finally {
      loading = false
    }
  }

  // The verdict lives here so it survives a model moving between added and not.
  async function test(modelId: string) {
    if (testStatuses[modelId] === 'testing') return
    testStatuses[modelId] = 'testing'
    testErrors[modelId] = null
    try {
      const res = await api.testModel(`${storageAlias}/${modelId}`)
      if (res.latencyMs !== undefined) testLatency[modelId] = res.latencyMs
      const verdict = parseModelTestVerdict(res)
      testStatuses[modelId] = verdict.status
      testErrors[modelId] = verdict.error
    } catch (err) {
      testStatuses[modelId] = 'error'
      testErrors[modelId] = err instanceof Error ? err.message : 'Model test failed'
    }
  }

  async function testSelected(modelIds: string[]) {
    if (testing || modelIds.length === 0) return
    testing = true
    try {
      let cursor = 0
      const workers = Array.from({ length: Math.min(TEST_CONCURRENCY, modelIds.length) }, async () => {
        while (cursor < modelIds.length && !destroyed) await test(modelIds[cursor++])
      })
      await Promise.allSettled(workers)
    } finally {
      testing = false
    }
  }
</script>

{#if show}
  <ModelImportPreview
    {models}
    {activeIds}
    {search}
    busy={loading}
    {testStatuses}
    {testErrors}
    {testLatency}
    onSearch={(q) => (search = q)}
    onAdd={add}
    onRemove={remove}
    onTest={test}
    onAddAll={addAll}
    onRemoveAll={removeAll}
    onTestSelected={testSelected}
    {testing}
    onClose={close}
  />
{/if}
