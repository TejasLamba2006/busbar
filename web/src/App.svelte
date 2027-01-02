<script lang="ts">
  import { onMount } from 'svelte'
  import {
    api,
    onUnauthorized,
    type APIKey,
    type Combo,
    type ProviderConnection,
    type ProviderNode,
    type Settings
  } from './api/client'
  import AnalyticsView from './components/analytics/AnalyticsView.svelte'
  import CliToolsView from './components/CliToolsView.svelte'
  import CombosView from './components/combos/CombosView.svelte'
  import ConnectionsView from './components/connections/ConnectionsView.svelte'
  import ClientProviders from './components/client/ClientProviders.svelte'
  import ClientQuota from './components/client/ClientQuota.svelte'
  import ClientTokenSaver from './components/client/ClientTokenSaver.svelte'
  import ClientUsage from './components/client/ClientUsage.svelte'
  import ModelsView from './components/ModelsView.svelte'
  import AddProviderFromLinkModal from './components/connections/AddProviderFromLinkModal.svelte'
  import ImportProviderModal from './components/connections/ImportProviderModal.svelte'
  import { parseProviderShareHash, type ProviderShareLink } from './lib/providerShare'
  import OAuthCallbackView from './components/connections/OAuthCallbackView.svelte'
  import EndpointView from './components/EndpointView.svelte'
  import PlaygroundView from './components/PlaygroundView.svelte'
  import ChaosView from './components/ChaosView.svelte'
  import LoginView from './components/LoginView.svelte'
  import ModelBreakerView from './components/ModelBreakerView.svelte'
  import MediaKindView from './components/media/MediaKindView.svelte'
  import MediaProviderDetail from './components/media/MediaProviderDetail.svelte'
  import ProxyPoolsView from './components/ProxyPoolsView.svelte'
  import ProfileSettingsView from './components/ProfileSettingsView.svelte'
  import MediaWebView from './components/media/MediaWebView.svelte'
  import QuotaTrackerView from './components/QuotaTrackerView.svelte'
  import SkillsView from './components/SkillsView.svelte'
  import SecurityPanel from './components/security/SecurityPanel.svelte'
  import PlansView from './components/plans/PlansView.svelte'
  import Sidebar from './components/Sidebar.svelte'
  import UpdateModal from './components/UpdateModal.svelte'
  import type { SystemVersionInfo } from './api/client'
  import Skeleton from './components/Skeleton.svelte'
  import { retainOnFailure } from './lib/retain-settled'
  import Toasts from './lib/ui/Toasts.svelte'
  import { notifications } from './lib/notifications'
  import LogsView from './components/logs/LogsView.svelte'
  import TokenSaverView from './components/TokenSaverView.svelte'
  import JailbreakView from './components/JailbreakView.svelte'
  import TopBar from './components/TopBar.svelte'
  import CommandPalette from './components/CommandPalette.svelte'
  import { parseMediaProvider, parseProviderId, pathToTab, providerPath, mediaProviderPath, TAB_ROUTES, type ActiveTab, type MediaProviderRoute } from './lib/router'
  import { PROVIDER_CATALOG, loadProviderCatalog } from './lib/providers'
  import { isClientTab, isNavHidden, NAV_ORDER, normalizeHiddenNav, normalizeNavOrder } from './lib/nav'
  import { BRAND } from './lib/brand'
  import { formatRequestErrorToast, requestErrorPoller } from './lib/requestErrorToast'
  import { setHiddenNavEntries } from './lib/navVisibility.svelte'
  import { loadPinnedNavEntries } from './lib/navFavorites.svelte'
  import { setDisplayCurrency } from './lib/currency.svelte'
  import { applyAnimationLevel } from './lib/displayPrefs'

  let activeTab = $state<ActiveTab>(
    typeof window !== 'undefined' ? pathToTab(window.location.pathname) : 'endpoint'
  )
  let connections = $state<ProviderConnection[]>([])
  let providerNodes = $state<ProviderNode[]>([])
  let combos = $state<Combo[]>([])
  let apiKeys = $state<APIKey[]>([])
  let settings = $state<Settings>({})
  // True once the boot fetch has resolved, so the visibility guard can tell
  // "this deployment stores no hide list" from "the list has not arrived yet".
  let settingsLoaded = $state(false)

  // Feature Visibility: the entries the operator hid, and the arrangement they
  // moved them into. The sidebar and this guard read the same settings
  // (web/src/lib/nav.ts).
  let hiddenNav = $derived(normalizeHiddenNav(settings.navVisibility))
  let navOrder = $derived(normalizeNavOrder(settings.navVisibility))

  // Mirror the list for the components that read it outside the settings flow
  // (the API-key editor drops its Plan field with the entry).
  $effect(() => setHiddenNavEntries(hiddenNav))
  // The pinned entries are a per-operator localStorage preference, read once
  // against this build's ids so an entry removed from nav.ts leaves no pin
  // that renders nothing.
  $effect(() => loadPinnedNavEntries(NAV_ORDER))

  // A hidden tab must not stay reachable by its own URL: the panel promises the
  // entry is gone, and a bookmark or a back navigation would otherwise reopen
  // it. Endpoint & Key is never hideable, so the redirect always terminates.
  //
  // The guard waits for the boot fetch: until it resolves `settings` is empty,
  // so the fallback list would bounce a deep link to an entry the operator has
  // since made visible.
  $effect(() => {
    if (!settingsLoaded) return
    if (isNavHidden(activeTab, hiddenNav)) {
      navigate('endpoint', true)
    }
  })

  let isLoading = $state(true)
  let connectionsLoading = $state(true)
  let combosLoading = $state(true)
  let settingsLoading = $state(true)
  let apiKeysLoading = $state(true)
  let connectionsError = $state('')
  let combosError = $state('')
  let settingsError = $state('')
  let apiKeysError = $state('')
  let providerNodesError = $state('')
  let providerNodesLoading = $state(true)
  let connectionsLoaded = false
  let combosLoaded = false
  let settingsDataLoaded = false
  let apiKeysLoaded = false
  let dataLoadGeneration = 0
  // True once loadProviderCatalog() populates PROVIDER_CATALOG, because that
  // array is non-reactive and derived lookups would otherwise stick on empty.
  let catalogLoaded = $state(false)
  let catalogFailed = $state(false)
  // Bumped when the catalog arrives after a failure, to rebuild the page that read it empty.
  let catalogRecoveries = $state(0)
  let isAuthChecking = $state(true)
  let isAuthenticatedState = $state(false)
  // A share link waiting to be reviewed, and the import surface that fills it.
  // The receiver modal is the only place a link is confirmed and written.
  let pendingAddLinks = $state<ProviderShareLink[]>([])
  let isImportOpen = $state(false)
  let requireLogin = $state(false)
  // The email of a client session; null for the owner.
  let clientEmail = $state<string | null>(null)
  // The server refuses a client every other API and redirects other pages; this keeps in-app
  // navigation on the same five pages.
  $effect(() => {
    if (clientEmail && activeTab !== 'login' && !isClientTab(activeTab)) {
      navigate('connections', true)
    }
  })
  let isCreateComboOpen = $state(false)
  let isMobileMenuOpen = $state(false)
  // The global search palette. Ctrl+K / Cmd+K anywhere in the dashboard opens
  // it, which is why the listener lives here rather than in a component that
  // would have to be mounted first.
  let isPaletteOpen = $state(false)
  let selectedProviderId = $state<string | null>(
    typeof window !== 'undefined' ? parseProviderId(window.location.pathname) : null
  )
  let selectedMedia = $state<MediaProviderRoute | null>(
    typeof window !== 'undefined' ? parseMediaProvider(window.location.pathname) : null
  )
  // OAuth callback tab (provider redirect target): standalone page, no login
  // gate — it only hands the code over to the dashboard tab via storage.
  let isOAuthCallback = $state(
    typeof window !== 'undefined' && window.location.pathname.replace(/\/+$/, '') === '/callback'
  )

  function navigate(tab: ActiveTab, replace = false, providerId?: string | null) {
    activeTab = tab
    selectedMedia = null
    if (tab === 'connections') {
      selectedProviderId = providerId || null
      const path = providerId ? providerPath(providerId) : TAB_ROUTES.connections
      if (typeof window !== 'undefined' && window.location.pathname !== path) {
        const snapshot = { tab, providerId: providerId ?? null }
        if (replace) {
          window.history.replaceState(snapshot, '', path)
        } else {
          window.history.pushState(snapshot, '', path)
        }
      }
      return
    }
    selectedProviderId = null
    const path = TAB_ROUTES[tab]
    if (typeof window !== 'undefined' && window.location.pathname !== path) {
      const snapshot = { tab }
      if (replace) {
        window.history.replaceState(snapshot, '', path)
      } else {
        window.history.pushState(snapshot, '', path)
      }
      // A page with sub-routes (Logs) re-reads the path; pushState fires no event.
      window.dispatchEvent(new Event('app:navigate'))
    }
  }

  function navigateMediaProvider(kind: string, providerId: string, replace = false) {
    const path = mediaProviderPath(kind, providerId)
    activeTab = pathToTab(path)
    selectedMedia = { kind, providerId }
    selectedProviderId = null
    if (typeof window !== 'undefined' && window.location.pathname !== path) {
      const snapshot = { tab: activeTab, mediaKind: kind, mediaProviderId: providerId }
      if (replace) {
        window.history.replaceState(snapshot, '', path)
      } else {
        window.history.pushState(snapshot, '', path)
      }
    }
  }

  async function loadData() {
    // The provider catalog is the one input no provider view can render without:
    // every card reads its icon, colour and category from it. It is fetched
    // here, inside the authenticated branch, rather than at module scope,
    // because an unauthenticated fetch answers 401 and leaves the catalog empty
    // for the whole session — the login page does not need it, and a fresh
    // install would render an error where the login form belongs.
    const catalog = loadProviderCatalog().then(
      () => {
        catalogLoaded = true
        if (catalogFailed) catalogRecoveries++
        catalogFailed = false
      },
      (err) => {
        catalogFailed = true
        console.error('provider catalog failed to load', err)
      }
    )
    // A client's pages read their own data; every list below belongs to the owner.
    if (clientEmail) {
      await catalog
      settingsLoaded = true
      isLoading = false
      return
    }
    const generation = ++dataLoadGeneration
    const results = await Promise.allSettled([
      api.getConnections(),
      api.getProviderNodes(),
      api.getCombos(),
      api.getApiKeys(),
      api.getSettings(),
      catalog,
    ] as const)
    if (generation !== dataLoadGeneration) return

    const [connectionsResult, nodesResult, combosResult, keysResult, settingsResult] = results
    connections = retainOnFailure(connectionsResult, connections)
    connectionsError = connectionsResult.status === 'rejected' ? errorMessage(connectionsResult.reason) : ''
    connectionsLoaded = true
    providerNodes = retainOnFailure(nodesResult, providerNodes)
    providerNodesError = nodesResult.status === 'rejected' ? errorMessage(nodesResult.reason) : ''
    providerNodesLoading = false
    combos = retainOnFailure(combosResult, combos)
    combosError = combosResult.status === 'rejected' ? errorMessage(combosResult.reason) : ''
    combosLoaded = true
    apiKeys = retainOnFailure(keysResult, apiKeys)
    apiKeysError = keysResult.status === 'rejected' ? errorMessage(keysResult.reason) : ''
    apiKeysLoaded = true
    settings = retainOnFailure(settingsResult, settings)
    settingsError = settingsResult.status === 'rejected' ? errorMessage(settingsResult.reason) : ''
    if (settingsResult.status === 'fulfilled') setDisplayCurrency(settingsResult.value.displayCurrency)
    settingsDataLoaded = true

    connectionsLoading = !connectionsLoaded
    combosLoading = !combosLoaded
    settingsLoading = !settingsDataLoaded
    apiKeysLoading = !apiKeysLoaded
    settingsLoaded = settingsDataLoaded
    isLoading = false
  }

  function errorMessage(error: unknown): string {
    return error instanceof Error ? error.message : String(error)
  }

  function retryConnections() { return loadData() }
  function retryCombos() { return loadData() }
  function retrySettings() { return loadData() }
  function retryApiKeys() { return loadData() }
  function retryProviderNodes() { return loadData() }

  const providerData = $derived({
    connections,
    connectionsLoading,
    connectionsError,
    retryConnections,
    settings,
    settingsLoading,
    settingsError,
    retrySettings,
    providerNodes,
    providerNodesLoading,
    providerNodesError,
    retryProviderNodes,
  })
  const mediaData = $derived({
    connections,
    connectionsLoading,
    connectionsError,
    retryConnections,
    settings,
    settingsLoading,
    settingsError,
    retrySettings,
    apiKeys,
    apiKeysLoading,
    apiKeysError,
    retryApiKeys,
  })
  const providerDetailData = $derived({
    connections,
    connectionsLoading,
    connectionsError,
    retryConnections,
    settings,
    settingsLoading,
    settingsError,
    retrySettings,
    apiKeys,
    apiKeysLoading,
    apiKeysError,
    retryApiKeys,
    providerNodes,
    providerNodesLoading,
    providerNodesError,
    retryProviderNodes,
  })
  const mediaWebData = $derived({
    connections,
    connectionsLoading,
    connectionsError,
    retryConnections,
    providerNodes,
    providerNodesLoading,
    providerNodesError,
    retryProviderNodes,
  })

  async function checkAuth() {
    try {
      const authStatus = await api.checkRequireLogin()
      requireLogin = !!authStatus.requireLogin
      clientEmail = authStatus.clientEmail || null
      if (requireLogin) {
        // When login is required, only the server-verified session cookie is authoritative.
        isAuthenticatedState = !!authStatus.authenticated
        if (!isAuthenticatedState) {
          sessionStorage.removeItem('9router_auth')
          localStorage.removeItem('9router_auth')
        }
      } else {
        isAuthenticatedState = true
      }
    } catch {
      requireLogin = false
      isAuthenticatedState = true
    } finally {
      isAuthChecking = false
      document.getElementById('boot-frame')?.remove()
      document.documentElement.classList.remove('boot-ready')
    }
  }

  onMount(() => {
    applyAnimationLevel()
    // A share link is read from the fragment on mount, and from the login stash
    // when the redirect to /login lost it. sessionStorage, not localStorage: a
    // pending link must not outlive the tab it was opened in.
    const stashed = sessionStorage.getItem('9router_pending_add')
    if (stashed) sessionStorage.removeItem('9router_pending_add')
    const parsed = parseProviderShareHash(stashed || window.location.hash)
    if (Array.isArray(parsed)) pendingAddLinks = parsed
    else if (parsed) pendingAddLinks = [parsed]
    // ?import=1 opens the paste surface directly. It is stashed for the same
    // reason the fragment is: navigate('login', true) drops the query string, so
    // an operator who arrives unauthenticated would otherwise land on the
    // dashboard instead of the paste surface.
    if (new URLSearchParams(window.location.search).get('import') === '1') {
      sessionStorage.setItem('9router_pending_import', '1')
    }
    if (sessionStorage.getItem('9router_pending_import') === '1') {
      sessionStorage.removeItem('9router_pending_import')
      isImportOpen = true
    }
    // Ctrl+K / Cmd+K opens the search palette from anywhere in the dashboard.
    // The guard on the modifier is what keeps a bare "k" from opening it while
    // the operator types in a field.
    function handlePaletteShortcut(event: KeyboardEvent) {
      if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 'k') {
        event.preventDefault()
        if (!clientEmail) isPaletteOpen = !isPaletteOpen
      }
    }
    window.addEventListener('keydown', handlePaletteShortcut)
    // The owner is told of failed upstream requests with the provider's own status and text.
    const pollErrors = requestErrorPoller((event) => {
      const { title, message } = formatRequestErrorToast(event)
      notifications.addNotification({ type: 'error', title, message, duration: 12000 })
    })
    const errorInterval = setInterval(() => {
      if (document.hidden || isAuthChecking || clientEmail || (requireLogin && !isAuthenticatedState)) return
      pollErrors().catch(() => {})
    }, 2000)
    const unsubscribeUnauthorized = onUnauthorized(() => {
      clientEmail = null
      isAuthenticatedState = false
      requireLogin = true
      if (activeTab !== 'login') {
        navigate('login', true)
      }
    })

    checkAuth().then(() => {
      if (requireLogin && !isAuthenticatedState) {
        if (activeTab !== 'login') {
          navigate('login', true)
        }
      } else {
        if (activeTab === 'login') {
          navigate('endpoint', true)
        }
        loadData()
      }
    })

    const rawPath = window.location.pathname.replace(/\/+$/, '') || '/'
    if (isAuthenticatedState && (rawPath === '/' || rawPath === '/dashboard')) {
      window.history.replaceState({ tab: activeTab }, '', TAB_ROUTES[activeTab])
    }

    function handlePopState() {
      activeTab = pathToTab(window.location.pathname)
      selectedProviderId = parseProviderId(window.location.pathname)
      selectedMedia = parseMediaProvider(window.location.pathname)
    }
    window.addEventListener('popstate', handlePopState)

    // Tabs whose own content is drawn from `connections` / `providerNodes`.
    // Every other tab (Usage, Quota, Token Saver, Settings, …) renders
    // nothing from these lists, so the poll below would be re-fetching 28 KB
    // every ten seconds for a page that cannot change.
    const READS_CONNECTIONS: ActiveTab[] = [
      'endpoint',
      'connections',
      'combos',
      'proxy-pools',
      'media-embedding',
      'media-image',
      'media-tts',
      'media-stt',
      'media-video',
      'media-systemone',
      'media-web',
    ]
    const interval = setInterval(async () => {
      if (typeof document !== 'undefined' && document.hidden) return
      if (requireLogin && !isAuthenticatedState) return
      // A tab that does not draw these lists gets them from the navigation
      // that leaves it: `loadData()` runs on the way in, so the poll only has
      // to keep an already-visible list fresh.
      if (clientEmail || !READS_CONNECTIONS.includes(activeTab)) return
      try {
        const [connsRes, nodesRes] = await Promise.all([
          api.getConnections().catch(() => null),
          api.getProviderNodes().catch(() => null)
        ])
        if (connsRes) connections = connsRes
        if (nodesRes) providerNodes = nodesRes
      } catch {
        // silent refresh error
      }
    }, 10000)

    return () => {
      clearInterval(interval)
      clearInterval(errorInterval)
      window.removeEventListener('popstate', handlePopState)
      window.removeEventListener('keydown', handlePaletteShortcut)
      unsubscribeUnauthorized()
    }
  })

  let activeConnectionsCount = $derived(connections.filter((c) => c.isActive === 1).length)
  // Connections whose last probe or request failed. `lastError` is what the
  // detail page reads, so the badge counts the same thing the operator would
  // see there rather than a second opinion about health.
  let failingConnections = $derived(
    connections.filter((c) => c.isActive === 1 && !!c.lastError).length
  )
  let selectedMediaCatalogItem = $derived.by(() => {
    if (!catalogLoaded || !selectedMedia) return null
    return PROVIDER_CATALOG.find((p) => p.id === selectedMedia!.providerId) || null
  })
  let selectedProviderMeta = $derived.by(() => {
    if (selectedMedia && selectedMediaCatalogItem) {
      return {
        id: selectedMedia.providerId,
        name: selectedMediaCatalogItem.name || selectedMedia.providerId
      }
    }
    if (activeTab !== 'connections' || !selectedProviderId) return null
    const node = providerNodes.find((n) => n.id === selectedProviderId)
    const cat = catalogLoaded
      ? PROVIDER_CATALOG.find((p) => p.id === selectedProviderId)
      : undefined
    return {
      id: selectedProviderId,
      name: node?.name || cat?.name || selectedProviderId
    }
  })
  const pageMeta: Record<ActiveTab, { title: string; description: string }> = {
    login: { title: 'Login', description: `Authenticate to access ${BRAND.name}` },
    endpoint: { title: 'Endpoint & Key', description: 'API endpoint and key configuration' },
    playground: { title: 'Playground', description: 'Try chat, images, speech, transcription, embeddings and video through the gateway' },
    chaos: { title: 'Chaos Mode', description: 'Send one task to many providers and compare the answers' },
    connections: { title: 'Providers & Endpoints', description: 'Manage your AI provider connections' },
    models: { title: 'Models', description: 'Choose which models /v1/models publishes' },
    combos: { title: 'Combo & Routing', description: 'Model combos and failover strategies' },
    // The two moved tabs are sections of the Usage page, so the TopBar keeps
    // the Usage title and the section's own header below it names the section.
    'usage-cache': { title: 'Usage & Analytics', description: 'Monitor your API usage, token consumption, and request logs' },
    'usage-compression': { title: 'Usage & Analytics', description: 'Monitor your API usage, token consumption, and request logs' },
    analytics: { title: 'Usage & Analytics', description: 'Monitor your API usage, token consumption, and request logs' },
    quota: { title: 'Quota Tracker', description: 'Track and manage your API quota limits' },
    'token-saver': { title: 'Token Saver', description: 'Compress prompts and outputs to save tokens' },
    'cli-tools': { title: 'CLI Tools', description: 'Configure CLI tools and API keys' },
    'media-embedding': { title: 'Embedding Models', description: 'Vector embeddings and semantic retrieval' },
    'media-image': { title: 'Text to Image', description: 'Image generation and transformation models' },
    'media-tts': { title: 'Text to Speech', description: 'Voice synthesis and audio generation models' },
    'media-stt': { title: 'Speech to Text', description: 'Audio transcription and speech recognition models' },
    'media-video': { title: 'Video', description: 'Manage your Video providers' },
    'media-systemone': { title: 'System One', description: 'Structured state evaluation models' },
    'media-web': { title: 'Web Fetch & Search', description: 'Configure web search and scrape tools' },
    'proxy-pools': { title: 'Proxy Pools', description: 'Manage your proxy pool configurations' },
    'model-breakers': { title: 'Model Breakers', description: 'See which model is being held back, and lift the hold' },
    skills: { title: 'Agent Skills', description: `Paste a link to your AI to use ${BRAND.name}. Nothing to install` },
    'console-log': { title: 'Logs', description: 'Server console, requests, activity and proxy attempts' },
    terminal: { title: 'Logs', description: 'Server console, requests, activity and proxy attempts' },
    settings: { title: 'Settings', description: 'Manage your preferences and configuration' },
    security: {
      title: 'Security',
      description: 'Encrypt provider credentials at rest, and scan prompts for personal data and injection attempts before they leave the gateway',
    },
    plans: { title: 'Plans', description: 'Per-key quota plans and policy resolution' },
    jailbreak: { title: 'Persona', description: 'Per-model system-prompt injection and Gemini safety bypass' },
    keys: { title: 'Endpoint & Key', description: 'API endpoint and key configuration' },
  }

  let isUpdateModalOpen = $state(false)
  let systemUpdateInfo = $state<SystemVersionInfo | null>(null)
</script>

{#if isOAuthCallback}
  <OAuthCallbackView />
{:else if isAuthChecking}
  <div aria-busy="true"></div>
{:else if (requireLogin && !isAuthenticatedState) || activeTab === 'login'}
  <LoginView
    onSuccess={async () => {
      // Who signed in decides the pages shown.
      await checkAuth()
      isAuthenticatedState = true
      loadData()
      if (activeTab === 'login') {
        navigate('endpoint')
      }
    }}
  />
{:else}
  <div class="flex h-screen w-full overflow-hidden bg-bg text-text-main font-body transition-colors duration-300">
    <Toasts />
    {#if isImportOpen}
      <ImportProviderModal
        isOpen
        onClose={() => {
          isImportOpen = false
          // Drop ?import=1 so a reload does not reopen the modal.
          if (typeof window !== 'undefined' && window.location.search.includes('import=1')) {
            const url = new URL(window.location.href)
            url.searchParams.delete('import')
            window.history.replaceState({ tab: activeTab }, '', url.pathname + url.hash)
          }
        }}
        onImport={(links) => {
          isImportOpen = false
          pendingAddLinks = links
        }}
      />
    {/if}
    {#if pendingAddLinks.length}
      <AddProviderFromLinkModal
        isOpen
        links={pendingAddLinks}
        onClose={() => (pendingAddLinks = [])}
        onDone={(prov, added, skipped) => {
          pendingAddLinks = []
          loadData()
          navigate('connections', false, prov)
          if (added > 0 || skipped > 0) {
            notifications.success(`${added} model(s) added to ${prov}${skipped ? `, ${skipped} skipped` : ''}`)
          } else {
            notifications.success(`Provider ${prov} added`)
          }
        }}
      />
    {/if}
    <!-- Mobile sidebar drawer backdrop -->
    {#if isMobileMenuOpen}
      <div
        class="fixed inset-0 z-40 bg-black/50 lg:hidden"
        onclick={() => (isMobileMenuOpen = false)}
        onkeydown={(e) => e.key === 'Escape' && (isMobileMenuOpen = false)}
        role="button"
        tabindex="-1"
        aria-label="Close menu backdrop"
      ></div>
    {/if}

    <!-- Left Sidebar -->
    <!-- z-50 is the mobile drawer's layer, above its backdrop at z-40. On
         desktop the wrapper returns to normal flow (lg:static), and an index
         there made it a sibling stacking context above the content column:
         every dialog opened inside <main> painted underneath the sidebar and
         lost its left edge (issue #729). lg:z-auto drops the index exactly
         where the drawer becomes the static column. -->
    <div
      class="fixed inset-y-0 left-0 z-50 lg:static lg:z-auto transition-transform duration-300 transform lg:transform-none {isMobileMenuOpen
        ? 'translate-x-0'
        : '-translate-x-full lg:translate-x-0 pointer-events-none lg:pointer-events-auto'}"
    >
      <Sidebar
        loading={isAuthChecking || isLoading}
        bind:activeTab
        navigate={(tab, replace) => {
          navigate(tab, replace, null)
        }}
        activeConnections={activeConnectionsCount}
        totalConnections={connections.length}
        comboCount={combos.length}
        apiKeyCount={apiKeys.length}
        failingConnections={failingConnections}
        onClose={() => (isMobileMenuOpen = false)}
        bind:showUpdateModal={isUpdateModalOpen}
        bind:updateInfo={systemUpdateInfo}
        hiddenNav={hiddenNav}
        navOrder={navOrder}
        brandName={settings.appName || ''}
        brandLogo={settings.appLogoUrl || ''}
        {clientEmail}
      />
    </div>

    <!-- Global Update Modal & Disconnected Overlay outside of transform containers -->
    <UpdateModal
      bind:isOpen={isUpdateModalOpen}
      updateInfo={systemUpdateInfo}
    />
    <!-- Global search: Ctrl+K / Cmd+K, or the button in the top bar. -->
    <CommandPalette
      bind:isOpen={isPaletteOpen}
      onClose={() => (isPaletteOpen = false)}
      onNavigate={(route) => {
        // The palette hands back a route, not a tab: a model row points at the
        // endpoint page and a provider row at the providers page, so the route
        // is the only thing every row has in common.
        window.history.pushState({}, '', route)
        activeTab = pathToTab(route)
        selectedProviderId = parseProviderId(route)
        selectedMedia = parseMediaProvider(route)
      }}
    />

    <!-- Main Viewport (TopBar + Scrollable Canvas) -->
    <div class="flex-1 flex flex-col min-w-0 h-full relative isolate">
      <TopBar
        {activeTab}
        pageTitle={pageMeta[activeTab]?.title}
        pageDescription={pageMeta[activeTab]?.description}
        selectedProvider={selectedProviderMeta}
        onBackToProviders={() => navigate('connections', false, null)}
        onMenuClick={() => (isMobileMenuOpen = !isMobileMenuOpen)}
        onLogout={() => {
          clientEmail = null
          isAuthenticatedState = false
          navigate('login')
        }}
        onOpenSearch={() => (isPaletteOpen = true)}
        onOpenProvider={(id) => navigate('connections', false, id)}
        requireLogin={requireLogin || !!clientEmail}
        client={!!clientEmail}
      />

      <!-- Canvas padding steps down on a phone: p-6/p-10 is a desktop
           register, a 390px viewport gets half of it, and the bottom inset
           keeps the iOS home indicator off the last control. -->
      <main
        class="flex-1 overflow-y-auto custom-scrollbar px-4 py-4 sm:p-6 lg:p-8 pb-safe {activeTab === 'models'
          ? 'flex flex-col overflow-hidden'
          : ''}"
      >
        <div class="mx-auto w-full {activeTab === 'console-log' || activeTab === 'terminal' ? '' : 'max-w-7xl'} {activeTab === 'models' ? 'flex min-h-0 flex-1 flex-col' : ''}">
          {#if catalogFailed && !connectionsError}
            <div class="mb-4 text-sm text-danger" role="alert">
              Could not load the provider list.
              <button type="button" class="ml-1 font-medium underline" onclick={loadData}>Retry</button>
            </div>
          {/if}
          {#key catalogRecoveries}
          {#if isLoading && activeTab === 'endpoint'}
            <Skeleton variant="table" rows={5} />
          {:else if clientEmail && activeTab === 'connections'}
            <ClientProviders />
          {:else if clientEmail && activeTab === 'quota'}
            <ClientQuota />
          {:else if clientEmail && activeTab === 'token-saver'}
            <ClientTokenSaver />
          {:else if clientEmail && activeTab !== 'playground'}
            <ClientUsage />
          {:else if activeTab === 'endpoint'}
            <EndpointView {apiKeys} {settings} apiKeysLoading={apiKeysLoading} apiKeysError={apiKeysError} retryApiKeys={retryApiKeys} onRefresh={loadData} navigate={(tab) => navigate(tab)} />
          {:else if activeTab === 'playground'}
            <PlaygroundView client={!!clientEmail} />
          {:else if activeTab === 'chaos'}
            <ChaosView />
          {:else if activeTab === 'connections'}
            <ConnectionsView
              {...providerData}
              onRefresh={loadData}
              bind:selectedProviderId
              onSelectProvider={(id) => navigate('connections', false, id)}
              onBackToOverview={() => navigate('connections', false, null)}
              onImport={() => (isImportOpen = true)}
            />
          {:else if activeTab === 'models'}
            <ModelsView onOpenProviders={() => navigate('connections')} />
          {:else if activeTab === 'combos'}
            <CombosView {combos} {connections} {providerNodes} {settings} combosLoading={combosLoading} combosError={combosError} retryCombos={retryCombos} settingsLoading={settingsLoading} settingsError={settingsError} retrySettings={retrySettings} onRefresh={loadData} bind:isCreatingOpen={isCreateComboOpen} />
          {:else if activeTab === 'analytics' || activeTab === 'usage-cache' || activeTab === 'usage-compression'}
            <!-- Cache and Compression Analytics are Usage sections (#200);
                 AnalyticsView renders all four sections under one header. -->
            <AnalyticsView {connections} {providerNodes} tab={activeTab} onNavigate={(next) => navigate(next)} />
          {:else if activeTab === 'quota'}
            <QuotaTrackerView connectionsLoading={connectionsLoading} connectionsError={connectionsError} retryConnections={retryConnections} />
          {:else if activeTab === 'token-saver'}
            <TokenSaverView {settings} settingsLoading={settingsLoading} settingsError={settingsError} retrySettings={retrySettings} onRefresh={loadData} />
          {:else if activeTab === 'cli-tools'}
            <CliToolsView {apiKeys} onRefresh={loadData} />
          {:else if activeTab === 'media-embedding'}
            {#if selectedMedia && selectedMediaCatalogItem}
              <MediaProviderDetail
                provider={selectedMediaCatalogItem}
                kind="embedding"
                {...providerDetailData}
                onBack={() => {
                  selectedMedia = null
                  navigate('media-embedding')
                }}
                onRefresh={loadData}
              />
            {:else}
              <MediaKindView
                kind="embedding"
                {...mediaData}
                {combos}
                onRefresh={loadData}
                onSelectProvider={(kind, id) => navigateMediaProvider(kind, id)}
              />
            {/if}
          {:else if activeTab === 'media-image'}
            {#if selectedMedia && selectedMediaCatalogItem}
              <MediaProviderDetail
                provider={selectedMediaCatalogItem}
                kind="image"
                {...providerDetailData}
                onBack={() => {
                  selectedMedia = null
                  navigate('media-image')
                }}
                onRefresh={loadData}
              />
            {:else}
              <MediaKindView
                kind="image"
                {...mediaData}
                {combos}
                onRefresh={loadData}
                onSelectProvider={(kind, id) => navigateMediaProvider(kind, id)}
              />
            {/if}
          {:else if activeTab === 'media-tts'}
            {#if selectedMedia && selectedMediaCatalogItem}
              <MediaProviderDetail
                provider={selectedMediaCatalogItem}
                kind="tts"
                {...providerDetailData}
                onBack={() => {
                  selectedMedia = null
                  navigate('media-tts')
                }}
                onRefresh={loadData}
              />
            {:else}
              <MediaKindView
                kind="tts"
                {...mediaData}
                {combos}
                onRefresh={loadData}
                onSelectProvider={(kind, id) => navigateMediaProvider(kind, id)}
              />
            {/if}
          {:else if activeTab === 'media-stt'}
            {#if selectedMedia && selectedMediaCatalogItem}
              <MediaProviderDetail
                provider={selectedMediaCatalogItem}
                kind="stt"
                {...providerDetailData}
                onBack={() => {
                  selectedMedia = null
                  navigate('media-stt')
                }}
                onRefresh={loadData}
              />
            {:else}
              <MediaKindView
                kind="stt"
                {...mediaData}
                {combos}
                onRefresh={loadData}
                onSelectProvider={(kind, id) => navigateMediaProvider(kind, id)}
              />
            {/if}
          {:else if activeTab === 'media-video'}
            {#if selectedMedia && selectedMediaCatalogItem}
              <MediaProviderDetail
                provider={selectedMediaCatalogItem}
                kind="video"
                {...providerDetailData}
                onBack={() => {
                  selectedMedia = null
                  navigate('media-video')
                }}
                onRefresh={loadData}
              />
            {:else}
              <MediaKindView
                kind="video"
                {...mediaData}
                {combos}
                onRefresh={loadData}
                onSelectProvider={(kind, id) => navigateMediaProvider(kind, id)}
              />
            {/if}
          {:else if activeTab === 'media-systemone'}
            {#if selectedMedia && selectedMediaCatalogItem}
              <MediaProviderDetail
                provider={selectedMediaCatalogItem}
                kind={selectedMedia.kind as any}
                {...providerDetailData}
                onBack={() => {
                  selectedMedia = null
                  navigate('media-systemone')
                }}
                onRefresh={loadData}
              />
            {:else}
              <MediaKindView
                kind="systemone"
                {...mediaData}
                {combos}
                onRefresh={loadData}
                onSelectProvider={(kind, id) => navigateMediaProvider(kind, id)}
              />
            {/if}
          {:else if activeTab === 'media-web'}
            {#if selectedMedia && selectedMediaCatalogItem}
              <MediaProviderDetail
                provider={selectedMediaCatalogItem}
                kind={selectedMedia.kind as any}
                {...providerDetailData}
                onBack={() => {
                  selectedMedia = null
                  navigate('media-web')
                }}
                onRefresh={loadData}
              />
            {:else}
              <MediaWebView
                {...mediaWebData}
                {combos}
                onRefresh={loadData}
                onSelectProvider={(kind, id) => navigateMediaProvider(kind, id)}
              />
            {/if}
          {:else if activeTab === 'proxy-pools'}
            <ProxyPoolsView />
          {:else if activeTab === 'model-breakers'}
            <ModelBreakerView />
          {:else if activeTab === 'skills'}
            <SkillsView />
          {:else if activeTab === 'console-log' || activeTab === 'terminal'}
            <LogsView />
          {:else if activeTab === 'settings'}
            <ProfileSettingsView {settings} settingsLoading={settingsLoading} settingsError={settingsError} retrySettings={retrySettings} onRefresh={loadData} />
          {:else if activeTab === 'security'}
            <SecurityPanel />
          {:else if activeTab === 'plans'}
            <PlansView />
          {:else if activeTab === 'jailbreak'}
            <JailbreakView />
          {/if}
          {/key}
        </div>
      </main>
    </div>
  </div>
{/if}
