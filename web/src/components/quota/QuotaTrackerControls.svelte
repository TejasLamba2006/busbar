<script lang="ts">
  import { onMount } from 'svelte'
  import { emailPrivacy } from '../../lib/privacy'
  import Menu from '../../lib/ui/Menu.svelte'
  import MenuItem from '../../lib/ui/MenuItem.svelte'
  import Button from '../../lib/ui/Button.svelte'
  import { pushEscapeHandler } from '../../lib/ui/escapeStack'
  import { maxPanelWidth, placePanel, placementStyle } from '../../lib/ui/menuPosition'
  import { portal } from '../../lib/ui/portal'
  import ProviderArtwork from '../providers/ProviderArtwork.svelte'
  import { ACCOUNT_FILTER_OPTIONS, QUOTA_SORT_OPTIONS } from './types'

  interface Props {
    providerFilter?: string
    accountFilter?: string
    sortMode?: string
    search?: string
    disableCount: number
    enableCount: number
    expiringFirst?: boolean
    autoRefresh?: boolean
    providerOptions: string[]
    selectedProviderLabel: string
    countdown: number
    refreshingAll: boolean
    bulkToggling: boolean
    providerLabel: (provider: string) => string
    onProviderFilterChange?: (provider: string) => void
    onAccountFilterChange?: () => void
    onDisableDepleted?: () => void
    onEnableAvailable?: () => void
    onRefreshAll?: () => void
    onSortChange?: (mode: string) => void
  }

  let {
    providerFilter = $bindable('all'),
    accountFilter = $bindable('all'),
    sortMode = 'least',
    search = $bindable(''),
    disableCount,
    enableCount,
    expiringFirst = $bindable(false),
    autoRefresh = $bindable(true),
    providerOptions,
    selectedProviderLabel,
    countdown,
    refreshingAll,
    bulkToggling,
    providerLabel,
    onProviderFilterChange,
    onAccountFilterChange,
    onDisableDepleted,
    onEnableAvailable,
    onRefreshAll,
    onSortChange,
  }: Props = $props()

  let providerMenuOpen = $state(false)
  // The provider panel is `position: fixed` so it cannot be clipped by the
  // page's scroll container; measuring it against the trigger keeps it on
  // screen at phone widths (issue #224).
  let providerDropdownRoot: HTMLDivElement | null = $state(null)
  let providerDropdownPanel: HTMLDivElement | null = $state(null)
  let providerPanelStyle = $state('')

  /** The panel's preferred width, capped against the viewport at placement. */
  const PROVIDER_PANEL_MIN_WIDTH = '16rem'

  function placeProviderPanel(): void {
    const trigger = providerDropdownRoot?.querySelector('button')
    if (!trigger || !providerDropdownPanel) return
    providerPanelStyle = `${placementStyle(
      placePanel({
        align: 'left',
        rect: trigger.getBoundingClientRect(),
        panelWidth: providerDropdownPanel.offsetWidth,
      }),
    )};max-width:${maxPanelWidth()};min-width:min(${PROVIDER_PANEL_MIN_WIDTH}, ${maxPanelWidth()})`
  }


  // The panel's width is only known once it renders, so placement runs on the
  // render that opens it rather than on the click.
  $effect(() => {
    if (providerMenuOpen && providerDropdownPanel) placeProviderPanel()
  })

  $effect(() => {
    if (!providerMenuOpen) return
    return pushEscapeHandler(() => {
      providerMenuOpen = false
      providerDropdownRoot?.querySelector('button')?.focus()
    })
  })

  function selectProviderFilter(provider: string) {
    providerMenuOpen = false
    onProviderFilterChange?.(provider)
  }

  onMount(() => {
    // The provider filter closes when a click lands outside either the trigger
    // or the panel. The panel is `position: fixed` and detached from the
    // trigger's subtree, so `closest()` on an ancestor id would no longer
    // cover it (issue #224).
    function handleDocClick(e: MouseEvent): void {
      const target = e.target as HTMLElement | null
      if (
        !providerDropdownRoot?.contains(target) &&
        !providerDropdownPanel?.contains(target)
      ) {
        providerMenuOpen = false
      }
    }
    document.addEventListener('click', handleDocClick)

    function repositionProviderPanel(): void {
      placeProviderPanel()
    }
    window.addEventListener('resize', repositionProviderPanel)
    window.addEventListener('scroll', repositionProviderPanel, true)

    return () => {
      document.removeEventListener('click', handleDocClick)
      window.removeEventListener('resize', repositionProviderPanel)
      window.removeEventListener('scroll', repositionProviderPanel, true)
    }
  })
</script>

<!-- One toolbar row: search, filters, sort, refresh, and one menu for the rest (issue #224). -->
<div class="flex flex-wrap items-center gap-2">
  <input
    type="search"
    bind:value={search}
    placeholder="Search accounts"
    aria-label="Search accounts on this page"
    class="h-10 min-w-0 flex-1 basis-full rounded-lg border border-field bg-surface px-3 text-sm text-text-main sm:h-9 sm:basis-48"
  />

  <div class="relative" bind:this={providerDropdownRoot}>
    <button
      type="button"
      onclick={() => (providerMenuOpen = !providerMenuOpen)}
      class="flex h-10 min-w-10 items-center justify-between gap-1 rounded-lg border border-field bg-surface px-2 text-xs text-text-main transition-colors hover:bg-surface-3 sm:h-9"
      aria-haspopup="menu"
      aria-expanded={providerMenuOpen}
      aria-label="Filter quota providers: {selectedProviderLabel}"
      title="Filter quota providers"
    >
      <span class="flex min-w-0 items-center gap-1.5">
        {#if providerFilter === 'all'}
          <span class="material-symbols-outlined text-[14px] text-text-muted" aria-hidden="true">apps</span>
        {:else}
          <ProviderArtwork id={providerFilter} class="size-[18px] rounded object-contain" />
        {/if}
        <span class="hidden truncate lg:inline">{selectedProviderLabel}</span>
      </span>
      <span class="material-symbols-outlined text-[14px] text-text-muted" aria-hidden="true">expand_more</span>
    </button>

    {#if providerMenuOpen}
      <div
        use:portal
        bind:this={providerDropdownPanel}
        role="menu"
        aria-label="Filter quota providers"
        tabindex="-1"
        style={providerPanelStyle}
        class="fixed z-50 max-h-80 w-max overflow-y-auto rounded-panel border border-border bg-surface p-1 shadow-[var(--shadow-elev)]"
      >
        {#each ['all', ...providerOptions] as provider (provider)}
          <button
            type="button"
            onclick={() => selectProviderFilter(provider)}
            aria-current={providerFilter === provider ? 'true' : undefined}
            class="flex min-h-10 w-full items-center gap-3 rounded-lg px-3 text-left text-sm transition-colors {providerFilter === provider
              ? 'bg-brand-500/10 text-brand-500'
              : 'text-text-main hover:bg-surface-2'}"
          >
            {#if provider === 'all'}
              <span class="material-symbols-outlined text-[20px]" aria-hidden="true">apps</span>
              <span>All providers</span>
            {:else}
              <ProviderArtwork id={provider} class="size-5 rounded object-contain" />
              <span>{providerLabel(provider)}</span>
            {/if}
          </button>
        {/each}
      </div>
    {/if}
  </div>

  <select
    bind:value={accountFilter}
    onchange={() => onAccountFilterChange?.()}
    class="h-10 rounded-lg border border-field bg-surface px-2 text-xs text-text-main sm:h-9"
    aria-label="Filter accounts by status"
  >
    {#each ACCOUNT_FILTER_OPTIONS as option (option.value)}
      <option value={option.value}>{option.label}</option>
    {/each}
  </select>

  <select
    value={sortMode}
    onchange={(event) => onSortChange?.(event.currentTarget.value)}
    disabled={expiringFirst}
    class="h-10 rounded-lg border border-field bg-surface px-2 text-xs text-text-main disabled:opacity-50 sm:h-9"
    aria-label="Sort accounts"
  >
    {#each QUOTA_SORT_OPTIONS as option (option.value)}
      <option value={option.value}>{option.label}</option>
    {/each}
  </select>

  <Button variant="secondary" size="md" icon="refresh" loading={refreshingAll} onclick={() => onRefreshAll?.()}>
    Refresh all
  </Button>

  <div class="max-sm:[&>div>button]:h-10 max-sm:[&>div>button]:w-10">
  <Menu label="Quota tracker actions" triggerIcon="more_horiz" iconOnly hideLabel minWidth="17rem">
    <MenuItem
      label={$emailPrivacy ? 'Show full emails' : 'Mask emails'}
      icon={$emailPrivacy ? 'visibility' : 'visibility_off'}
      onSelect={() => emailPrivacy.toggle()}
    />
    <MenuItem
      label="Expiring first"
      icon="hourglass_top"
      checkbox
      pressed={expiringFirst}
      onSelect={() => (expiringFirst = !expiringFirst)}
    />
    <MenuItem
      label="Auto-refresh"
      icon="sync"
      checkbox
      pressed={autoRefresh}
      note={autoRefresh ? `${countdown}s` : ''}
      onSelect={() => (autoRefresh = !autoRefresh)}
    />
    <div class="my-1 border-t border-border-subtle" role="separator"></div>
    <MenuItem
      label="Disable depleted accounts"
      note={String(disableCount)}
      icon="block"
      disabled={bulkToggling || !disableCount}
      onSelect={() => onDisableDepleted?.()}
    />
    <MenuItem
      label="Turn on turned-off accounts"
      note="{enableCount}, quota unknown until refreshed"
      icon="check_circle"
      disabled={bulkToggling || !enableCount}
      onSelect={() => onEnableAvailable?.()}
    />
  </Menu>
  </div>
</div>

{#if expiringFirst || sortMode !== 'mine'}
  <p class="text-2xs text-text-muted">Sorting and search apply to the accounts on this page.</p>
{/if}
