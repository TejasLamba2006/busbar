<script lang="ts">
  import { BRAND, CREDITS } from '../lib/brand'
  import { api } from '../api/client'
  import ProviderIcon from './connections/ProviderIcon.svelte'
  import ChangelogModal from './ChangelogModal.svelte'
  import Menu from '../lib/ui/Menu.svelte'
  import MenuItem from '../lib/ui/MenuItem.svelte'
  import NotificationsBell from './notifications/NotificationsBell.svelte'
  import { type ActiveTab } from '../lib/router'
  import { promptInstall, subscribeInstallPrompt } from '../lib/pwa'

  let {
    activeTab = 'endpoint',
    pageTitle,
    pageDescription,
    selectedProvider = null,
    onBackToProviders,
    onMenuClick,
    onLogout,
    onOpenSearch,
    onOpenProvider,
    requireLogin = false,
    client = false,
  }: {
    activeTab?: ActiveTab
    pageTitle?: string
    pageDescription?: string
    selectedProvider?: { id: string; name: string } | null
    onBackToProviders?: () => void
    onMenuClick?: () => void
    onLogout?: () => void
    onOpenSearch?: () => void
    onOpenProvider?: (id: string) => void
    requireLogin?: boolean
    /** A client session: no global search, notifications, donate or changelog. */
    client?: boolean
  } = $props()

  const SUPPORT_CHANNELS = [
    { label: 'PayPal', description: 'paypal.me/tejaslamba', icon: 'payments', url: 'https://www.paypal.com/paypalme/tejaslamba' },
    { label: 'GitHub Sponsors', description: 'github.com/sponsors/TejasLamba2006', icon: 'favorite', url: 'https://github.com/sponsors/TejasLamba2006' },
  ]

  // Theme state
  let isDark = $state(true)
  let isDonateOpen = $state(false)
  let isChangelogOpen = $state(false)
  let isLogoutNoticeOpen = $state(false)
  let logoutNoticeButton: HTMLButtonElement | undefined = $state()
  let canInstall = $state(false)

  $effect(() => {
    return subscribeInstallPrompt((available) => {
      canInstall = available
    })
  })
  // Move focus into the dialog so keyboard and screen-reader users land on the
  // explanation rather than the menu trigger that opened it.
  $effect(() => {
    if (isLogoutNoticeOpen) logoutNoticeButton?.focus()
  })

  $effect(() => {
    if (typeof window !== 'undefined') {
      const stored = localStorage.getItem('9router-theme') || localStorage.getItem('theme')
      if (stored === 'light') {
        isDark = false
      } else if (stored === 'dark') {
        isDark = true
      } else {
        isDark = document.documentElement.classList.contains('dark')
      }
      applyTheme(isDark)
    }
  })

  function applyTheme(dark: boolean) {
    document.documentElement.classList.toggle('dark', dark)
    document.documentElement.classList.toggle('light', !dark)
    localStorage.setItem('9router-theme', dark ? 'dark' : 'light')
    localStorage.setItem('theme', dark ? 'dark' : 'light')
  }

  function toggleTheme() {
    isDark = !isDark
    applyTheme(isDark)
  }

  async function handleLogout() {
    // With Require login off there is no server session to end: the login view
    // would see requireLogin=false and bounce straight back here. Say so where
    // the click happened instead of looking like a failed logout (issue #1218).
    if (!requireLogin) {
      isLogoutNoticeOpen = true
      return
    }
    try {
      await api.logout()
    } catch {}
    if (onLogout) {
      onLogout()
    } else {
      window.location.assign('/login')
    }
  }
</script>

<header
  class="relative z-20 flex h-14 shrink-0 items-center justify-between gap-4 border-b border-border-subtle bg-bg px-4 lg:px-8"
>
  <div class="flex min-w-0 flex-1 items-center gap-3">
    {#if onMenuClick}
      <button
        type="button"
        onclick={onMenuClick}
        class="tap-target flex size-9 cursor-pointer items-center justify-center rounded-control text-text-muted transition-colors hover:bg-surface-2 hover:text-text-main lg:hidden"
        aria-label="Toggle menu"
      >
        <span class="material-symbols-outlined text-[22px]" aria-hidden="true">menu</span>
      </button>
    {/if}

    {#if activeTab === 'connections' && selectedProvider}
      <div class="flex min-w-0 items-center gap-2">
        <button
          type="button"
          onclick={onBackToProviders}
          class="hidden cursor-pointer text-sm text-text-muted transition-colors hover:text-text-main sm:block"
        >
          Providers
        </button>
        <span class="material-symbols-outlined hidden text-[16px] text-text-subtle sm:inline" aria-hidden="true"
          >chevron_right</span
        >
        <ProviderIcon id={selectedProvider.id} size="sm" />
        <h1 class="truncate text-base font-semibold text-text-main lg:text-lg">
          {selectedProvider.name}
        </h1>
      </div>
    {:else}
      <div class="flex min-w-0 items-baseline gap-4">
        <h1 class="min-w-0 truncate sm:shrink-0 text-base font-semibold text-text-main lg:text-lg">{pageTitle}</h1>
        {#if pageDescription}
          <p class="hidden truncate text-xs text-text-muted md:block">{pageDescription}</p>
        {/if}
      </div>
    {/if}
  </div>

  <!-- Right: one menu. Donate, install, theme, changelog and logout were five
       controls competing for the same strip, and on a phone they wrapped into
       two rows (issue #224). They now live behind a single trigger, which is
       why the separate language dropdown and app-drawer dropdown this file
       used to own are gone. The Language item is gone too: the dashboard ships
       English only, and the item's handler was an empty function, so clicking
       it did nothing (issue #240). -->
  <div class="flex items-center gap-1.5 sm:gap-2 shrink-0">
    {#if !client}
    <button
      type="button"
      onclick={() => onOpenSearch?.()}
      title="Search models, providers, pages and settings (Ctrl+K)"
      aria-label="Open search"
      class="tap-target flex h-9 cursor-pointer items-center gap-2 rounded-control border border-border bg-surface px-2.5 text-xs text-text-muted transition-colors hover:border-text-subtle hover:text-text-main"
    >
      <span class="material-symbols-outlined text-[16px]">search</span>
      <span class="hidden sm:inline">Search</span>
      <kbd class="hidden font-body text-text-subtle lg:inline"
        >Ctrl K</kbd
      >
    </button>
    <NotificationsBell {onOpenProvider} />
    {/if}
    <Menu label="Account and display options" triggerIcon="account_circle" minWidth="15rem">
      {#if !client}
        <MenuItem label="Donate" icon="volunteer_activism" onSelect={() => (isDonateOpen = true)} />
      {/if}

      {#if canInstall}
        <MenuItem label="Install App" icon="install_desktop" onSelect={promptInstall} />
      {/if}

      <div class="my-1 border-t border-border-subtle" role="separator"></div>

      <MenuItem
        label={isDark ? 'Switch to light mode' : 'Switch to dark mode'}
        icon={isDark ? 'light_mode' : 'dark_mode'}
        onSelect={toggleTheme}
      />
      {#if !client}
        <MenuItem label="Change Log" icon="history" onSelect={() => (isChangelogOpen = true)} />
      {/if}

      <div class="my-1 border-t border-border-subtle" role="separator"></div>

      <MenuItem label="Logout" icon="logout" danger onSelect={handleLogout} />
    </Menu>
  </div>
</header>

<!-- Escape closes the modal from anywhere on the page. The handler used to sit
     on the backdrop, which never receives focus, so it never fired; a
     <svelte:window> binding is the only place it actually runs. -->
<svelte:window
  onkeydown={(e) => {
    if (e.key !== 'Escape') return
    isDonateOpen = false
    isLogoutNoticeOpen = false
  }}
/>

<!-- Donate Modal -->
{#if isDonateOpen}
  <div class="fixed inset-0 z-50 flex items-center justify-center p-4">
    <div
      class="absolute inset-0 bg-black/40"
      onclick={() => (isDonateOpen = false)}
      role="button"
      tabindex="-1"
      aria-label="Close background"
    ></div>

    <div
      class="relative w-full max-w-lg bg-surface border border-border-subtle rounded-2xl shadow-2xl p-6 flex flex-col gap-5 z-10 animate-in fade-in zoom-in-95"
    >
      <div class="flex items-center justify-between pb-3 border-b border-border-subtle">
        <h2 class="text-lg font-semibold text-text-main flex items-center gap-2">
          Support {BRAND.name}
        </h2>
        <button
          type="button"
          onclick={() => (isDonateOpen = false)}
          class="p-1 rounded-lg text-text-muted hover:text-text-main hover:bg-surface-2 transition-colors cursor-pointer"
          aria-label="Close"
        >
          <span class="material-symbols-outlined text-[20px]">close</span>
        </button>
      </div>

      <p class="text-sm text-text-muted leading-relaxed">
        Busbar is free and open source. Made by
        <a href="https://tejas.is-a.dev/" target="_blank" rel="noopener noreferrer" class="underline">Tejas Lamba</a>.
        If it saves you time, you can support it here.
      </p>
      <div class="flex flex-col gap-2.5">
        {#each SUPPORT_CHANNELS as channel (channel.url)}
          <a
            href={channel.url}
            target="_blank"
            rel="noopener noreferrer"
            class="flex items-center gap-3 p-3.5 rounded-xl border border-border-subtle bg-surface-2 hover:border-text-subtle transition-colors"
          >
            <span class="material-symbols-outlined text-[20px] text-text-muted" aria-hidden="true">{channel.icon}</span>
            <div class="min-w-0">
              <div class="text-sm font-semibold text-text-main">{channel.label}</div>
              <div class="text-xs text-text-muted">{channel.description}</div>
            </div>
          </a>
        {/each}
      </div>
      <p class="text-xs text-text-muted">
        Busbar is built on
        {#each CREDITS as credit, i (credit.url)}{i ? ' and ' : ''}<a
            href={credit.url}
            target="_blank"
            rel="noopener noreferrer"
            class="underline">{credit.name}</a
          >{/each}.
      </p>

      <div class="flex justify-end pt-2">
        <button
          type="button"
          onclick={() => (isDonateOpen = false)}
          class="px-4 py-2 text-sm rounded-lg bg-surface-2 hover:bg-surface-3 text-text-main font-medium transition-colors cursor-pointer"
        >
          Close
        </button>
      </div>
    </div>
  </div>
{/if}

<!-- Logout with login disabled: there is no session to end. -->
{#if isLogoutNoticeOpen}
  <div class="fixed inset-0 z-50 flex items-center justify-center p-4">
    <div
      class="absolute inset-0 bg-black/40"
      onclick={() => (isLogoutNoticeOpen = false)}
      role="button"
      tabindex="-1"
      aria-label="Close background"
    ></div>

    <div
      class="relative w-full max-w-md bg-surface border border-border-subtle rounded-2xl shadow-2xl p-6 flex flex-col gap-4 z-10 animate-in fade-in zoom-in-95"
      role="dialog"
      aria-modal="true"
      aria-labelledby="logout-notice-title"
      aria-describedby="logout-notice-body"
    >
      <div class="flex items-center justify-between">
        <h2 id="logout-notice-title" class="text-base font-semibold text-text-main flex items-center gap-2">
          Login is not required
        </h2>
        <button
          type="button"
          onclick={() => (isLogoutNoticeOpen = false)}
          class="p-1 rounded-lg text-text-muted hover:text-text-main hover:bg-surface-2 transition-colors cursor-pointer"
          aria-label="Close"
        >
          <span class="material-symbols-outlined text-[20px]">close</span>
        </button>
      </div>

      <p id="logout-notice-body" class="text-sm text-text-muted leading-relaxed">
        This dashboard is accessible without an account or session. Logout is unavailable while
        <span class="font-semibold text-text-main">Require login</span> is turned off. You can enable
        password protection in <span class="font-semibold text-text-main">Settings, Security &amp; Password</span>.
      </p>

      <div class="flex justify-end pt-1">
        <button
          bind:this={logoutNoticeButton}
          type="button"
          onclick={() => (isLogoutNoticeOpen = false)}
          class="px-4 py-2 text-sm rounded-lg bg-brand-500 hover:bg-brand-600 text-white font-medium transition-colors cursor-pointer"
        >
          Got it
        </button>
      </div>
    </div>
  </div>
{/if}

<!-- Change Log Modal -->
<ChangelogModal isOpen={isChangelogOpen} onClose={() => (isChangelogOpen = false)} />
