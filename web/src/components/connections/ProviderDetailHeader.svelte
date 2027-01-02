<script lang="ts">
  import ProviderIcon from './ProviderIcon.svelte'
  import Badge from '../../lib/ui/Badge.svelte'
  import TierTag from '../providers/TierTag.svelte'
  import type { ProviderCatalogItem } from '../../lib/providers'
  import Toggle from '../../lib/ui/Toggle.svelte'

  interface Props {
    providerId: string
    providerName: string
    providerWebsite?: string
    providerWebsiteLabel?: string
    connectionCount: number
    isProviderActive: boolean
    isProviderAllDisabled: boolean
    apiType?: string
    /** Catalog entry, for the free or promo label. */
    tier?: Pick<ProviderCatalogItem, 'tier' | 'promo'>
    onBack: () => void
    onToggleProvider: (targetActive: boolean) => void
  }

  let {
    providerId,
    providerName,
    providerWebsite,
    providerWebsiteLabel,
    connectionCount,
    isProviderActive,
    isProviderAllDisabled,
    apiType,
    tier,
    onBack,
    onToggleProvider,
  }: Props = $props()
</script>

<div class="min-w-0">
  <button
    type="button"
    onclick={onBack}
    class="inline-flex items-center gap-1 text-sm text-text-muted hover:text-text-main transition-colors mb-4 cursor-pointer sm:hidden"
  >
    <span class="material-symbols-outlined text-lg">arrow_back</span>
    Back to Providers
  </button>

  <div class="flex min-w-0 items-center justify-between gap-3 sm:gap-4">
    <div class="flex min-w-0 items-center gap-3 sm:gap-4">
      <ProviderIcon
          id={providerId}
          {apiType}
          size="lg"
        />

      <div class="min-w-0">
        <div class="flex items-center gap-3 flex-wrap">
          <h2 class="min-w-0 truncate text-xl font-semibold text-text-main">
            {providerName}
          </h2>
          <TierTag item={tier} short />
          {#if providerWebsite}
            <a
              href={providerWebsite}
              target="_blank"
              rel="noopener noreferrer"
              class="text-xs text-primary hover:underline inline-flex items-center gap-1"
            >
              <span class="material-symbols-outlined text-sm">open_in_new</span>
              {providerWebsiteLabel}
            </a>
          {/if}
        </div>
        <div class="flex items-center gap-2 flex-wrap">
          <p class="text-text-muted">
            {connectionCount} account{connectionCount === 1 ? '' : 's'}
          </p>
          {#if isProviderAllDisabled}
            <Badge variant="default" size="sm">
              <span class="flex items-center gap-1">
                <span class="material-symbols-outlined text-[14px]" aria-hidden="true">pause_circle</span>
                Disabled
              </span>
            </Badge>
          {/if}
        </div>
      </div>
    </div>

    {#if connectionCount > 0}
      <div class="flex shrink-0 items-center gap-2 self-center ml-auto">
        <Toggle
          size="sm"
          checked={isProviderActive}
          onChange={onToggleProvider}
          label="All accounts of this provider"
          title={isProviderActive ? 'Disable all accounts for this provider' : 'Enable all accounts for this provider'}
        />
      </div>
    {/if}
  </div>
</div>
