<script lang="ts">
  import { BRAND } from '../../lib/brand'
  import { onMount } from 'svelte'
  import type { ActiveRequestItem } from './types'
  import ProviderIcon from '../connections/ProviderIcon.svelte'

  interface ProviderNodeItem {
    id: string
    name: string
    color?: string
    type?: string
    alias?: string
  }

  interface Props {
    providers?: ProviderNodeItem[]
    activeRequests?: ActiveRequestItem[]
    pulseProvider?: string
    lastProvider?: string
    errorProvider?: string
    onRefresh?: () => void
  }

  let {
    providers = [],
    activeRequests = [],
    pulseProvider = '',
    lastProvider = '',
    errorProvider = '',
  }: Props = $props()

  // Upstream parity (#4615): an empty list renders an empty state, it does not
  // fall back to a hardcoded free-provider roster. Those nodes have no
  // connection behind them, and upstream #4615 exists precisely because
  // drawing them unconditionally made an idle map look busy — so a catalog
  // fallback here would re-introduce the very bug that PR removed, on the one
  // screen where nothing is actually in use.
  let displayProviders = $derived(providers)

  let activeProviderIds = $derived.by(() => {
    const set = new Set<string>()
    for (const r of activeRequests) {
      const p = r.provider?.toLowerCase().trim()
      if (p) set.add(p)
    }
    return set
  })

  let hasPulse = $derived(Boolean(pulseProvider))
  let activeCount = $derived(
    Math.max(activeRequests.reduce((sum, r) => sum + (r.count || 1), 0), hasPulse ? 1 : 0)
  )
  // Container sizing and fitView state
  let containerEl = $state<HTMLDivElement | null>(null)
  let containerWidth = $state(800)
  let containerHeight = $state(480)

  // Zoom & Pan transforms
  let zoom = $state(0.85)
  let panX = $state(0)
  let panY = $state(0)
  let isDragging = $state(false)
  let dragStart = { x: 0, y: 0 }

  // The map is a busbar: one copper rail, and a feeder strip per provider on
  // alternating sides.
  const PITCH = 60
  const CONTROLS_HEIGHT = 48
  // Narrow cards get narrower nodes and shorter feeders, so names stay readable.
  let nodeX = $derived(containerWidth < 560 ? 105 : 250)
  let nodeWidth = $derived(containerWidth < 560 ? 130 : 200)
  let geometry = $derived.by(() => {
    const rows = Math.ceil(displayProviders.length / 2)
    const railHeight = Math.max(rows, 2) * PITCH + 24

    const nodes = displayProviders.map((p, idx) => {
      const side = idx % 2 === 0 ? -1 : 1
      const x = side * nodeX
      const y = (Math.floor(idx / 2) - (rows - 1) / 2) * PITCH

      const pid = p.id.toLowerCase().trim()
      const pname = (p.name || '').toLowerCase().trim()
      const palias = (p.alias || '').toLowerCase().trim()
      const isProviderMatch = (target: string) => {
        if (!target) return false
        const t = target.toLowerCase().trim()
        return t === pid || t === pname || (Boolean(palias) && t === palias)
      }

      const isActive =
        activeProviderIds.has(pid) ||
        activeProviderIds.has(pname) ||
        (Boolean(palias) && activeProviderIds.has(palias)) ||
        (hasPulse && isProviderMatch(pulseProvider))
      const isLast = !isActive && Boolean(lastProvider) && isProviderMatch(lastProvider)
      const isError = !isActive && Boolean(errorProvider) && isProviderMatch(errorProvider)
      return {
        ...p,
        x,
        y,
        isActive,
        isLast,
        isError,
        side,
      }
    })

    return { railHeight, nodes }
  })

  function fitView() {
    if (!containerWidth || !containerHeight) return
    const requiredWidth = 2 * nodeX + nodeWidth
    const requiredHeight = geometry.railHeight + 48
    const scaleX = (containerWidth - 16) / requiredWidth
    const scaleY = (containerHeight - CONTROLS_HEIGHT) / requiredHeight
    zoom = Math.min(1.05, Math.max(0.15, Math.min(scaleX, scaleY)))
    panX = 0
    // Centred in what the zoom controls leave free, a little low for the rail's label.
    panY = zoom * 15 - CONTROLS_HEIGHT / 2
  }

  let prevNodeCount = 0
  $effect(() => {
    const count = geometry.nodes.length
    if (count !== prevNodeCount) {
      prevNodeCount = count
      fitView()
    }
  })
  function handlePointerDown(e: PointerEvent) {
    if ((e.target as HTMLElement).closest('button')) return
    isDragging = true
    dragStart = { x: e.clientX - panX, y: e.clientY - panY }
    ;(e.currentTarget as HTMLElement).setPointerCapture(e.pointerId)
  }

  function handlePointerMove(e: PointerEvent) {
    if (!isDragging) return
    panX = e.clientX - dragStart.x
    panY = e.clientY - dragStart.y
  }

  function handlePointerUp(e: PointerEvent) {
    if (isDragging) {
      isDragging = false
      try {
        ;(e.currentTarget as HTMLElement).releasePointerCapture(e.pointerId)
      } catch {}
    }
  }

  function handleWheel(e: WheelEvent) {
    e.preventDefault()
    const zoomFactor = e.deltaY < 0 ? 1.08 : 0.92
    zoom = Math.min(2.2, Math.max(0.25, zoom * zoomFactor))
  }

  onMount(() => {
    if (!containerEl) return
    const observer = new ResizeObserver((entries) => {
      for (const entry of entries) {
        containerWidth = entry.contentRect.width || 800
        containerHeight = entry.contentRect.height || 480
        fitView()
      }
    })
    observer.observe(containerEl)
    fitView()
    return () => observer.disconnect()
  })
</script>

<div
  bind:this={containerEl}
  role="region"
  aria-label="Provider topology map"
  class="h-[320px] w-full min-w-0 rounded-panel border border-border-subtle bg-surface sm:h-[480px] relative overflow-hidden select-none cursor-grab active:cursor-grabbing"
  onpointerdown={handlePointerDown}
  onpointermove={handlePointerMove}
  onpointerup={handlePointerUp}
  onpointercancel={handlePointerUp}
  onwheel={handleWheel}
>
  <!-- Interactive Viewport Layer (centered at 0, 0) -->
  <div
    class="absolute inset-0 pointer-events-none"
    style="transform: translate({containerWidth / 2 + panX}px, {containerHeight / 2 + panY}px) scale({zoom}); transform-origin: 0 0;"
  >
    {#if geometry.nodes.length > 0}
      <div
        class="absolute w-5 bg-brand-500 dark:bg-brand-400"
        style="left: -10px; top: {-geometry.railHeight / 2}px; height: {geometry.railHeight}px;"
      ></div>
      <div
        class="absolute flex -translate-x-1/2 items-center gap-2 whitespace-nowrap text-sm font-semibold text-text-main"
        style="left: 0; top: {-geometry.railHeight / 2 - 30}px;"
      >
        {BRAND.name}
        {#if activeCount > 0}
          <span class="font-normal tabular-nums text-text-muted">{activeCount} in flight</span>
        {/if}
      </div>
    {/if}
    {#each geometry.nodes as node (node.id)}
      <!-- The feeder: from the node to a gap short of the rail, as in the mark. -->
      <div
        class="absolute h-2 {node.isActive
          ? 'feeder-live'
          : node.isError
            ? 'bg-danger'
            : node.isLast
              ? 'bg-strip'
              : 'bg-surface-3'}"
        data-side={node.side < 0 ? 'left' : 'right'}
        style="top: {node.y - 4}px; width: {nodeX - nodeWidth / 2 - 14}px; left: {node.side < 0
          ? -(nodeX - nodeWidth / 2)
          : 14}px;"
      ></div>
      <div
        class="pointer-events-auto absolute flex h-11 items-center gap-2 rounded-control border bg-surface px-2 sm:px-3 {node.isActive ||
        node.isLast
          ? 'border-strip'
          : node.isError
            ? 'border-danger'
            : 'border-border'}"
        style="left: {node.x - nodeWidth / 2}px; top: {node.y - 22}px; width: {nodeWidth}px;"
      >
        <ProviderIcon id={node.id} size="sm" />
        <span class="min-w-0 flex-1 truncate text-sm font-medium text-text-main" title={node.name}>{node.name}</span>
        {#if node.isActive}
          <span class="text-2xs font-semibold text-primary">Live</span>
        {:else if node.isError}
          <span class="text-2xs font-semibold text-danger">Failed</span>
        {:else if node.isLast}
          <span class="text-2xs text-text-muted">Last used</span>
        {/if}
      </div>
    {/each}
  </div>
  <!-- Nothing was used in the period, so there is nothing honest to draw. -->
  {#if displayProviders.length === 0}
    <div class="pointer-events-none absolute inset-0 z-10 flex items-center justify-center px-4 text-center text-sm text-text-muted">
      No provider was used in this period.
    </div>
  {/if}

  {#if displayProviders.length > 0}
  <!-- Zoom controls, in a row under the map so they never cover a provider. -->
  <div class="absolute bottom-3 left-3 z-20 flex overflow-hidden rounded-control border border-border bg-surface">
    <button
      type="button"
      onclick={() => (zoom = Math.min(2.5, zoom * 1.2))}
      class="p-1.5 text-text-muted hover:text-text-main hover:bg-surface-2 transition-colors border-r border-border cursor-pointer flex items-center justify-center"
      title="Zoom In"
      aria-label="Zoom In"
    >
      <span class="material-symbols-outlined text-[16px]">add</span>
    </button>
    <button
      type="button"
      onclick={() => (zoom = Math.max(0.2, zoom / 1.2))}
      class="p-1.5 text-text-muted hover:text-text-main hover:bg-surface-2 transition-colors border-r border-border cursor-pointer flex items-center justify-center"
      title="Zoom Out"
      aria-label="Zoom Out"
    >
      <span class="material-symbols-outlined text-[16px]">remove</span>
    </button>
    <button
      type="button"
      onclick={fitView}
      class="p-1.5 text-text-muted hover:text-text-main hover:bg-surface-2 transition-colors cursor-pointer flex items-center justify-center"
      title="Fit View"
      aria-label="Fit View"
    >
      <span class="material-symbols-outlined text-[16px]">crop_free</span>
    </button>
  </div>
  {/if}
</div>
