<script lang="ts">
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
  let accounts = $derived(`${stats.total} account${stats.total === 1 ? '' : 's'}`)
  let toggleClass = $derived(
    isProviderTogglePersistent
      ? ''
      : 'sm:opacity-0 sm:transition-opacity sm:group-hover:opacity-100 sm:group-focus-within:opacity-100',
  )
</script>

<li class="group relative flex min-h-14 min-w-0 items-center gap-3 bg-surface px-3 py-2 outline outline-border-subtle transition-colors hover:bg-surface-2">
  <ProviderIcon {id} {apiType} size="md" class={isAllDisabled ? 'opacity-50' : ''} />
  <div class="min-w-0 flex-1">
    <h3 class="min-w-0 text-sm font-semibold {isAllDisabled ? 'text-text-muted' : 'text-text-main'}">
      <!-- The button's ::after covers the row, so the whole cell opens the provider. -->
      <button
        type="button"
        title={name}
        onclick={onClick}
        class="block max-w-full cursor-pointer truncate text-left after:absolute after:inset-0 focus-visible:outline-none focus-visible:after:outline-2 focus-visible:after:-outline-offset-2 focus-visible:after:outline-primary"
      >{name}</button>
    </h3>
    <div class="flex min-w-0 flex-wrap items-center gap-x-2 text-xs text-text-muted">
      {#if isAllDisabled}
        <span>Disabled, {accounts}</span>
      {:else if stats.errorCount > 0}
        <span class="font-medium text-danger">{stats.errorCount} of {stats.total} failing</span>
      {:else if stats.total > 0}
        <span>{accounts}</span>
      {:else if noAuth}
        <span class="text-success">Ready</span>
      {/if}
      {#if apiType}
        <span>{apiType === 'responses' ? 'Responses' : 'Chat'}</span>
      {/if}
      <TierTag item={tier} />
    </div>
    {#if modelMatch?.count}
      <p class="truncate text-2xs text-text-muted" title={modelMatch.samples.join(', ')}>
        {modelMatch.count} model{modelMatch.count === 1 ? '' : 's'}: {modelMatch.samples.join(', ')}
      </p>
    {/if}
  </div>
  {#if stats.total > 0}
    <!-- Above the row button; the wider hit area gives phones a 40px target. -->
    <span class="relative z-10 flex max-sm:[&>button]:after:-inset-3 {toggleClass}">
      <Toggle size="sm" checked={!isAllDisabled} label="Use {name}" onChange={(active) => onToggleAll?.(active)} />
    </span>
  {/if}
</li>
