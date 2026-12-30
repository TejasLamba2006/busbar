<script lang="ts">
  import { api } from '../../api/client'
  import Badge from '../../lib/ui/Badge.svelte'
  import Card from '../../lib/ui/Card.svelte'
  import Skeleton from '../Skeleton.svelte'

  interface Props {
    providerId: string
  }

  let { providerId }: Props = $props()

  const NONE_PROXY_POOL_VALUE = '__none__'
  const STRATEGIES = [
    { value: 'none', label: 'None (single pool)' },
    { value: 'round-robin', label: 'Round-robin' },
    { value: 'random', label: 'Random' },
  ]

  let proxyPools = $state<Array<{ id: string; name: string }>>([])
  let loaded = $state(false)
  let loading = $state(false)
  let error = $state('')
  let showSkeleton = $state(false)
  let retry = $state(0)
  let proxyPoolId = $state(NONE_PROXY_POOL_VALUE)
  let rotateStrategy = $state('none')
  let saving = $state(false)
  let savedFlash = $state(false)

  $effect(() => {
    void retry
    let current = true
    loading = true
    error = ''
    const timer = loaded ? undefined : setTimeout(() => (showSkeleton = true), 150)
    Promise.all([
      api.getProxyPools ? api.getProxyPools() : fetch('/api/proxy-pools?isActive=true').then(async (response) => {
        if (!response.ok) throw new Error(`HTTP ${response.status}`)
        return response.json()
      }),
      api.getSettings(),
    ]).then(([poolData, settingsData]) => {
      if (!current) return
      proxyPools = Array.isArray(poolData) ? poolData : poolData.proxyPools || []
      const override = (settingsData?.providerStrategies || {})[providerId] || {}
      proxyPoolId = override.proxyPoolId || NONE_PROXY_POOL_VALUE
      rotateStrategy = override.rotateStrategy || 'none'
      loaded = true
    }).catch((err: unknown) => {
      if (current) error = err instanceof Error ? err.message : 'Failed to load proxy settings'
    }).finally(() => {
      if (!current) return
      loading = false
      showSkeleton = false
      if (timer !== undefined) clearTimeout(timer)
    })
    return () => {
      current = false
      if (timer !== undefined) clearTimeout(timer)
    }
  })

  async function save(poolId: string, strategy: string) {
    if (saving || loading) return
    saving = true
    try {
      const res = await fetch('/api/settings', { cache: 'no-store' })
      const data = res.ok ? await res.json() : {}
      const current = data.providerStrategies || {}
      const override = { ...(current[providerId] || {}) }
      if (poolId === NONE_PROXY_POOL_VALUE) delete override.proxyPoolId
      else override.proxyPoolId = poolId
      if (strategy === 'none') delete override.rotateStrategy
      else override.rotateStrategy = strategy
      const updated = { ...current }
      if (Object.keys(override).length === 0) delete updated[providerId]
      else updated[providerId] = override
      await fetch('/api/settings', {
        method: 'PATCH',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ providerStrategies: updated }),
      })
      savedFlash = true
      setTimeout(() => { savedFlash = false }, 1500)
    } catch (e) {
      console.error('Save proxy config error:', e)
    } finally {
      saving = false
    }
  }

  function handlePoolChange(newPoolId: string) {
    if (saving || loading) return
    proxyPoolId = newPoolId
    save(newPoolId, rotateStrategy)
  }

  function handleStrategyChange(newStrategy: string) {
    if (saving || loading) return
    rotateStrategy = newStrategy
    save(proxyPoolId, newStrategy)
  }

  let canRotate = $derived(proxyPools.length >= 2)
  let isRotation = $derived(rotateStrategy !== 'none')
</script>

<Card>
  {#if showSkeleton && !loaded}
    <Skeleton variant="lines" rows={4} />
  {:else if error}
    <p class="mb-3 text-xs text-danger" role="alert">Proxy settings failed to load: {error} <button type="button" class="underline" disabled={loading} onclick={() => (retry += 1)}>Retry</button></p>
  {/if}
  <div class="flex items-center gap-3 mb-4">
    <span class="material-symbols-outlined text-text-muted text-[20px]">lock_open</span>
    <div class="flex-1">
      <p class="text-sm font-medium text-text-main">No authentication required</p>
      <p class="text-xs text-text-muted">This provider is ready to use. Optionally route requests through a proxy pool to bypass IP-based limits.</p>
    </div>
    {#if savedFlash}
      <Badge variant="success" size="sm">Saved</Badge>
    {/if}
  </div>

  <div class="flex flex-col gap-1.5 mb-4">
    <label for="no-auth-proxy-pool" class="text-sm font-medium text-text-main">Proxy Pool</label>
    <select
      id="no-auth-proxy-pool"
      value={proxyPoolId}
      onchange={(e) => handlePoolChange(e.currentTarget.value)}
      disabled={saving || loading || isRotation}
      class="py-2 px-3 text-sm text-text-main bg-surface rounded-control transition disabled:opacity-50 border border-field bg-surface"
    >
      <option value={NONE_PROXY_POOL_VALUE}>None (direct)</option>
      {#each proxyPools as pool}
        <option value={pool.id}>{pool.name}</option>
      {/each}
    </select>
    {#if isRotation}
      <p class="text-xs text-text-muted">Pool selector is ignored when rotation is active. All active pools are used.</p>
    {/if}
  </div>

  <div class="flex flex-col gap-2">
    <label for="no-auth-rotation-strategy" class="text-sm font-medium text-text-main">Rotation Strategy</label>
    <select
      id="no-auth-rotation-strategy"
      value={rotateStrategy}
      onchange={(e) => handleStrategyChange(e.currentTarget.value)}
      disabled={saving || loading}
      class="py-2 px-3 text-sm text-text-main bg-surface rounded-control transition disabled:opacity-50 border border-field bg-surface"
    >
      {#each STRATEGIES as s}
        <option value={s.value} disabled={s.value !== 'none' && !canRotate}>
          {s.label}
        </option>
      {/each}
    </select>
    <p class="text-xs text-text-muted">
      {#if !canRotate}
        Need at least 2 active proxy pools for rotation.
      {:else if isRotation}
        {#if rotateStrategy === 'round-robin'}
          Rotating through all {proxyPools.length} active pools in order. State is in-memory (resets on restart).
        {:else}
          Picking a random pool from {proxyPools.length} active pools each request.
        {/if}
      {:else}
        Uses the selected pool above. Set to Round-robin or Random to rotate across all active pools.
      {/if}
    </p>
  </div>
</Card>
