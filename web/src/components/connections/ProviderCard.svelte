<script lang="ts">
  import Badge from '../../lib/ui/Badge.svelte'
  import Toggle from '../../lib/ui/Toggle.svelte'
  import ProviderIcon from './ProviderIcon.svelte'
  import TierTag from '../providers/TierTag.svelte'
  import type { ProviderCatalogItem } from '../../lib/providers'
  import { type ProviderStats } from './types'
  import { isProviderTogglePersistent as readProviderTogglePersistent } from '../../lib/compactNumber'

  interface Props {
    id: string
    name: string
    apiType?: string
    stats: ProviderStats
    noAuth?: boolean
    /** The catalog's tier fields, for the Free or Promo label. */
    tier?: Partial<Pick<ProviderCatalogItem, 'tier' | 'promo' | 'freeLimits'>>
    /** Models that matched the page's model search. */
    modelMatch?: { count: number; samples: string[] }
    onClick: () => void
    onToggleAll?: (active: boolean) => void
  }

  let {
    id,
    name,
    apiType,
    stats,
    noAuth = false,
    tier,
    modelMatch,
    onClick,
    onToggleAll,
  }: Props = $props()

  let isProviderTogglePersistent = $state(readProviderTogglePersistent())
  let isAllDisabled = $derived(stats.allDisabled)
  let toggleClass = $derived(
    isProviderTogglePersistent ? 'opacity-100 transition-opacity' : 'opacity-100 sm:opacity-0 sm:group-hover:opacity-100 transition-opacity'
  )
</script>

<div
  onclick={onClick}
  onkeydown={(e) => {
    if (e.key === 'Enter' || e.key === ' ') {
      e.preventDefault()
      onClick()
    }
  }}
  role="button"
  tabindex="0"
  class="group flex min-w-0 cursor-pointer items-center gap-3 bg-surface p-3 text-left outline outline-border-subtle transition-colors hover:bg-surface-2 focus-visible:relative focus-visible:z-10 focus-visible:outline-2 focus-visible:outline-primary"
>
  <ProviderIcon {id} {apiType} size="md" class={isAllDisabled ? 'opacity-50' : ''} />
  <div class="min-w-0 flex-1">
    <h3 class="truncate text-sm font-semibold {isAllDisabled ? 'text-text-muted' : 'text-text-main'}">{name}</h3>
    <div class="flex min-w-0 flex-wrap items-center gap-x-2 text-xs">
      {#if isAllDisabled}
        <span class="text-text-muted">Disabled</span>
      {:else if stats.errorCount > 0}
        <span class="font-medium text-danger">{stats.errorCount} failing</span>
        {#if stats.connected > 0}<span class="text-text-muted">{stats.connected} connected</span>{/if}
      {:else if noAuth}
        <span class="text-success">Ready</span>
      {:else if stats.connected > 0}
        <span class="text-success">{stats.connected} connected</span>
        {#if apiType}
          <Badge variant="default" size="sm">{apiType === 'responses' ? 'Responses' : 'Chat'}</Badge>
        {/if}
      {:else}
        <span class="text-text-subtle">No connections</span>
      {/if}
      <TierTag item={tier} />
    </div>
    {#if modelMatch}
      <p class="mt-1 truncate text-2xs text-text-muted" title={modelMatch.samples.join(', ')}>
        {modelMatch.count} model{modelMatch.count === 1 ? '' : 's'}: {modelMatch.samples.join(', ')}
      </p>
    {/if}
  </div>
  {#if stats.total > 0}
    <div
      class={toggleClass}
      onclick={(e) => {
        e.stopPropagation()
        onToggleAll?.(isAllDisabled)
      }}
      onkeydown={(e) => {
        if (e.key === 'Enter' || e.key === ' ') {
          e.stopPropagation()
          onToggleAll?.(isAllDisabled)
        }
      }}
      role="button"
      tabindex="0"
    >
      <Toggle size="sm" checked={!isAllDisabled} label="Use {name}" onChange={() => {}} />
    </div>
  {/if}
</div>
