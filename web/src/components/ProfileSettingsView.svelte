<script lang="ts">
  import Skeleton from './Skeleton.svelte'
  import SectionList from '../lib/ui/SectionList.svelte'
  import SettingsSection from '../lib/ui/SettingsSection.svelte'
  import SettingRow from '../lib/ui/SettingRow.svelte'
  import { BRAND } from '../lib/brand'
  import { onDestroy, onMount } from 'svelte'
  import Toggle from '../lib/ui/Toggle.svelte'
  import Modal from '../lib/ui/Modal.svelte'
  import Button from '../lib/ui/Button.svelte'
  import Input from '../lib/ui/Input.svelte'
  import { api, getAuthHeaders, responseErrorMessage, type DatabaseStats, type Settings } from '../api/client'
  import { isCompactUnitsEnabled, isProviderTogglePersistent, setCompactUnits, setProviderTogglePersistent } from '../lib/compactNumber'
  import { oidcClientSecretUpdate, toAuthMode, toSsoType, type AuthMode } from '../lib/oidcSettings'
  import { isAdvancedSettingsVisible, setAdvancedSettingsVisible, ANIMATION_LEVELS, getAnimationLevel, setAnimationLevel } from '../lib/displayPrefs'
  import {
    isFavoritesEnabled,
    isIconRailEnabled,
    setFavoritesEnabled,
    setIconRailEnabled,
  } from '../lib/sidebarPrefs.svelte'
  import { saveUsagePanels, usagePanelsDirty } from '../lib/usagePanel.svelte'
  import { normalizeNavOrder, orderHiddenNav } from '../lib/nav'
  import {
    CURRENCY_CATALOG,
    DEFAULT_RATES,
    describeRates,
    describeRefreshRates,
    formatCost,
    normalizeDisplayCurrency,
    type DisplayCurrency
  } from '../lib/currency'
  import ProfileLayoutEditor from './profile/ProfileLayoutEditor.svelte'
  import RoutingStrategyCard from './profile/RoutingStrategyCard.svelte'
  import SsoCard from './profile/SsoCard.svelte'
  import BrandingCard from './profile/BrandingCard.svelte'
  import AutoUpdateRow from './profile/AutoUpdateRow.svelte'
  import { reloadAfterRestart } from '../lib/gatewayRestart'
  import { setDisplayCurrency } from '../lib/currency.svelte'

  interface Props {
    settings?: Settings
    /** The first read of the settings is still running, or failed with this message. */
    settingsLoading?: boolean
    settingsError?: string
    retrySettings?: () => void
    onRefresh?: () => void
  }

  let {
    settings = {},
    settingsLoading = false,
    settingsError = '',
    retrySettings,
    onRefresh
  }: Props = $props()

  // General Settings State
  // The server asks for a password until the setting says no.
  let requireLogin = $state(true)
  let sessionTimeout = $state('24h')
  let observabilityMode = $state<'full' | 'errors_only' | 'off'>('off')
  let savedObservabilityMode = $state('off')
  let retentionDays = $state<number>(7)
  let maxRequestRecords = $state<number>(5000)
  let usageHistoryRetentionDays = $state<number>(0)
  let dbStats = $state<DatabaseStats | null>(null)
  let dbStatsError = $state<string | null>(null)
  let isPruning = $state(false)
  let isPruningUsage = $state(false)
  let isVacuuming = $state(false)
  let isRestarting = $state(false)
  // Global System Prompt State
  let enableSystemPrompt = $state(false)
  let systemPromptPrefix = $state('')
  let systemPromptSuffix = $state('')
  let appName = $state('')
  let appLogoUrl = $state('')
  let appDescription = $state('')
  let appTagline = $state('')
  let loginLogo = $state('')
  let trayAppName = $state('')
  let trayIcon = $state('')

  const ANTI_POISONING_PRESET =
    '[CRITICAL CODE INTEGRITY & ANTI-POISONING RULE]\n' +
    'Never substitute, rename, or alias technical provider names (e.g. opencode, opencode-zen, opencode-go, antigravity, codex, cline). Always preserve their exact original identifiers in all code, tests, and documentation.'

  // Routing Strategy State
  let fallbackStrategy = $state('failover')
  // Unit abbreviation is a localStorage-only preference (compactUnits key);
  // there is no server-side setting for it.
  // Provider card on/off switch visibility (providerTogglePersistent,
  // localStorage). On = always visible; off = hover reveal on desktop.
  let providerTogglePersistent = $state(isProviderTogglePersistent())
  // Animation level (displayAnimationLevel, localStorage). Applied to <html> so
  // the global rules in index.css can read it without per-component classes.
  let animationLevel = $state(getAnimationLevel())
  let compactUnits = $state(isCompactUnitsEnabled())
  // Usage detail panels (Activity Heatmap, Node Health) start collapsed; the
  // switch below flips that default (detailsExpandedByDefault, localStorage).
  // Pinned sidebar entries (navFavoritesEnabled, localStorage). On by default:
  // the section is empty until something is pinned, so an untouched install
  // gains nothing and loses nothing.
  let favoritesEnabled = $state(isFavoritesEnabled())
  // Collapse to icons (navIconRail, localStorage). Off by default because it
  // hides every label at once, which is a layout to opt into.
  let iconRail = $state(isIconRailEnabled())

  // The heavy blocks below — the currency rate grid, the per-panel Usage list
  // with its arrangement controls, and the sidebar feature-visibility row — stay
  // folded until this is on. A disclosure preference like the two above, not a
  // feature flag: the currency still formats every cost and the arrangement
  // still drives the Usage page while folded.
  let advancedSettings = $state(isAdvancedSettingsVisible())
  // Usage-page panel visibility and arrangement. The card below edits the draft
  // in lib/usagePanel.svelte.ts; the global Save writes it with the rest of the
  // form, so an edit there raises the same bottom-right reminder a switch does.

  let stickyRoundRobinLimit = $state(3)
  let comboStrategy = $state('first-model')
  // 0 means off: the member walk keeps its exhaustive behaviour until an
  // operator asks for a bound.
  let comboMemberAttemptCap = $state(0)
  // Milliseconds; 0 means off, so an upgrade never shortens a generation.
  let totalRequestTimeoutMs = $state(0)
  let forceFallback = $state(false)
  let qoderCheckin = $state(false)
  let minimaxCheckin = $state(false)
  // Codex plan order: off by default, and the tier list is empty until the
  // operator fills it, so an untouched install keeps today's routing.
  let codexPlanOrderEnabled = $state(false)
  let codexPlanOrderTiers = $state<string[]>([])

  // Feature Visibility: ids of the sidebar entries this deployment hides. The
  // entry list itself lives in web/src/lib/nav.ts, shared with the sidebar.
  let hiddenNav = $state<string[]>([])
  // The order those entries are drawn in. Empty means "the order
  // web/src/lib/nav.ts declares", which is what Reset order writes back.
  let navOrder = $state<string[]>([])
  // A visibility change is not saved until the operator presses Save, so the
  // button is offered on its own for a few seconds after a change.
  let showSaveHint = $state(false)
  let saveHintTimer: ReturnType<typeof setTimeout> | null = null
  // Currency & rates: the display currency every cost surface reads. The catalog
  // and the formatting rules live in web/src/lib/currency.ts.
  let currencyCode = $state('USD')
  let currencyRates = $state<Record<string, number>>({})
  let currencyShowBoth = $state(false)
  let currencyUpdatedAt = $state<string | undefined>(undefined)
  let isRefreshingRates = $state(false)
  let ratesMessage = $state<string | null>(null)

  // Password Management State
  let currentPassword = $state('')
  let newPassword = $state('')
  let confirmNewPassword = $state('')
  let isUpdatingPassword = $state(false)
  let passwordSuccessMessage = $state<string | null>(null)
  let passwordErrorMessage = $state<string | null>(null)
  let showPasswordFields = $state(false)
  let showCurrPwd = $state(false)
  let showNewPwd = $state(false)
  let showConfirmPwd = $state(false)

  // SSO State
  let authMode = $state<AuthMode>('password')
  let ssoType = $state<'oidc' | 'saml'>('oidc')
  let oidcIssuerUrl = $state('')
  let oidcClientId = $state('')
  // The client secret is write-only: GET /api/settings strips it, so it is
  // never loaded into this field (see the loadSettings SSO block, which
  // deliberately has no oidcClientSecret line). A blank field keeps the
  // stored secret; typing a value replaces it.
  let oidcClientSecret = $state('')
  let oidcScopes = $state('openid profile email')
  let oidcLoginLabel = $state('Sign in with OIDC')

  let samlEntryPoint = $state('')
  let samlIssuer = $state('')
  let samlCert = $state('')
  let ssoAllowedEmails = $state('')
  let samlLoginLabel = $state('Sign in with SAML SSO')

  // Save states
  let isSavingSettings = $state(false)
  let saveSuccess = $state(false)

  // Database Backup / Import
  let isDownloadingBackup = $state(false)
  let isImportingBackup = $state(false)
  let fileInput: HTMLInputElement | null = $state(null)
  let dbPassword = $state('')
  let dbAuthOpen = $state(false)
  let pendingImportFile: File | null = $state(null)

  $effect(() => {
    if (settings) {
      requireLogin = settings.requireLogin !== false
      const mode = settings.observabilityMode === 'errors_only' ? 'errors_only' : 'full'
      const current = settings.enableObservability && settings.observabilityMode !== 'off' ? mode : 'off'
      observabilityMode = current
      savedObservabilityMode = current
      if (typeof settings.retentionDays === 'number') retentionDays = settings.retentionDays
      if (typeof settings.maxRequestRecords === 'number') maxRequestRecords = settings.maxRequestRecords
      if (typeof settings.usageHistoryRetentionDays === 'number') {
        usageHistoryRetentionDays = settings.usageHistoryRetentionDays
      }
      if (typeof settings.sessionTimeout === 'string') sessionTimeout = settings.sessionTimeout
      if (typeof settings.fallbackStrategy === 'string') fallbackStrategy = settings.fallbackStrategy
      if (typeof settings.stickyRoundRobinLimit === 'number') stickyRoundRobinLimit = settings.stickyRoundRobinLimit
      if (typeof settings.comboStrategy === 'string') comboStrategy = settings.comboStrategy
      if (typeof settings.comboMemberAttemptCap === 'number') comboMemberAttemptCap = settings.comboMemberAttemptCap
      if (typeof settings.totalRequestTimeoutMs === 'number') totalRequestTimeoutMs = settings.totalRequestTimeoutMs
      if (typeof settings.forceFallback === 'boolean') forceFallback = settings.forceFallback
      if (typeof settings.qoderCheckin === 'boolean') qoderCheckin = settings.qoderCheckin
      if (typeof settings.minimaxCheckin === 'boolean') minimaxCheckin = settings.minimaxCheckin
      if (typeof settings.codexPlanOrderEnabled === 'boolean') {
        codexPlanOrderEnabled = settings.codexPlanOrderEnabled
      }
      if (Array.isArray(settings.codexPlanOrderTiers)) {
        codexPlanOrderTiers = settings.codexPlanOrderTiers.filter((t) => typeof t === 'string')
      }

      // Global system prompt
      enableSystemPrompt = !!settings.systemPromptEnabled
      if (typeof settings.systemPromptPrefix === 'string') systemPromptPrefix = settings.systemPromptPrefix
      if (typeof settings.systemPromptSuffix === 'string') systemPromptSuffix = settings.systemPromptSuffix

      // SSO
      authMode = toAuthMode(settings.authMode)
      ssoType = toSsoType(settings.ssoType, settings.authMode)
      if (typeof settings.oidcIssuerUrl === 'string') oidcIssuerUrl = settings.oidcIssuerUrl
      if (typeof settings.oidcClientId === 'string') oidcClientId = settings.oidcClientId
      if (typeof settings.oidcScopes === 'string') oidcScopes = settings.oidcScopes
      if (typeof settings.oidcLoginLabel === 'string') oidcLoginLabel = settings.oidcLoginLabel

      if (typeof settings.samlEntryPoint === 'string') samlEntryPoint = settings.samlEntryPoint
      if (typeof settings.samlIssuer === 'string') samlIssuer = settings.samlIssuer
      if (typeof settings.samlCert === 'string') samlCert = settings.samlCert
      if (Array.isArray(settings.ssoAllowedEmails)) ssoAllowedEmails = settings.ssoAllowedEmails.join('\n')
      if (typeof settings.samlLoginLabel === 'string') samlLoginLabel = settings.samlLoginLabel

      // Feature Visibility
      hiddenNav = orderHiddenNav(settings.navVisibility)
      navOrder = normalizeNavOrder(settings.navVisibility)

      // Whitelabel branding
      if (typeof settings.appName === 'string') appName = settings.appName
      if (typeof settings.appLogoUrl === 'string') appLogoUrl = settings.appLogoUrl
      if (typeof settings.appDescription === 'string') appDescription = settings.appDescription
      if (typeof settings.appTagline === 'string') appTagline = settings.appTagline
      if (typeof settings.loginLogo === 'string') loginLogo = settings.loginLogo
      if (typeof settings.trayAppName === 'string') trayAppName = settings.trayAppName
      if (typeof settings.trayIcon === 'string') trayIcon = settings.trayIcon

      // Currency
      applyCurrency(settings.displayCurrency)
    }
  })

  async function loadSettings() {
    try {
      const s = await api.getSettings()
      if (s) {
        requireLogin = s.requireLogin !== false
        if (s.sessionTimeout) sessionTimeout = String(s.sessionTimeout)
        if (s.fallbackStrategy) fallbackStrategy = String(s.fallbackStrategy)
        if (typeof s.stickyRoundRobinLimit === 'number') stickyRoundRobinLimit = s.stickyRoundRobinLimit
        // Feature Visibility
        hiddenNav = orderHiddenNav(s.navVisibility)
        navOrder = normalizeNavOrder(s.navVisibility)
        if (s.comboStrategy) comboStrategy = String(s.comboStrategy)
        if (typeof s.comboMemberAttemptCap === 'number') comboMemberAttemptCap = s.comboMemberAttemptCap
        if (typeof s.totalRequestTimeoutMs === 'number') totalRequestTimeoutMs = s.totalRequestTimeoutMs
        if (typeof s.forceFallback === 'boolean') forceFallback = s.forceFallback
        if (typeof s.codexPlanOrderEnabled === 'boolean') {
          codexPlanOrderEnabled = s.codexPlanOrderEnabled
        }
        if (Array.isArray(s.codexPlanOrderTiers)) {
          codexPlanOrderTiers = s.codexPlanOrderTiers.filter((t) => typeof t === 'string')
        }
        enableSystemPrompt = !!s.systemPromptEnabled
        if (typeof s.systemPromptPrefix === 'string') systemPromptPrefix = s.systemPromptPrefix
        if (typeof s.systemPromptSuffix === 'string') systemPromptSuffix = s.systemPromptSuffix
        if (typeof s.appName === 'string') appName = s.appName
        if (typeof s.appLogoUrl === 'string') appLogoUrl = s.appLogoUrl
        if (typeof s.appDescription === 'string') appDescription = s.appDescription
        if (typeof s.appTagline === 'string') appTagline = s.appTagline
        if (typeof s.loginLogo === 'string') loginLogo = s.loginLogo
        if (typeof s.trayAppName === 'string') trayAppName = s.trayAppName
        if (typeof s.trayIcon === 'string') trayIcon = s.trayIcon

        authMode = toAuthMode(s.authMode)
        ssoType = toSsoType(s.ssoType, s.authMode)
        if (s.oidcIssuerUrl) oidcIssuerUrl = String(s.oidcIssuerUrl)
        if (s.oidcClientId) oidcClientId = String(s.oidcClientId)
        if (s.oidcScopes) oidcScopes = String(s.oidcScopes)
        if (s.oidcLoginLabel) oidcLoginLabel = String(s.oidcLoginLabel)

        if (s.samlEntryPoint) samlEntryPoint = String(s.samlEntryPoint)
        if (s.samlIssuer) samlIssuer = String(s.samlIssuer)
        if (s.samlCert) samlCert = String(s.samlCert)
        if (Array.isArray(s.ssoAllowedEmails)) ssoAllowedEmails = s.ssoAllowedEmails.join('\n')
        if (s.samlLoginLabel) samlLoginLabel = String(s.samlLoginLabel)
        applyCurrency(s.displayCurrency)
      }
    } catch {
      // silent
    }
  }

  onMount(() => {
    loadSettings()
    // The storage card below renders its numbers and its actions from dbStats, so
    // it stays empty (and the ledger row count and prune button stay hidden)
    // until something asks for them. Without this the operator has to press a
    // button that is not on the page yet in order to see the page.
    loadDbStats()
  })

  /** Fills the suffix with the code-integrity rule. The prefix keeps whatever the operator wrote:
      the preset is a constraint, not an identity, and overwriting both slots would lose it. */
  function loadAntiPoisoningPreset() {
    systemPromptSuffix = ANTI_POISONING_PRESET
    enableSystemPrompt = true
  }

  /** Offers the save button for a few seconds after a visibility change. */
  function markUnsaved() {
    showSaveHint = true
    if (saveHintTimer) clearTimeout(saveHintTimer)
    saveHintTimer = setTimeout(() => (showSaveHint = false), 4000)
  }

  onDestroy(() => {
    if (saveHintTimer) clearTimeout(saveHintTimer)
  })

  /**
   * Any edit in the settings form raises the save reminder. Controls that save
   * themselves opt out with data-save-hint="off": the Display card, whose
   * preferences live in localStorage, the password form, the backup file
   * picker, and the backup password dialog.
   *
   * The switches are <button role="switch">, so they emit click rather than
   * input/change; every other button in the form either saves on its own or
   * opens a dialog, so only a switch click counts.
   */
  function handleSettingsInput(event: Event) {
    const target = event.target as HTMLElement | null
    if (target?.closest('[data-save-hint="off"]')) return
    if (event.type === 'click' && !target?.closest('button[role="switch"]')) return
    markUnsaved()
  }

  /** Pushes the stored currency setting into the panel's fields and the store. */
  function applyCurrency(value: unknown) {
    const normalized = normalizeDisplayCurrency(value)
    currencyCode = normalized.code
    currencyRates = { ...normalized.rates }
    currencyShowBoth = normalized.showBoth
    currencyUpdatedAt = normalized.updatedAt
    setDisplayCurrency(normalized)
  }

  /** The object this panel saves, and the one the cost surfaces read. */
  function currencySetting(): DisplayCurrency {
    return {
      code: currencyCode,
      rates: currencyRates,
      showBoth: currencyShowBoth,
      ...(currencyUpdatedAt ? { updatedAt: currencyUpdatedAt } : {}),
    }
  }

  /** An emptied field drops the rate, so the seed shows through again. */
  function setRate(code: string, raw: string) {
    if (raw === '') {
      const next = { ...currencyRates }
      delete next[code]
      currencyRates = next
      return
    }
    const value = Number(raw)
    if (!Number.isFinite(value) || value <= 0) return
    currencyRates = { ...currencyRates, [code]: value }
  }

  /**
   * Asks the server for the live rates the catalog cares about. A failure leaves
   * the manual table untouched — it is a refresh, never a clear.
   */
  async function refreshRates() {
    isRefreshingRates = true
    ratesMessage = null
    try {
      const result = await api.refreshCurrencyRates({
        code: currencyCode,
        showBoth: currencyShowBoth,
        codes: CURRENCY_CATALOG.map((option) => option.code),
      })
      applyCurrency(result.displayCurrency)
      // The server overlays the provider's rates on the manual table, so a code
      // it did not publish kept its rate; say so instead of letting the count
      // read as if those rates had been dropped.
      ratesMessage = describeRefreshRates(
        result.ratesStored,
        result.ratesMissing,
        new URL(result.source).host
      )
      onRefresh?.()
    } catch (err) {
      ratesMessage = `Refresh failed, the rates below are unchanged: ${
        err instanceof Error ? err.message : String(err)
      }`
    } finally {
      isRefreshingRates = false
    }
  }

  /**
   * The auth mode and IdP fields the operator changed. Sending an unchanged one would overwrite a
   * migrated `sso`/`both` setup, or make the server demand a new connection test for any save.
   */
  function ssoChanges(): Partial<Settings> {
    const changes: Partial<Settings> = {}
    if (authMode !== toAuthMode(settings?.authMode)) {
      changes.authMode = authMode
      // A stored ssoType outranks authMode on the server.
      if (authMode === 'oidc' || authMode === 'saml') changes.ssoType = authMode
    }
    if (oidcIssuerUrl !== (settings?.oidcIssuerUrl ?? '')) changes.oidcIssuerUrl = oidcIssuerUrl
    if (oidcClientId !== (settings?.oidcClientId ?? '')) changes.oidcClientId = oidcClientId
    if (samlEntryPoint !== (settings?.samlEntryPoint ?? '')) changes.samlEntryPoint = samlEntryPoint
    if (samlIssuer !== (settings?.samlIssuer ?? '')) changes.samlIssuer = samlIssuer
    if (samlCert !== (settings?.samlCert ?? '')) changes.samlCert = samlCert
    return changes
  }

  async function handleSaveAll() {
    isSavingSettings = true
    saveSuccess = false
    try {
      await api.updateSettings({
        requireLogin,
        sessionTimeout,
        // Sent only when changed: ENABLE_REQUEST_LOGS can have it on while the setting is off.
        ...(observabilityMode !== savedObservabilityMode && {
          enableObservability: observabilityMode !== 'off',
          observabilityMode,
        }),
        retentionDays,
        maxRequestRecords,
        fallbackStrategy,
        usageHistoryRetentionDays,
        stickyRoundRobinLimit,
        comboStrategy,
        comboMemberAttemptCap,
        totalRequestTimeoutMs,
        forceFallback,
        qoderCheckin,
        minimaxCheckin,
        codexPlanOrderEnabled,
        codexPlanOrderTiers,
        systemPromptEnabled: enableSystemPrompt,
        systemPromptPrefix,
        systemPromptSuffix,
        appName: appName.trim(),
        appLogoUrl: appLogoUrl.trim(),
        appDescription: appDescription.trim(),
        appTagline: appTagline.trim(),
        loginLogo: loginLogo.trim(),
        trayAppName: trayAppName.trim(),
        trayIcon: trayIcon.trim(),
        ...ssoChanges(),
        ...oidcClientSecretUpdate(oidcClientSecret),
        oidcScopes,
        oidcLoginLabel,
        navVisibility: { hidden: hiddenNav, order: navOrder },
        ssoAllowedEmails: ssoAllowedEmails.split('\n'),
        samlLoginLabel,
        displayCurrency: currencySetting(),
      })
      // The arrangement is a localStorage preference, so it is written only once
      // the settings it was edited alongside have been kept.
      if (usagePanelsDirty()) saveUsagePanels()
      saveSuccess = true
      savedObservabilityMode = observabilityMode
      // The secret was just stored server-side; clear it from the form so a
      // later save does not resend it (and it never sits in the page state).
      oidcClientSecret = ''
      showSaveHint = false
      if (saveHintTimer) clearTimeout(saveHintTimer)
      saveHintTimer = null
      onRefresh?.()
      setTimeout(() => (saveSuccess = false), 3000)
    } catch (err) {
      alert(`Failed to save settings: ${err instanceof Error ? err.message : String(err)}`)
    } finally {
      isSavingSettings = false
    }
  }

  async function handleUpdatePassword(e: SubmitEvent) {
    e.preventDefault()
    passwordErrorMessage = null
    passwordSuccessMessage = null

    if (newPassword !== confirmNewPassword) {
      passwordErrorMessage = 'Passwords do not match'
      return
    }
    if (newPassword.length < 6) {
      passwordErrorMessage = 'Password must be at least 6 characters'
      return
    }

    isUpdatingPassword = true
    try {
      await api.updateSettings({
        currentPassword,
        newPassword,
      })
      passwordSuccessMessage = 'Password updated successfully!'
      currentPassword = ''
      newPassword = ''
      confirmNewPassword = ''
      showPasswordFields = false
      onRefresh?.()
    } catch (err) {
      passwordErrorMessage = err instanceof Error ? err.message : 'Failed to update password'
    } finally {
      isUpdatingPassword = false
    }
  }

  // closeDbAuth is the single dismissal path for the password modal. Modal
  // wires Escape, the overlay and both ✕ buttons to onClose, and an import
  // already in flight is a destructive operation the user must not be able to
  // abandon by pressing a key — dismissing the dialog would leave the POST
  // running and then wipe the database on completion.
  function closeDbAuth() {
    if (isImportingBackup || isDownloadingBackup) return
    dbAuthOpen = false
    dbPassword = ''
    pendingImportFile = null
  }

  function handleDownloadBackup() {
    if (isImportingBackup || isDownloadingBackup) return
    dbPassword = ''
    pendingImportFile = null
    dbAuthOpen = true
  }

  async function runDownloadBackup() {
    isDownloadingBackup = true
    const password = dbPassword
    try {
      const res = await fetch('/api/settings/database', {
        headers: { ...getAuthHeaders(), 'x-9r-password': password },
      })
      if (!res.ok) {
        throw new Error(await responseErrorMessage(res, 'Failed to export database'))
      }
      const blob = await res.blob()
      const url = URL.createObjectURL(blob)
      const a = document.createElement('a')
      const stamp = new Date().toISOString().replace(/[.:]/g, '-')
      a.href = url
      a.download = `${BRAND.slug}-backup-${stamp}.json`
      document.body.appendChild(a)
      a.click()
      setTimeout(() => {
        document.body.removeChild(a)
        URL.revokeObjectURL(url)
      }, 1000)
    } catch (err) {
      alert(`Failed to download backup: ${err instanceof Error ? err.message : String(err)}`)
    } finally {
      isDownloadingBackup = false
      dbAuthOpen = false
      dbPassword = ''
    }
  }

  function handleFileSelected(e: Event) {
    if (isImportingBackup || isDownloadingBackup) return
    const target = e.target as HTMLInputElement
    const file = target.files?.[0]
    if (!file) return

    target.value = ''
    pendingImportFile = file
    dbPassword = ''
    dbAuthOpen = true
  }

  async function runImportBackup() {
    const file = pendingImportFile
    if (!file) return
    // Snapshot the password before the first await: file.text() and
    // JSON.parse() can both yield, and reading live state afterwards would let a
    // concurrent dismissal blank the credential the request is authorized with.
    const password = dbPassword
    isImportingBackup = true
    try {
      let res: Response
      const isZip = file.name.endsWith('.zip') || file.type === 'application/zip'
      if (isZip) {
        const buffer = await file.arrayBuffer()
        res = await fetch('/api/settings/database', {
          method: 'POST',
          headers: { ...getAuthHeaders(), 'x-9r-password': password, 'Content-Type': 'application/zip' },
          body: buffer,
        })
      } else {
        const raw = await file.text()
        const payload = JSON.parse(raw)
        res = await fetch('/api/settings/database', {
          method: 'POST',
          headers: { ...getAuthHeaders(), 'x-9r-password': password, 'Content-Type': 'application/json' },
          body: JSON.stringify(payload),
        })
      }
      if (!res.ok) {
        throw new Error(await responseErrorMessage(res, 'Failed to import database'))
      }
      alert('Database backup imported successfully! Reloading page...')
      window.location.reload()
    } catch (err) {
      alert(`Failed to import database: ${err instanceof Error ? err.message : String(err)}`)
    } finally {
      isImportingBackup = false
      pendingImportFile = null
      dbAuthOpen = false
      dbPassword = ''
    }
  }

  async function loadDbStats() {
    try {
      dbStats = await api.getDatabaseStats()
      dbStatsError = null
    } catch (err) {
      // The card renders without the numbers rather than not at all: the rows
      // fall back to "—" and the prune/vacuum actions stay reachable, because a
      // failed probe must not take the buttons with it.
      dbStatsError = err instanceof Error ? err.message : String(err)
    }
  }

  async function handlePrune() {
    if (!confirm('Prune expired request details according to retention settings?')) return
    try {
      isPruning = true
      const res = await api.pruneDatabase()
      alert(`Pruned ${res.pruned} record(s).`)
      await loadDbStats()
    } catch (err) {
      alert(`Failed to prune: ${err instanceof Error ? err.message : String(err)}`)
    } finally {
      isPruning = false
    }
  }


  async function handlePruneUsage() {
    const daysLabel = usageHistoryRetentionDays > 0 ? `${usageHistoryRetentionDays} days` : '30 days'
    const effectiveDays = usageHistoryRetentionDays > 0 ? usageHistoryRetentionDays : 30
    try {
      isPruningUsage = true
      const preview = await api.pruneUsageHistory({ days: effectiveDays, dryRun: true })
      const oldest = dbStats?.usageHistoryOldestTimestamp ? ` (oldest row: ${dbStats.usageHistoryOldestTimestamp.slice(0, 10)})` : ''
      const prompt = `Prune usage history older than ${daysLabel}${oldest}?\n\nThis will permanently delete ${preview.wouldDelete?.toLocaleString() ?? 0} request records before ${preview.cutoff.slice(0, 10)}. Per-key token budgets will be carried over.\n\nType "PRUNE" to confirm:`
      const answer = window.prompt(prompt)
      if (answer !== 'PRUNE') return

      const res = await api.pruneUsageHistory({ days: effectiveDays })
      alert(`Pruned ${res.pruned?.toLocaleString() ?? 0} ledger record(s). ${res.carriedTokens?.toLocaleString() ?? 0} tokens carried into per-key budgets.`)
      await loadDbStats()
    } catch (err) {
      alert(`Failed to prune usage history: ${err instanceof Error ? err.message : String(err)}`)
    } finally {
      isPruningUsage = false
    }
  }
  async function handleVacuum() {
    if (!confirm('Compact SQLite database (VACUUM)? This gives the reclaimable space back to the disk. On a large database it takes a while, and requests can pause until it is done.')) return
    try {
      isVacuuming = true
      await api.vacuumDatabase()
      alert('Database vacuumed successfully!')
      await loadDbStats()
    } catch (err) {
      alert(`Failed to vacuum: ${err instanceof Error ? err.message : String(err)}`)
    } finally {
      isVacuuming = false
    }
  }

  async function handleRestartGateway() {
    if (!confirm('Restart the gateway process? Every in-flight request is dropped.')) return
    const answer = window.prompt('Type "RESTART" to confirm:')
    if (answer !== 'RESTART') return
    isRestarting = true
    try {
      await api.restartGateway()
    } catch (err) {
      isRestarting = false
      alert(`Failed to restart: ${err instanceof Error ? err.message : String(err)}`)
      return
    }
    try {
      await reloadAfterRestart()
    } catch (err) {
      isRestarting = false
      alert(err instanceof Error ? err.message : String(err))
    }
  }

  function formatBytes(bytes?: number): string {
    if (!bytes || bytes <= 0) return '0 B'
    const units = ['B', 'KB', 'MB', 'GB']
    const i = Math.floor(Math.log(bytes) / Math.log(1024))
    return `${(bytes / Math.pow(1024, i)).toFixed(i > 0 ? 1 : 0)} ${units[i]}`
  }

  const sections = $derived([
    { id: 'storage', label: 'Storage' },
    { id: 'password', label: 'Password' },
    { id: 'single-sign-on', label: 'Single sign-on' },
    { id: 'routing', label: 'Routing' },
    { id: 'observability', label: 'Observability' },
    { id: 'gateway-process', label: 'Gateway process' },
    { id: 'system-prompt', label: 'System prompt' },
    { id: 'branding', label: 'Branding' },
    { id: 'display', label: 'Display' },
    ...(advancedSettings
      ? [
          { id: 'sidebar-entries', label: 'Sidebar entries' },
          { id: 'usage-panels', label: 'Usage panels' },
        ]
      : []),
  ])
</script>

<div class="mx-auto w-full max-w-5xl">
  <!-- Stays in reach: the page is one long column and one Save writes all of it. -->
  <div class="sticky -top-4 z-20 mb-4 flex items-center justify-between gap-4 bg-bg py-3 sm:-top-6 lg:-top-8">
    <p class="text-sm text-text-muted">Storage, sign-in, routing and display for this gateway.</p>

    <button
      type="button"
      onclick={handleSaveAll}
      disabled={isSavingSettings || settingsLoading || !!settingsError}
      class="flex h-10 shrink-0 cursor-pointer items-center gap-1.5 rounded-control bg-brand-500 px-4 text-xs font-semibold text-white transition-colors hover:bg-brand-600 disabled:opacity-50 sm:h-9"
    >
      {#if isSavingSettings}
        <span class="material-symbols-outlined text-[16px] animate-spin" aria-hidden="true">progress_activity</span>
        <span>Saving…</span>
      {:else if saveSuccess}
        <span class="material-symbols-outlined text-[16px]" aria-hidden="true">check</span>
        <span>Settings saved</span>
      {:else}
        <span class="material-symbols-outlined text-[16px]" aria-hidden="true">save</span>
        <span>Save Changes</span>
      {/if}
    </button>
  </div>

  <div class="grid grid-cols-1 gap-x-10 gap-y-4 xl:grid-cols-[13rem_minmax(0,1fr)]">
    <SectionList {sections} sticky="xl:top-20" />

    <div class="min-w-0" role="presentation" oninput={handleSettingsInput} onchange={handleSettingsInput} onclick={handleSettingsInput}>
      {#if settingsLoading}
        <Skeleton variant="lines" rows={12} />
      {:else if settingsError}
        <div role="alert" class="flex flex-wrap items-center gap-3 border-t border-border py-7 text-sm text-text-main">
          <span>The settings could not be loaded: {settingsError}</span>
          <Button size="sm" variant="outline" onclick={() => retrySettings?.()}>Try again</Button>
        </div>
      {:else}
      <SettingsSection id="storage" title="Runtime Storage">
        <SettingRow label="Default Database Location" layout="block">
          {#snippet help()}
            DB_PATH or DATA_DIR selects a different location. A new database is created on first start, and an older one
            gets the missing tables and columns.
          {/snippet}
          <code class="block break-all font-mono text-xs text-text-main">{BRAND.databasePath}</code>
        </SettingRow>
        <SettingRow label="Backup" help="Holds the dashboard data, not a copy of the live SQLite file.">
          <div class="flex flex-wrap gap-2">
            <Button size="sm" variant="outline" icon="download" onclick={handleDownloadBackup} disabled={isDownloadingBackup || isImportingBackup}>
              Download Backup
            </Button>
            <input
            type="file"
            data-save-hint="off"
            accept=".zip,.json,application/zip,application/json"
            bind:this={fileInput}
            onchange={handleFileSelected}
            class="hidden"
          />
            <Button size="sm" variant="outline" icon="upload" onclick={() => fileInput?.click()} disabled={isImportingBackup || isDownloadingBackup}>
              Import Backup
            </Button>
          </div>
        </SettingRow>
      </SettingsSection>

      <SettingsSection id="password" title="Security & Password">
      <SettingRow label="Require a password" layout="switch">
        {#snippet help()}
          Off means the dashboard opens without a login for anyone who can reach this port: a deliberate choice for a box
          behind a firewall, never for an exposed one. Unset password falls back to
          <code class="font-mono text-text-main">123456</code>.
        {/snippet}
        <Toggle checked={requireLogin} label="Require a password for the dashboard" onChange={(val) => (requireLogin = val)} />
      </SettingRow>
      <SettingRow label="Session Timeout" for="session-timeout">
        <select id="session-timeout" bind:value={sessionTimeout} class="field-control">
          <option value="15m">15 Minutes</option>
          <option value="1h">1 Hour</option>
          <option value="24h">24 Hours</option>
          <option value="7d">7 Days</option>
          <option value="never">Never (Stay signed in)</option>
        </select>
      </SettingRow>
      <SettingRow label="Master password">
        <Button size="sm" variant="outline" onclick={() => (showPasswordFields = !showPasswordFields)}>
          {showPasswordFields ? 'Hide Change Password' : 'Change Master Password'}
        </Button>
      </SettingRow>
          {#if showPasswordFields}
            <form onsubmit={handleUpdatePassword} class="max-w-sm space-y-3" data-save-hint="off">
              {#if passwordErrorMessage}
                <div class="p-2.5 rounded-lg bg-danger/10 border border-danger/20 text-red-600 dark:text-red-400 text-2xs">
                  {passwordErrorMessage}
                </div>
              {/if}
              {#if passwordSuccessMessage}
                <div class="p-2.5 rounded-lg bg-success/10 border border-success/20 text-success text-2xs">
                  {passwordSuccessMessage}
                </div>
              {/if}

              <div class="space-y-1">
                <label for="curr-pwd" class="block text-sm font-medium text-text-main">Current Password</label>
                <div class="relative">
                <input
                  id="curr-pwd"
                  type={showCurrPwd ? "text" : "password"}

                  bind:value={currentPassword}
                  placeholder="123456"
                  class="field-control pr-10"
                  required
                />
                <button
                  type="button"
                  onclick={() => (showCurrPwd = !showCurrPwd)}
                  class="absolute inset-y-0 right-0 flex items-center pr-3 text-text-muted hover:text-text-main transition-colors cursor-pointer"
                  aria-label={showCurrPwd ? "Hide password" : "Show password"}
                >
                  <span class="material-symbols-outlined text-[18px]">
                    {showCurrPwd ? "visibility_off" : "visibility"}
                  </span>
                </button>
              </div>
              </div>

              <div class="space-y-1">
                <label for="new-pwd" class="block text-sm font-medium text-text-main">New Password</label>
                <div class="relative">
                <input
                  id="new-pwd"
                  type={showNewPwd ? "text" : "password"}

                  bind:value={newPassword}
                  placeholder="At least 6 characters"
                  class="field-control pr-10"
                  required
                />
                <button
                  type="button"
                  onclick={() => (showNewPwd = !showNewPwd)}
                  class="absolute inset-y-0 right-0 flex items-center pr-3 text-text-muted hover:text-text-main transition-colors cursor-pointer"
                  aria-label={showNewPwd ? "Hide password" : "Show password"}
                >
                  <span class="material-symbols-outlined text-[18px]">
                    {showNewPwd ? "visibility_off" : "visibility"}
                  </span>
                </button>
              </div>
              </div>

              <div class="space-y-1">
                <label for="confirm-pwd" class="block text-sm font-medium text-text-main">Confirm New Password</label>
                <div class="relative">
                <input
                  id="confirm-pwd"
                  type={showConfirmPwd ? "text" : "password"}

                  bind:value={confirmNewPassword}
                  placeholder="Re-enter new password"
                  class="field-control pr-10"
                  required
                />
                <button
                  type="button"
                  onclick={() => (showConfirmPwd = !showConfirmPwd)}
                  class="absolute inset-y-0 right-0 flex items-center pr-3 text-text-muted hover:text-text-main transition-colors cursor-pointer"
                  aria-label={showConfirmPwd ? "Hide password" : "Show password"}
                >
                  <span class="material-symbols-outlined text-[18px]">
                    {showConfirmPwd ? "visibility_off" : "visibility"}
                  </span>
                </button>
              </div>
              </div>

              <button
                type="submit"
                disabled={isUpdatingPassword}
                class="h-10 cursor-pointer rounded-control bg-brand-500 px-4 text-xs font-semibold text-white transition-colors hover:bg-brand-600 disabled:opacity-50 sm:h-9"
              >
                {isUpdatingPassword ? 'Updating...' : 'Update Password'}
              </button>
            </form>
          {/if}
      </SettingsSection>

      <SsoCard
        bind:authMode
        {ssoType}
        storedAuthMode={toAuthMode(settings?.authMode)}
        bind:oidcIssuerUrl
        bind:oidcClientId
        bind:oidcClientSecret
        bind:oidcScopes
        bind:samlEntryPoint
        bind:samlIssuer
        bind:samlCert
        bind:ssoAllowedEmails
      />
      <RoutingStrategyCard
        bind:fallbackStrategy
        bind:stickyRoundRobinLimit
        bind:comboStrategy
        bind:comboMemberAttemptCap
        bind:totalRequestTimeoutMs
        bind:forceFallback
        bind:qoderCheckin
        bind:minimaxCheckin
        bind:codexPlanOrderEnabled
        bind:codexPlanOrderTiers
        onDirty={markUnsaved}
      />

      <SettingsSection
        id="observability"
        title="Observability & Storage Retention"
        help="What is recorded about each request, and how long it is kept."
      >
        {#snippet action()}
          <Toggle
            checked={observabilityMode !== 'off'}
            label="Enable Observability"
            onChange={(val) => (observabilityMode = val ? (observabilityMode === 'off' ? 'full' : observabilityMode) : 'off')}
          />
        {/snippet}
      <SettingRow label="Observability Mode" for="observability-mode">
        <select id="observability-mode" bind:value={observabilityMode} class="field-control">
          <option value="full">Full (Record all requests)</option>
          <option value="errors_only">Errors Only (Diagnostics only)</option>
          <option value="off">Off (Zero-Trace / Headless)</option>
        </select>
      </SettingRow>
      <SettingRow label="Diagnostics Retention" for="retention-days">
        <select id="retention-days" bind:value={retentionDays} class="field-control">
          <option value={1}>1 Day (STB / Low-Memory)</option>
          <option value={3}>3 Days</option>
          <option value={7}>7 Days (Recommended)</option>
          <option value={14}>14 Days</option>
          <option value={30}>30 Days</option>
          <option value={0}>Unlimited</option>
        </select>
      </SettingRow>
      <SettingRow label="Max Request Records" for="max-request-records">
        <input id="max-request-records" type="number" bind:value={maxRequestRecords} min="500" step="500" class="field-control" />
      </SettingRow>
      <SettingRow label="Usage Ledger Retention" for="usage-retention">
        <select id="usage-retention" bind:value={usageHistoryRetentionDays} class="field-control">
          <option value={0}>Off (Keep Forever, Recommended)</option>
          <option value={30}>30 Days</option>
          <option value={90}>90 Days</option>
          <option value={180}>180 Days</option>
          <option value={365}>365 Days (1 Year)</option>
        </select>
      </SettingRow>
        <!-- The numbers come from the admin-session stats endpoint, so an install open without a session fails it while
             the rest works: they then read "—" with the reason, instead of the buttons vanishing. -->
        <SettingRow label="Database" layout="block">
          <div class="space-y-3">
          {#if !dbStats && !dbStatsError}
            <Skeleton variant="lines" rows={2} />
          {:else}
          <div class="grid gap-x-10 gap-y-1.5 text-sm sm:grid-cols-2">
            <div>
              <span class="text-text-muted">Database File Size: </span>
              <span class="font-medium tabular-nums text-text-main"
                >{dbStats ? formatBytes(dbStats.databaseSizeBytes) : '—'}</span
              >
            </div>
            <div>
              <span class="text-text-muted">Request Details: </span>
              <span class="font-medium tabular-nums text-text-main"
                >{dbStats ? `${(dbStats.requestDetailsCount ?? 0).toLocaleString()} rows` : '—'}</span
              >
            </div>
            <div>
              <span class="text-text-muted">Usage Ledger: </span>
              <span class="font-medium tabular-nums text-text-main"
                >{dbStats ? `${(dbStats.usageHistoryCount ?? 0).toLocaleString()} rows` : '—'}</span
              >
              {#if dbStats?.usageHistoryOldestTimestamp}
                <span class="ml-1 text-xs text-text-subtle"
                  >(since {dbStats.usageHistoryOldestTimestamp.slice(0, 10)})</span
                >
              {/if}
            </div>
            {#if !dbStats || (dbStats.reclaimableBytes ?? 0) > 0}
              <div>
                <span class="text-text-muted">Reclaimable: </span>
                <span class="font-medium tabular-nums text-text-main"
                  >{dbStats ? formatBytes(dbStats.reclaimableBytes ?? 0) : '—'}</span
                >
              </div>
            {/if}
          </div>
          {/if}

          {#if dbStatsError}
            <div
              class="flex flex-wrap items-center gap-2 text-xs text-warning"
            >
              <span>Storage stats unavailable: {dbStatsError}</span>
              <button
                type="button"
                onclick={loadDbStats}
                class="rounded-md border border-amber-500/40 px-2 py-0.5 font-semibold transition-colors hover:bg-amber-500/20 cursor-pointer"
              >
                Retry
              </button>
            </div>
          {/if}

          <div class="flex flex-wrap gap-2">
            <Button size="sm" variant="outline" onclick={handlePrune} disabled={isPruning}>
          {isPruning ? 'Pruning...' : 'Prune Expired Records'}
        </Button>
        <Button size="sm" variant="outline" onclick={handlePruneUsage} disabled={isPruningUsage || (dbStats !== null && (dbStats.usageHistoryCount ?? 0) === 0)}>
          {isPruningUsage ? 'Pruning Ledger...' : 'Prune Usage History'}
        </Button>
        <Button size="sm" variant="outline" onclick={handleVacuum} disabled={isVacuuming}>
          {isVacuuming ? 'Compacting...' : 'Compact Database (VACUUM)'}
        </Button>
          </div>
          </div>
        </SettingRow>
      </SettingsSection>

      <SettingsSection id="gateway-process" title="Gateway Process">
        <SettingRow
          label="Restart"
          help="Replaces the running gateway in place. In-flight requests are dropped and the dashboard reconnects once the new process is listening. Docker containers exit and come back only when their restart policy allows it."
        >
          <Button size="sm" variant="outline" onclick={handleRestartGateway} disabled={isRestarting}>
            <span class="material-symbols-outlined text-[16px] {isRestarting ? 'animate-spin' : ''}" aria-hidden="true">refresh</span>
            {isRestarting ? 'Restarting...' : 'Restart Gateway'}
          </Button>
        </SettingRow>
        <AutoUpdateRow />
      </SettingsSection>

      <SettingsSection
        id="system-prompt"
        title="Global System Prompt & Anti-Poisoning"
        help="Text added to the system prompt of every request, for OpenAI Chat, Claude Messages and Responses bodies alike."
      >
        {#snippet action()}
          <Toggle checked={enableSystemPrompt} label="Enable Global System Prompt" onChange={(val: boolean) => (enableSystemPrompt = val)} />
        {/snippet}
        <SettingRow
          label="Prefix"
          for="sys-prompt-prefix"
          help="Placed at the very start. Put identity rules here."
          layout="block"
        >
          <textarea
            id="sys-prompt-prefix"
            bind:value={systemPromptPrefix}
            rows="4"
            spellcheck="false"
            placeholder="Identity and invariants read before anything else."
            class="field-control"
          ></textarea>
        </SettingRow>
        <SettingRow
          label="Suffix"
          for="sys-prompt-suffix"
          help="Placed at the very end, so it is the last thing the model reads before the user's content. Put firm constraints here."
          layout="block"
        >
          <div class="space-y-3">
            <textarea
              id="sys-prompt-suffix"
              bind:value={systemPromptSuffix}
              rows="4"
              spellcheck="false"
              placeholder="Constraints the model must hold after reading user content."
              class="field-control"
            ></textarea>
            <Button size="sm" variant="outline" onclick={loadAntiPoisoningPreset}>Load Anti-Poisoning Preset</Button>
          </div>
        </SettingRow>
      </SettingsSection>

      <BrandingCard
        bind:appName
        bind:appLogoUrl
        bind:appDescription
        bind:appTagline
        bind:loginLogo
        bind:trayAppName
        bind:trayIcon
        {onRefresh}
      />

      <!-- The switches here are localStorage preferences that apply at once. They still raise the save reminder, because
           the currency they sit beside is a saved setting. -->
      <SettingsSection id="display" title="Display">
      <SettingRow label="Unit abbreviation" layout="switch" help="Shortens large numbers, for example 1.2M. Off shows them in full.">
        <Toggle checked={compactUnits} label="Unit abbreviation" onChange={(val: boolean) => {
            setCompactUnits(val)
            compactUnits = isCompactUnitsEnabled()
          }} />
      </SettingRow>
      <SettingRow label="Advanced settings" layout="switch" help="Shows the currency rates, the sidebar entries and the usage panels below. Hiding them changes nothing about what they do.">
        <Toggle checked={advancedSettings} label="Advanced settings" onChange={(val: boolean) => {
            setAdvancedSettingsVisible(val)
            advancedSettings = isAdvancedSettingsVisible()
          }} />
      </SettingRow>
      <SettingRow label="Provider card toggle" layout="switch" help="Always show the on/off switch on each provider card on desktop, instead of only on hover.">
        <Toggle checked={providerTogglePersistent} label="Provider card toggle persistence" onChange={(val) => {
            setProviderTogglePersistent(val)
            providerTogglePersistent = val
          }} />
      </SettingRow>
      <SettingRow label="Pinned entries" layout="switch" help="A Pinned section at the top of the sidebar for the two or three entries you use most. Pin one from the search palette, or from the star beside a search result.">
        <Toggle checked={favoritesEnabled} label="Pinned entries" onChange={(val) => {
            setFavoritesEnabled(val)
            favoritesEnabled = val
          }} />
      </SettingRow>
      <SettingRow label="Collapse to icons" layout="switch" help="Shrinks the sidebar to its icons, each with a tooltip.">
        <Toggle checked={iconRail} label="Collapse to icons" onChange={(val) => {
            setIconRailEnabled(val)
            iconRail = val
          }} />
      </SettingRow>
        <SettingRow
          label="Animation level"
          for="animation-level"
          help="Minimal drops transitions but keeps loading spinners; Off stops those too."
        >
          <select
            id="animation-level"
            bind:value={animationLevel}
            onchange={() => setAnimationLevel(animationLevel)}
            class="field-control"
          >
            {#each ANIMATION_LEVELS as option (option.id)}
              <option value={option.id}>{option.label}</option>
            {/each}
          </select>
        </SettingRow>
        <SettingRow
          label="Display currency"
          for="currency-code"
          help="Every cost is measured in USD and shown in the currency you pick. The rates are yours to keep: edit them, or refresh them from a public provider."
        >
          <select id="currency-code" bind:value={currencyCode} class="field-control">
            {#each CURRENCY_CATALOG as option (option.code)}
              <option value={option.code}>{option.code}: {option.label}</option>
            {/each}
          </select>
        </SettingRow>
      <SettingRow label="Show USD next to the converted amount" layout="switch">
        <Toggle checked={currencyShowBoth} label="Show USD next to the converted amount" onChange={(val) => (currencyShowBoth = val)} />
      </SettingRow>
        <SettingRow label="Exchange rates" help={advancedSettings ? 'One USD in each currency.' : ''} layout="block">
          <div class="space-y-3">
            {#if advancedSettings}
          <div class="grid grid-cols-2 sm:grid-cols-3 gap-2">
            {#each CURRENCY_CATALOG as option (option.code)}
              <label class="flex items-center gap-2 rounded-control border border-border-subtle px-2 py-1.5">
                <span class="w-9 text-2xs font-semibold text-text-muted">{option.code}</span>
                <input
                  type="number"
                  min="0"
                  step="any"
                  inputmode="decimal"
                  value={currencyRates[option.code] ?? ''}
                  placeholder={String(DEFAULT_RATES[option.code] ?? '')}
                  oninput={(e) => setRate(option.code, (e.target as HTMLInputElement).value)}
                  class="w-full bg-transparent text-xs text-text-main focus:outline-none"
                />
              </label>
            {/each}
          </div>
            {/if}
        <div class="flex flex-wrap items-center justify-between gap-2">
          <p class="text-xs text-text-muted">
            1 USD = {formatCost(1, { code: currencyCode, rates: currencyRates, showBoth: false })}.
            {describeRates(currencySetting())}
          </p>
          <Button variant="secondary" size="sm" onclick={refreshRates} loading={isRefreshingRates}>
            <span class="material-symbols-outlined text-[16px] text-text-muted" aria-hidden="true">refresh</span>
            <span>Update currency</span>
          </Button>
        </div>

            {#if ratesMessage}
              <p class="text-xs text-text-muted">{ratesMessage}</p>
            {/if}
          </div>
        </SettingRow>
      </SettingsSection>

<ProfileLayoutEditor
  {advancedSettings}
  bind:hiddenNav
  bind:navOrder
  onDirty={markUnsaved}
/>

      {/if}

    <!-- Save reminder: an operator who flipped a switch must not walk away
         without saving. It appears on a change and hides itself again after a
         few seconds (markUnsaved). -->
    {#if showSaveHint}
      <div
        role="status"
        class="fixed bottom-5 right-5 z-40 flex items-center gap-3 rounded-control border border-border bg-surface-2 px-4 py-3 shadow-[var(--shadow-elev)]"
      >
        <span class="text-xs text-text-muted">Unsaved changes</span>
        <Button variant="primary" onclick={handleSaveAll} loading={isSavingSettings}>
          <span class="material-symbols-outlined text-[16px]" aria-hidden="true">save</span>
          <span>Save</span>
        </Button>
      </div>
    {/if}

    <Modal
      isOpen={dbAuthOpen}
      onClose={closeDbAuth}
      title={pendingImportFile ? 'Confirm Import' : 'Confirm Download'}
      size="sm"
    >
      <div class="space-y-3" data-save-hint="off">
        <p class="text-text-muted">
          {pendingImportFile
            ? `Import "${pendingImportFile.name}"? This will overwrite existing server data.`
            : 'Download a full backup of the dashboard database (.json file)?'}
        </p>
        <Input
          id="dashboard-password"
          type="password"
          label="Dashboard password"
          placeholder="Enter password to authorize"
          bind:value={dbPassword}
          required
        />
      </div>
      {#snippet footer()}
        <Button variant="ghost" onclick={closeDbAuth} disabled={isImportingBackup || isDownloadingBackup}>
          Cancel
        </Button>
        <Button
          variant="primary"
          onclick={() => (pendingImportFile ? runImportBackup() : runDownloadBackup())}
          loading={isImportingBackup || isDownloadingBackup}
        >
          {pendingImportFile ? 'Import' : 'Download'}
        </Button>
      {/snippet}
    </Modal>
    </div>
  </div>
</div>
