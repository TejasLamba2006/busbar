<script lang="ts">
  import { api, type SystemVersionInfo } from '../api/client'
  import { copyToClipboard } from '../lib/clipboard'
  import { TAB_ROUTES, type ActiveTab } from '../lib/router'
  import {
    CLIENT_NAV_GROUPS,
    isNavLinkActive,
    NAV_GROUPS,
    orderedNavGroups,
    type NavLink,
  } from '../lib/nav'
  import { BRAND, updateCommand } from '../lib/brand'
  import BusbarMark from '../lib/ui/BusbarMark.svelte'
  import { navBadgeFor } from '../lib/navBadges'
  import {
    isFavoritesEnabled,
    isIconRailEnabled,
    loadSidebarPrefs,
  } from '../lib/sidebarPrefs.svelte'
  import { pinnedNavEntries } from '../lib/navFavorites.svelte'

  export type { ActiveTab }
  let {
    activeTab = $bindable('endpoint'),
    navigate = (tab: ActiveTab) => {
      activeTab = tab
    },
    activeConnections = 0,
    totalConnections = 0,
    comboCount = 0,
    apiKeyCount = 0,
    failingConnections = 0,
    loading = false,
    onClose,
    showUpdateModal = $bindable(false),
    updateInfo = $bindable(null),
    hiddenNav,
    navOrder,
    brandName = '',
    brandLogo = '',
    clientEmail = null,
  }: {
    activeTab: ActiveTab
    navigate?: (tab: ActiveTab, replace?: boolean) => void
    activeConnections?: number
    totalConnections?: number
    comboCount?: number
    apiKeyCount?: number
    failingConnections?: number
    loading?: boolean
    onClose?: () => void
    showUpdateModal?: boolean
    updateInfo?: SystemVersionInfo | null
    hiddenNav?: string[]
    navOrder?: string[]
    brandName?: string
    brandLogo?: string
    /** Set for a client session: its own five pages, and no update controls. */
    clientEmail?: string | null
  } = $props()
  let version = $state<string>(__APP_VERSION__ || '')
  // The white-label branding card in Settings writes these two; an empty value
  // falls back to the project's own name and favicon, so an operator who never
  // opens that card sees exactly what the sidebar showed before.
  const displayBrandName = $derived(brandName || BRAND.name)
  const displayBrandLogo = $derived(brandLogo || '/favicon.svg')
  const ownMark = $derived(!brandName && !brandLogo)
  const INSTALL_CMD = $derived(updateCommand(version))
  let copied = $state(false)

  // Which accordions are open, by id, and which labelled groups are collapsed.
  // Two sets rather than one, because the two answer opposite questions: an
  // accordion starts folded and the set says what was opened, while a group
  // starts open and its set says what was collapsed. One set holding both would
  // need a naming convention to tell them apart, and the day someone adds a
  // third kind it breaks.
  //
  // Both are persisted because an operator who folds Media Providers once means
  // it — the sidebar is the surface they arrange, not a dialog they dismiss.
  const ACCORDION_STATE_KEY = '9router-nav-accordions'
  const GROUP_STATE_KEY = '9router-nav-groups'
  let openAccordions = $state<Set<string>>(new Set())
  let collapsedGroups = $state<Set<string>>(new Set())
  $effect(() => {
    try {
      const raw = localStorage.getItem(ACCORDION_STATE_KEY)
      if (raw) {
        const ids: unknown = JSON.parse(raw)
        if (Array.isArray(ids)) {
          openAccordions = new Set(ids.filter((id): id is string => typeof id === 'string'))
        }
      }
    } catch {
      // An unreadable value is the same as none: every accordion starts folded.
    }
    try {
      const raw = localStorage.getItem(GROUP_STATE_KEY)
      if (raw) {
        const ids: unknown = JSON.parse(raw)
        if (Array.isArray(ids)) {
          collapsedGroups = new Set(ids.filter((id): id is string => typeof id === 'string'))
        }
      }
    } catch {
      // An unreadable value is the same as none: every group starts open.
    }
  })
  function toggleAccordion(id: string) {
    const next = new Set(openAccordions)
    if (next.has(id)) next.delete(id)
    else next.add(id)
    openAccordions = next
    try {
      localStorage.setItem(ACCORDION_STATE_KEY, JSON.stringify([...next]))
    } catch {
      // A private-mode browser that refuses the write still gets the toggle.
    }
  }
  /** Folds or unfolds a labelled group. Groups start open, so this inverts. */
  function toggleGroup(id: string) {
    const next = new Set(collapsedGroups)
    if (next.has(id)) next.delete(id)
    else next.add(id)
    collapsedGroups = next
    try {
      localStorage.setItem(GROUP_STATE_KEY, JSON.stringify([...next]))
    } catch {
      // A private-mode browser that refuses the write still gets the toggle.
    }
  }

  $effect(() => {
    api
      .getSystemVersion()
      .then((v) => {
        if (v) {
          version = v.currentVersion || ''
          if (v.hasUpdate && !clientEmail) {
            updateInfo = v
          }
        }
      })
      .catch(() => {})

    if (clientEmail) return
    const timer = setTimeout(() => {
      api
        .checkUpdate()
        .then((v) => {
          if (v) {
            version = v.currentVersion || version
            if (v.hasUpdate) {
              updateInfo = v
            }
          }
        })
        .catch(() => {})
    }, 2500)

    return () => clearTimeout(timer)
  })

  async function copyInstallCmd() {
    await copyToClipboard(INSTALL_CMD)
    copied = true
    setTimeout(() => {
      copied = false
    }, 2000)
  }

  function handleNav(tab: ActiveTab, e?: MouseEvent) {
    if (e) {
      if (e.ctrlKey || e.metaKey || e.shiftKey || e.altKey || (e.button !== undefined && e.button !== 0)) return
      e.preventDefault()
    }
    navigate(tab)
    onClose?.()
  }

  // The sidebar and the Settings > Sidebar switch read the same entry list
  // (web/src/lib/nav.ts), so a hidden entry is hidden in both.
  const navGroups = $derived(
    clientEmail ? CLIENT_NAV_GROUPS : orderedNavGroups(hiddenNav, navOrder)
  )
  // Favorites: the pinned rows, drawn above the groups. The section is off
  // when the operator turns it off in Settings, and empty until they pin
  // something, so an untouched install shows no change.
  // Read once at boot, then re-render on the same tick the Settings switch
  // writes: the store is shared, so no event or poll has to carry the change
  // between two siblings in the same tab.
  $effect(() => {
    loadSidebarPrefs()
  })
  // Derived rather than copied: a local $state would need a second effect to
  // stay in step, and the store is already reactive.
  const favoritesEnabled = $derived(isFavoritesEnabled())
  const iconRail = $derived(isIconRailEnabled())
  // Every entry this build draws, so a pin naming a removed id is dropped
  // rather than rendered as a dead row.
  const allEntries = $derived(
    NAV_GROUPS.flatMap((group) =>
      group.entries.flatMap((entry) => (entry.kind === 'accordion' ? entry.children : [entry]))
    )
  )
  // The counts beside an entry. Built once per change rather than per row, and
  // null for most entries: a badge is a fact the operator would otherwise open
  // a page to learn, so a number that only restates the label is decoration.
  const badgeInput = $derived({
    totalConnections,
    activeConnections,
    comboCount,
    apiKeyCount,
    failingConnections,
  })
  function badgeFor(id: string) {
    return navBadgeFor(id, badgeInput)
  }
  const pinnedRows = $derived(
    pinnedNavEntries()
      .map((id) => allEntries.find((entry) => entry.id === id))
      .filter((entry): entry is NonNullable<typeof entry> => entry !== undefined)
  )
  // A pinned row the operator later hid is not drawn: the hide list is the
  // stronger statement, and the pin survives for when the entry comes back.
  const visiblePins = $derived(
    pinnedRows.filter((entry) => !(hiddenNav ?? []).includes(entry.id))
  )
</script>

{#snippet navRow(entry: NavLink, nested = false)}
  {@const active = isNavLinkActive(entry.id, activeTab)}
  {@const badge = nested ? null : badgeFor(entry.id)}
  <a
    href={TAB_ROUTES[entry.id]}
    onclick={(e) => handleNav(entry.id, e)}
    title={iconRail ? entry.label : undefined}
    aria-current={active ? 'page' : undefined}
    class="flex min-h-11 items-center lg:min-h-8 {iconRail
      ? 'justify-center px-2'
      : nested
        ? 'gap-3 pl-11 pr-5'
        : 'gap-3 px-5'} text-sm font-medium {active
      ? 'nav-strip'
      : 'text-text-muted transition-colors hover:bg-surface-3 hover:text-text-main'}"
  >
    {#if !nested}
      <span class="material-symbols-outlined text-[18px]" aria-hidden="true">{entry.icon}</span>
    {/if}
    {#if iconRail}
      <span class="sr-only">{entry.label}</span>
    {:else}
      <span class="min-w-0 flex-1 truncate">{entry.label}</span>
    {/if}
    {#if badge && !iconRail}
      <span
        title={badge.title}
        class="shrink-0 text-xs tabular-nums {active
          ? 'mr-1'
          : badge.tone === 'warn'
            ? 'font-semibold text-warning'
            : 'text-text-subtle'}">{badge.text}</span
      >
    {/if}
  </a>
{/snippet}

<aside
  class="z-30 flex h-full max-h-screen {iconRail
    ? 'w-14'
    : 'w-64'} shrink-0 select-none flex-col overflow-hidden border-r border-border-subtle bg-sidebar"
>
  <div class="flex shrink-0 flex-col gap-2 {iconRail ? 'px-2 py-4' : 'px-5 pb-3 pt-4'}">
    {#if loading}
      <div class="flex h-8 items-center gap-2.5" aria-hidden="true">
        <div class="size-6 shrink-0 rounded-sm bg-border-subtle loading-skeleton-block"></div>
        {#if !iconRail}<div class="h-6 w-24 rounded-sm bg-border-subtle loading-skeleton-block"></div>{/if}
      </div>
    {:else}
    <a
      href={TAB_ROUTES[clientEmail ? 'connections' : 'endpoint']}
      onclick={(e) => handleNav(clientEmail ? 'connections' : 'endpoint', e)}
      class="flex items-center {iconRail ? 'justify-center' : 'gap-2.5'} text-text-main"
      title={iconRail ? displayBrandName : undefined}
    >
      {#if ownMark}
        <BusbarMark class={iconRail ? 'size-6' : '-mr-[9px] size-6'} />
      {:else}
        <img src={displayBrandLogo} alt="" class="size-7 shrink-0 object-contain" />
      {/if}
      {#if iconRail}
        <span class="sr-only">{displayBrandName}</span>
      {:else}
        <span class="flex min-w-0 flex-1 items-baseline justify-between gap-2">
          {#if ownMark}
            <!-- The mark is the wordmark's B. -->
            <span class="sr-only">{displayBrandName}</span>
            <span class="text-[26px] font-bold leading-8 tracking-[-0.026em]" aria-hidden="true">usbar</span>
          {:else}
            <span class="truncate text-lg font-semibold">{displayBrandName}</span>
          {/if}
          <span class="shrink-0 text-xs text-text-subtle">{version ? `v${version}` : ''}</span>
        </span>
      {/if}
    </a>

    {#if clientEmail && !iconRail}
      <span class="truncate text-xs text-text-muted" title={clientEmail}>{clientEmail}</span>
    {/if}

    {#if updateInfo && updateInfo.hasUpdate && !iconRail}
      <div class="mt-1 flex flex-col gap-2 rounded border border-border bg-surface p-3">
        <span class="text-xs font-semibold text-text-main">
          New version available: v{updateInfo.latestVersion}
        </span>
        <button
          type="button"
          onclick={copyInstallCmd}
          title="Copy install command"
          class="cursor-pointer text-left text-text-muted hover:text-text-main"
        >
          <code class="block truncate font-mono text-2xs">{copied ? 'Copied' : INSTALL_CMD}</code>
        </button>
        <button
          type="button"
          onclick={() => (showUpdateModal = true)}
          class="h-8 cursor-pointer rounded-control bg-brand-500 px-3 text-xs font-semibold text-white transition-colors hover:bg-brand-600"
        >
          Update now
        </button>
      </div>
    {/if}
    {/if}
  </div>

  {#if loading}
    <div class="flex flex-col gap-4 px-5 pt-3" aria-hidden="true">
      {#each Array.from({ length: 12 }) as _, i (i)}
        <div class="flex h-4 items-center gap-3">
          <div class="size-4 shrink-0 rounded-sm bg-border-subtle loading-skeleton-block"></div>
          {#if !iconRail}<div class="h-3 {i % 3 === 1 ? 'w-32' : 'w-24'} rounded-sm bg-border-subtle loading-skeleton-block"></div>{/if}
        </div>
      {/each}
    </div>
  {:else}
  <nav class="custom-scrollbar min-h-0 flex-1 overflow-y-auto pb-4" aria-label="Pages">
    {#if !clientEmail && favoritesEnabled && visiblePins.length > 0}
      <div class="mb-3 border-b border-border-subtle pb-3">
        {#if !iconRail}
          <p class="px-5 pb-1 text-xs text-text-subtle">Pinned</p>
        {/if}
        {#each visiblePins as entry (entry.id)}
          {@render navRow(entry)}
        {/each}
      </div>
    {/if}
    {#each navGroups as group (group.id)}
      <!-- A labelled group folds like an accordion does, so an operator on a
           short screen can press the sections they are not using. Open is the
           default: the set holds the *collapsed* ids. The row the operator is on
           stays drawn, so a fold never hides the page they are looking at. -->
      {@const groupOpen =
        !group.label || iconRail || !collapsedGroups.has(`group:${group.id}`)}
      <div class={group.label ? 'mb-4' : ''}>
        {#if group.label && !iconRail}
          <button
            type="button"
            onclick={() => toggleGroup(`group:${group.id}`)}
            aria-expanded={groupOpen}
            class="flex min-h-11 w-full cursor-pointer items-center justify-between px-5 text-xs text-text-subtle hover:text-text-main lg:min-h-7"
          >
            <span>{group.label}</span>
            <span
              class="material-symbols-outlined text-[14px] transition-transform duration-150 {groupOpen
                ? ''
                : '-rotate-90'}"
              aria-hidden="true">expand_more</span
            >
          </button>
        {/if}

        {#each group.entries as entry (entry.id)}
          {#if entry.kind === 'accordion'}
            {@const isOpen = openAccordions.has(entry.id)}
            {@const accordionActive = entry.children.some((child) =>
              isNavLinkActive(child.id, activeTab)
            )}
            {#if groupOpen || accordionActive}
              <button
                type="button"
                onclick={() => toggleAccordion(entry.id)}
                aria-expanded={isOpen}
                title={iconRail ? entry.label : undefined}
                class="flex min-h-11 w-full cursor-pointer items-center lg:min-h-8 {iconRail
                  ? 'justify-center px-2'
                  : 'gap-3 px-5'} text-sm font-medium {accordionActive && (!isOpen || iconRail)
                  ? 'nav-strip'
                  : 'text-text-muted transition-colors hover:bg-surface-3 hover:text-text-main'}"
              >
                <span class="material-symbols-outlined text-[18px]" aria-hidden="true">{entry.icon}</span>
                {#if iconRail}
                  <span class="sr-only">{entry.label}</span>
                {:else}
                  <span class="flex-1 text-left">{entry.label}</span>
                  <span
                    class="material-symbols-outlined text-[14px] transition-transform duration-150"
                    style:transform={isOpen ? 'rotate(180deg)' : 'rotate(0deg)'}
                    aria-hidden="true">expand_more</span
                  >
                {/if}
              </button>
              {#if isOpen && !iconRail}
                {#each entry.children as child (child.id)}
                  {@render navRow(child, true)}
                {/each}
              {/if}
            {/if}
          {:else if groupOpen || isNavLinkActive(entry.id, activeTab)}
            {@render navRow(entry)}
          {/if}
        {/each}
      </div>
    {/each}
  </nav>
  {/if}

  <!-- The counts are the owner's connections; a client session loads none of them. -->
  {#if !clientEmail && !loading && totalConnections > 0}
    <p
      class="shrink-0 border-t border-border-subtle py-3 text-xs text-text-muted {iconRail ? 'text-center' : 'px-5'}"
      title="{activeConnections} of {totalConnections} connections active"
    >
      <span class="font-semibold tabular-nums text-text-main">{activeConnections}</span>
      {#if !iconRail}of {totalConnections} connections active{/if}
    </p>
  {/if}
</aside>
