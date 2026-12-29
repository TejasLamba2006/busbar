<script lang="ts">
  import { tick } from 'svelte'
  import { api } from '../api/client'
  import { BRAND } from '../lib/brand'
  import { copyToClipboard } from '../lib/clipboard'
  import BusbarMark from '../lib/ui/BusbarMark.svelte'

  let {
    onSuccess,
  }: {
    onSuccess?: () => void
  } = $props()

  let password = $state('')
  let newPassword = $state('')
  let showPassword = $state(false)
  let isLoading = $state(false)
  let errorMessage = $state('')
  let resetHint = $state('')
  let retryAfter = $state(0)
  // Second factor: revealed when the server answers totpRequired — the
  // password verified but the login needs a TOTP (or backup) code.
  let totpCode = $state('')
  let totpRequired = $state(false)
  let hasPassword = $state<boolean | null>(null)
  let authStatusError = $state('')
  let retryAuthStatus = $state(0)
  let authStatusLoading = $state(false)
  let authMode = $state('password')
  let ssoType = $state('oidc')
  let passwordLogin = $state(true)
  let oidcConfigured = $state(false)
  let oidcLoginLabel = $state('Sign in with OIDC')
  let samlConfigured = $state(false)
  let samlLoginLabel = $state('Sign in with SAML SSO')
  let mustChange = $state(false)
  // the dashboard password from the browser instead of typing the well-known
  // default first. hasPassword === false on a loopback peer is the wizard.
  let firstRun = $state(false)
  let confirmPassword = $state('')
  // The wizard's second step: is this gateway for one person, or for keys
  // someone else spends? Personal writes the sidebar hide list; Advanced leaves
  // the sidebar as it always was. Neither touches the routes.
  let setupStep = $state<'password' | 'mode'>('password')
  let advancedChoice = $state(true)
  // Show/hide toggles for the two wizard password fields, mirroring the login
  // form's eye button: a long generated password is easier to confirm when it
  // can be read back.
  let showSetupPassword = $state(false)
  let showConfirmPassword = $state(false)
  let skipLoading = $state(false)
  // A client signs in with its email and API key; signup makes such an account with the master password.
  let tab = $state<'signin' | 'signup'>('signin')
  let email = $state('')
  let masterPassword = $state('')
  let clientEmail = $state('')
  let keyName = $state('')
  let created = $state<{ clientEmail: string; apiKey: string } | null>(null)
  let copied = $state(false)
  // White-label branding on the login screen. appName/appLogoUrl are the two
  // the sidebar already reads from the same settings row; loginLogo and
  // appTagline are the login-specific pair.
  let appName = $state('')
  let loginLogo = $state('')
  let appTagline = $state('')
  const displayBrandName = $derived(appName || BRAND.name)
  const displayBrandLogo = $derived(loginLogo || '/favicon.svg')
  const ownMark = $derived(!appName && !loginLogo)

  // Countdown for rate-limit lockout (upstream retryAfter).
  $effect(() => {
    if (retryAfter <= 0) return
    const id = setInterval(() => {
      retryAfter = retryAfter > 0 ? retryAfter - 1 : 0
    }, 1000)
    return () => clearInterval(id)
  })

  $effect(() => {
    void retryAuthStatus
    const query = new URLSearchParams(window.location.search)
    if (retryAuthStatus === 0) {
      errorMessage = query.get('error') || ''
      totpRequired = query.get('totpRequired') === '1'
    }
    const controller = new AbortController()
    authStatusLoading = true
    authStatusError = ''
    const timeoutId = setTimeout(() => controller.abort(), 5000)
    fetch('/api/auth/status', { signal: controller.signal })
      .then(async (res) => {
        clearTimeout(timeoutId)

        if (!res.ok) {
          // Safe fallback to avoid an infinite loading state.
          authStatusError = 'Authentication status could not be checked'
          tick().then(focusPasswordField)
          return
        }
        const data = await res.json()
        if (data.authenticated === true || data.requireLogin === false) {
          if (data.role === 'client') {
            window.location.assign('/dashboard/providers')
            return
          }
          if (onSuccess) {
            onSuccess()
          } else {
            window.location.assign('/dashboard')
          }
          return
        }
        hasPassword = !!data.hasPassword
        // The wizard applies only on a fresh install opened from the machine
        // itself: no stored hash, no INITIAL_PASSWORD, loopback peer. A remote
        // browser on a fresh install sees the normal login (the server refuses
        // its setup POST anyway), so hiding the form would lock the operator
        // out entirely.
        firstRun =
          !data.hasPassword &&
          data.initialPasswordSet !== true &&
          data.requestIsLocal === true &&
          // A gateway whose operator turned the login requirement off is
          // configured, not unfinished: showing the wizard would re-enable it.
          data.requireLogin !== false
        authMode = data.authMode || 'password'
        ssoType = data.ssoType || 'oidc'
        passwordLogin = data.passwordLogin !== false
        oidcConfigured = data.oidcConfigured === true
        oidcLoginLabel = data.oidcLoginLabel || 'Sign in with OIDC'
        samlConfigured = data.samlConfigured === true
        samlLoginLabel = data.samlLoginLabel || 'Sign in with SAML SSO'
        // White-label branding: appName and appLogoUrl are the same settings the
        // sidebar reads, so an operator's name and login logo appear on this
        // screen too. Empty strings fall back to the project defaults below.
        appName = data.appName || ''
        loginLogo = data.loginLogo || ''
        appTagline = data.appTagline || ''
        // The form only exists once hasPassword has left null, so focus it as
        // soon as the state that reveals it has been applied.
        tick().then(focusPasswordField)
        if (query.get('totpRequired') === '1') totpRequired = true
      })
      .catch(() => {
        authStatusError = 'Authentication status could not be checked'
        tick().then(focusPasswordField)
      })
      .finally(() => {
        clearTimeout(timeoutId)
        authStatusLoading = false
      })
    return () => {
      clearTimeout(timeoutId)
      controller.abort()
    }
  })

  // Focus the field the user has to type into, once the form is on screen.
  //
  // The `autofocus` attribute was the obvious way to do this and it warned in
  // the console: "Autofocus processing was blocked because a document already
  // has a focused element." Reached from /dashboard without a session the app
  // mounts this view beside the page it was already showing, and the browser
  // resolves autofocus per document — the body had already taken focus, so the
  // attribute was refused. Asking for focus after mount gets the same result
  // without asking the browser to arbitrate.
  function focusPasswordField() {
    document.querySelector<HTMLElement>(totpRequired ? '#login-totp' : '#login-password')?.focus()
  }

  type LoginFailure = Error & {
    retryAfter?: number
    resetHint?: string
    mustChangePassword?: boolean
    totpRequired?: boolean
  }

  const inputClass =
    'w-full h-10 px-3 text-sm text-text-main rounded-control placeholder-text-muted/70 transition-colors border border-field bg-surface'
  const primaryClass =
    'w-full h-10 px-4 text-sm rounded-control font-semibold bg-brand-500 hover:bg-brand-600 text-white shadow-sm disabled:bg-surface-3 disabled:text-text-muted disabled:cursor-not-allowed transition-colors flex items-center justify-center gap-2 cursor-pointer'

  /** A client's pages need a fresh load; the owner stays in this one. */
  function enter(role: 'master' | 'client' | undefined) {
    if (role === 'client') window.location.assign('/dashboard/providers')
    else if (onSuccess) onSuccess()
    else window.location.assign('/dashboard')
  }

  function showFailure(err: unknown, fallback: string) {
    const failure = err as LoginFailure
    errorMessage = err instanceof Error ? err.message : fallback
    if (typeof failure?.retryAfter === 'number') retryAfter = failure.retryAfter
    if (typeof failure?.resetHint === 'string') resetHint = failure.resetHint
    if (failure?.totpRequired) {
      // The password verified; the missing piece is the second factor.
      totpRequired = true
      tick().then(() => document.querySelector<HTMLElement>('#login-totp')?.focus())
    }
  }

  async function handleSignup(e: SubmitEvent) {
    e.preventDefault()
    if (isLoading || retryAfter > 0) return
    isLoading = true
    errorMessage = ''
    resetHint = ''
    try {
      const res = await api.signup(masterPassword, clientEmail, keyName, totpCode || undefined)
      created = { clientEmail: res.clientEmail ?? clientEmail, apiKey: res.apiKey ?? '' }
    } catch (err: unknown) {
      showFailure(err, 'Failed to create client account')
    } finally {
      isLoading = false
    }
  }

  async function copyKey() {
    if (created && (await copyToClipboard(created.apiKey))) copied = true
  }

  function selectTab(next: 'signin' | 'signup') {
    tab = next
    errorMessage = ''
    totpRequired = false
    totpCode = ''
  }

  async function handleSubmit(e: SubmitEvent) {
    e.preventDefault()
    if (!password.trim() || isLoading || retryAfter > 0) return

    isLoading = true
    errorMessage = ''
    resetHint = ''

    try {
      const res = await api.login(password, undefined, totpCode || undefined, email.trim() || undefined)
      if (res.success) {
        enter(res.role)
      } else {
        errorMessage = res.error || 'Invalid password'
      }
    } catch (err: unknown) {
      const failure = err as LoginFailure
      if (failure?.mustChangePassword) {
        // Remote fresh install on the well-known default: rotate first. The
        // login attempt never issues a session, so set the new password from
        // the local host (or set INITIAL_PASSWORD) before retrying.
        mustChange = true
        errorMessage = err instanceof Error ? err.message : 'Default password must be changed before remote access.'
      } else {
        showFailure(err, 'Invalid password')
      }
    } finally {
      isLoading = false
    }
  }

  // Force a new password before entering the dashboard (default + remote).
  async function handleSetNewPassword(e: SubmitEvent) {
    e.preventDefault()
    if (!newPassword || isLoading) return

    isLoading = true
    errorMessage = ''

    try {
      const res = await api.login(password, newPassword, totpCode || undefined)
      if (res.success) {
        if (onSuccess) {
          onSuccess()
        } else {
          window.location.assign('/dashboard')
        }
      } else {
        errorMessage = res.error || 'Failed to set password'
      }
    } catch (err: unknown) {
      errorMessage = err instanceof Error ? err.message : 'Failed to set password'
    } finally {
      isLoading = false
    }
  }

  // password before the first login. The server signs the session in, so a
  // successful setup lands in the dashboard without a second form.
  async function handleSetupSubmit(e: SubmitEvent) {
    e.preventDefault()
    if (!newPassword || isLoading) return
    if (newPassword !== confirmPassword) {
      errorMessage = 'Passwords do not match'
      return
    }

    isLoading = true
    errorMessage = ''

    // The password is kept in memory until the mode is picked: one POST
    // carries both, so a half-finished wizard never stores a password without
    // the mode it was chosen for.
    setupStep = 'mode'
    isLoading = false
  }

  // Skip the password step: keep the default password, finish with the default
  // mode, and land in the dashboard. The operator can set a password later in
  // Settings > Security.
  async function handleSkipPassword() {
    if (isLoading || skipLoading) return
    skipLoading = true
    errorMessage = ''
    try {
      const res = await api.setupSkip()
      if (res.success) {
        firstRun = false
        if (onSuccess) {
          onSuccess()
        } else {
          window.location.assign('/dashboard')
        }
      } else {
        errorMessage = res.error || 'Setup failed'
      }
    } catch (err: unknown) {
      errorMessage = err instanceof Error ? err.message : 'Setup failed'
    } finally {
      skipLoading = false
    }
  }

  async function handleModeSubmit(e: SubmitEvent) {
    e.preventDefault()
    if (isLoading) return
    isLoading = true
    errorMessage = ''
    try {
      const res = await api.setup(newPassword, advancedChoice)
      if (res.success) {
        firstRun = false
        if (onSuccess) {
          onSuccess()
        } else {
          window.location.assign('/dashboard')
        }
      } else {
        errorMessage = res.error || 'Setup failed'
      }
    } catch (err: unknown) {
      errorMessage = err instanceof Error ? err.message : 'Setup failed'
    } finally {
      isLoading = false
    }
  }

  function handleOidcLogin() {
    window.location.href = '/api/auth/oidc/start'
  }

  function handleSamlLogin() {
    window.location.href = '/api/auth/saml/start'
  }

  const isSsoEnabled = $derived(['sso', 'oidc', 'saml', 'both'].includes(authMode))
  const activeSsoType = $derived(ssoType || (authMode === 'saml' ? 'saml' : 'oidc'))
  const samlAvailable = $derived(isSsoEnabled && activeSsoType === 'saml' && samlConfigured)
  const oidcAvailable = $derived(isSsoEnabled && activeSsoType === 'oidc' && oidcConfigured)
  const ssoAvailable = $derived(samlAvailable || oidcAvailable)
  const passwordAvailable = $derived(passwordLogin || !ssoAvailable)
  // SSO-only turns off the owner's password, not client keys: the server still accepts those.
  const clientKeyOnly = $derived(!passwordAvailable)
</script>

<div class="grid min-h-dvh bg-bg {ownMark ? 'lg:grid-cols-[minmax(0,1fr)_minmax(0,1fr)]' : ''}">
  {#if ownMark}
    <!-- The banner's drawing: feeders from the left edge into the B. -->
    <div class="relative hidden overflow-hidden bg-brand-500 lg:block" aria-hidden="true">
      <svg viewBox="-60 0 128 64" class="absolute left-0 top-1/2 w-full -translate-y-1/2">
        <path class="fill-paper" d="M-60 8H16V16H-60ZM-60 28H16V36H-60ZM-60 48H16V56H-60Z" />
        <path
          class="fill-ink"
          fill-rule="evenodd"
          d="M20 8H44L52 16V24L50 26L60 36V48L52 56H20ZM32 16V28H40L43 25V19L40 16ZM32 36V48H48L51 45V39L48 36Z"
        />
      </svg>
    </div>
  {/if}
  <div class="mx-auto flex w-full max-w-md flex-col justify-center px-4 py-10">
    {#if hasPassword === null}
      <div class="text-center">
        {#if authStatusLoading}
          <div class="mx-auto h-8 w-8 rounded-full border-b-2 border-primary" aria-hidden="true"></div>
        {/if}
        <p class="text-text-muted mt-4">{authStatusError || 'Checking sign-in…'}</p>
        {#if authStatusError}
          <button type="button" class="mt-3 text-sm text-primary underline" disabled={authStatusLoading} onclick={() => (retryAuthStatus += 1)}>Retry</button>
        {/if}
      </div>
    {:else}
      <div class="mb-6">
        <h1 class="mb-3 flex min-w-0 items-center break-words text-[30px] font-bold leading-9 tracking-[-0.026em] text-text-main">
          {#if ownMark}
            <BusbarMark class="mr-px size-7" />
            <span class="sr-only">{displayBrandName}</span>
            <span aria-hidden="true">usbar</span>
          {:else}
            <img src={displayBrandLogo} alt="" class="mr-3 size-9 object-contain" />
            {displayBrandName}
          {/if}
        </h1>
        {#if appTagline}
          <p class="mb-1 text-sm text-text-main">{appTagline}</p>
        {/if}
        <p class="text-text-muted">
          {#if tab === 'signup'}
            Create a client account with the master password
          {:else if samlAvailable}
            Sign in with SAML 2.0 Single Sign-On
          {:else if oidcAvailable}
            Sign in with your OIDC provider to access the dashboard
          {:else}
            Enter your password to access the dashboard
          {/if}
        </p>
      </div>

      <div class="rounded-panel border border-border-subtle bg-surface p-5 sm:p-6">
        {#if firstRun}
          {#if setupStep === 'password'}
            <form onsubmit={handleSetupSubmit} class="flex flex-col gap-4">
              <p class="text-sm text-text-muted">
                Welcome to {BRAND.name}. Set a dashboard password to finish setup.
              </p>
              <div class="flex flex-col gap-2">
                <label for="setup-password" class="text-sm font-medium text-text-main">New password</label>
                <div class="relative">
                  <input
                    id="setup-password"
                    type={showSetupPassword ? 'text' : 'password'}
                    placeholder="At least 8 characters"
                    bind:value={newPassword}
                    required
                    minlength="8"
                    data-login-focus
                    class="w-full h-10 px-3 pr-10 text-sm text-text-main rounded-control placeholder-text-muted/70 transition-colors border border-field bg-surface"
                  />
                  <button
                    type="button"
                    onclick={() => (showSetupPassword = !showSetupPassword)}
                    class="absolute inset-y-0 right-0 flex items-center pr-3 text-text-muted hover:text-text-main transition-colors cursor-pointer"
                    aria-label={showSetupPassword ? 'Hide password' : 'Show password'}
                  >
                    <span class="material-symbols-outlined text-[20px]">
                      {showSetupPassword ? 'visibility_off' : 'visibility'}
                    </span>
                  </button>
                </div>
              </div>
              <div class="flex flex-col gap-2">
                <label for="setup-password-confirm" class="text-sm font-medium text-text-main">Confirm password</label>
                <div class="relative">
                  <input
                    id="setup-password-confirm"
                    type={showConfirmPassword ? 'text' : 'password'}
                    placeholder="Repeat the password"
                    bind:value={confirmPassword}
                    required
                    class="w-full h-10 px-3 pr-10 text-sm text-text-main rounded-control placeholder-text-muted/70 transition-colors border border-field bg-surface"
                  />
                  <button
                    type="button"
                    onclick={() => (showConfirmPassword = !showConfirmPassword)}
                    class="absolute inset-y-0 right-0 flex items-center pr-3 text-text-muted hover:text-text-main transition-colors cursor-pointer"
                    aria-label={showConfirmPassword ? 'Hide password' : 'Show password'}
                  >
                    <span class="material-symbols-outlined text-[20px]">
                      {showConfirmPassword ? 'visibility_off' : 'visibility'}
                    </span>
                  </button>
                </div>
                {#if errorMessage}
                  <p class="text-xs text-red-500">{errorMessage}</p>
                {/if}
              </div>
              <button
                type="submit"
                disabled={isLoading || !newPassword || newPassword.length < 8 || newPassword !== confirmPassword}
                class="w-full h-10 px-4 text-sm rounded-control font-semibold bg-brand-500 hover:bg-brand-600 text-white shadow-sm disabled:bg-surface-3 disabled:text-text-muted disabled:cursor-not-allowed transition-colors flex items-center justify-center gap-2 cursor-pointer"
              >
                <span>Continue</span>
              </button>
              <button
                type="button"
                onclick={handleSkipPassword}
                disabled={isLoading || skipLoading}
                class="text-xs text-text-muted hover:text-text-main transition-colors cursor-pointer"
              >
                {skipLoading ? 'Skipping…' : 'Skip and keep the default password (123456)'}
              </button>
              <p class="text-xs text-text-muted">
                Step 1 of 2. This is accepted from the local machine only, while no
                password is stored.
              </p>
            </form>
          {:else}
            <form onsubmit={handleModeSubmit} class="flex flex-col gap-4">
              <p class="text-sm text-text-muted">
                How will this gateway be used?
              </p>
              <fieldset class="flex flex-col gap-2">
                <legend class="sr-only">Usage mode</legend>
                <label
                  class="flex cursor-pointer gap-3 rounded-control border p-3 transition-colors {advancedChoice
                    ? 'border-border-subtle bg-surface'
                    : 'border-brand-500 bg-brand-500/5'}"
                >
                  <input
                    type="radio"
                    name="setup-mode"
                    class="mt-0.5"
                    checked={!advancedChoice}
                    onchange={() => (advancedChoice = false)}
                  />
                  <span class="flex flex-col gap-0.5">
                    <span class="text-sm font-medium text-text-main">Personal</span>
                    <span class="text-xs text-text-muted">
                      Just me. Plans, budgets and prompt presets are hidden from the
                      sidebar. Nothing is removed.
                    </span>
                  </span>
                </label>
                <label
                  class="flex cursor-pointer gap-3 rounded-control border p-3 transition-colors {advancedChoice
                    ? 'border-brand-500 bg-brand-500/5'
                    : 'border-border-subtle bg-surface'}"
                >
                  <input
                    type="radio"
                    name="setup-mode"
                    class="mt-0.5"
                    checked={advancedChoice}
                    onchange={() => (advancedChoice = true)}
                  />
                  <span class="flex flex-col gap-0.5">
                    <span class="text-sm font-medium text-text-main">Advanced / sharing keys</span>
                    <span class="text-xs text-text-muted">
                      Keys for other people. Plans, per-key budgets, usage export and
                      prompt presets are on.
                    </span>
                  </span>
                </label>
              </fieldset>
              {#if errorMessage}
                <p class="text-xs text-red-500">{errorMessage}</p>
              {/if}
              <button
                type="submit"
                disabled={isLoading}
                class="w-full h-10 px-4 text-sm rounded-control font-semibold bg-brand-500 hover:bg-brand-600 text-white shadow-sm disabled:bg-surface-3 disabled:text-text-muted disabled:cursor-not-allowed transition-colors flex items-center justify-center gap-2 cursor-pointer"
              >
                {#if isLoading}
                  <span class="inline-block animate-spin rounded-full h-4 w-4 border-2 border-white/20 border-t-white"></span>
                  <span>Setting up…</span>
                {:else}
                  <span>Create password</span>
                {/if}
              </button>
              <button
                type="button"
                onclick={() => {
                  errorMessage = ''
                  setupStep = 'password'
                }}
                class="text-xs text-text-muted hover:text-text-main transition-colors cursor-pointer"
              >
                Back
              </button>
              <p class="text-xs text-text-muted">
                Step 2 of 2. You can change this later in Settings, Sidebar.
              </p>
            </form>
          {/if}
        {:else if mustChange}
          <form onsubmit={handleSetNewPassword} class="flex flex-col gap-4">
            <p class="text-sm text-amber-600 dark:text-amber-400">
              Set a new password before accessing the dashboard remotely.
            </p>
            <div class="flex flex-col gap-2">
              <label for="login-new-password" class="text-sm font-medium text-text-main">New password</label>
              <input
                id="login-new-password"
                type="password"
                placeholder="Enter new password"
                bind:value={newPassword}
                required
                data-login-focus
                class="w-full h-10 px-3 text-sm text-text-main rounded-control placeholder-text-muted/70 transition-colors border border-field bg-surface"
              />
              {#if errorMessage}
                <p class="text-xs text-red-500">{errorMessage}</p>
              {/if}
            </div>
            <button
              type="submit"
              disabled={isLoading || !newPassword}
              class="w-full h-10 px-4 text-sm rounded-control font-semibold bg-brand-500 hover:bg-brand-600 text-white shadow-sm disabled:bg-surface-3 disabled:text-text-muted disabled:cursor-not-allowed transition-colors flex items-center justify-center gap-2 cursor-pointer"
            >
              {#if isLoading}
                <span class="inline-block animate-spin rounded-full h-4 w-4 border-2 border-white/20 border-t-white"></span>
                <span>Setting password…</span>
              {:else}
                <span>Set password</span>
              {/if}
            </button>
          </form>
        {:else}
          <div class="flex flex-col gap-4">
            {#if passwordAvailable}
              <div class="grid grid-cols-2 gap-1 rounded-lg bg-surface-2 p-1" role="group" aria-label="Account access mode">
                {#each [['signin', 'Sign in'], ['signup', 'Create client account']] as const as [id, label] (id)}
                  <button
                    type="button"
                    aria-pressed={tab === id}
                    onclick={() => selectTab(id)}
                    class="rounded-md px-3 py-2 text-sm font-medium transition-colors cursor-pointer {tab === id
                      ? 'bg-surface text-text-main shadow-sm'
                      : 'text-text-muted hover:text-text-main'}"
                  >
                    {label}
                  </button>
                {/each}
              </div>
            {/if}

            {#if tab === 'signup' && created}
              <div class="flex flex-col gap-4">
                <div class="rounded-lg border border-green-500/30 bg-green-500/10 p-3" role="status">
                  <p class="text-sm font-medium text-green-700 dark:text-green-300">Client account created</p>
                  <p class="mt-1 text-xs text-text-muted">Save this API key password now. It is not shown again.</p>
                </div>
                <div class="flex flex-col gap-2">
                  <label for="created-email" class="text-sm font-medium text-text-main">Client email</label>
                  <input id="created-email" readonly value={created.clientEmail} class={inputClass} />
                </div>
                <div class="flex flex-col gap-2">
                  <label for="created-key" class="text-sm font-medium text-text-main">API key password</label>
                  <div class="flex gap-2">
                    <input id="created-key" readonly value={created.apiKey} class="{inputClass} font-mono min-w-0" />
                    <button
                      type="button"
                      onclick={copyKey}
                      class="shrink-0 rounded-control border border-border px-3 text-xs font-medium text-text-main hover:bg-surface-2 cursor-pointer"
                    >
                      {copied ? 'Copied' : 'Copy'}
                    </button>
                  </div>
                </div>
                <button type="button" class={primaryClass} onclick={() => window.location.assign('/dashboard/providers')}>
                  Continue
                </button>
              </div>
            {:else if tab === 'signup'}
              <form onsubmit={handleSignup} class="flex flex-col gap-4">
                <div class="flex flex-col gap-2">
                  <label for="signup-master" class="text-sm font-medium text-text-main">Master password</label>
                  <input id="signup-master" type="password" autocomplete="current-password" required bind:value={masterPassword} class={inputClass} />
                </div>
                <div class="flex flex-col gap-2">
                  <label for="signup-email" class="text-sm font-medium text-text-main">Client email</label>
                  <input id="signup-email" type="email" autocomplete="off" required placeholder="client@email.com" bind:value={clientEmail} class={inputClass} />
                </div>
                <div class="flex flex-col gap-2">
                  <label for="signup-name" class="text-sm font-medium text-text-main">Name (optional)</label>
                  <input id="signup-name" type="text" autocomplete="off" placeholder="Client name" bind:value={keyName} class={inputClass} />
                </div>
                {#if totpRequired}
                  <div class="flex flex-col gap-2">
                    <label for="login-totp" class="text-sm font-medium text-text-main">Two-factor code</label>
                    <input id="login-totp" type="text" inputmode="numeric" autocomplete="one-time-code" placeholder="6-digit code or backup code" bind:value={totpCode} class={inputClass} />
                  </div>
                {/if}
                {#if errorMessage}
                  <p class="text-xs text-red-500" role="alert">{errorMessage}</p>
                {/if}
                {#if resetHint}
                  <p class="text-xs text-text-muted">{resetHint}</p>
                {/if}
                <button type="submit" disabled={isLoading || retryAfter > 0} class={primaryClass}>
                  {retryAfter > 0 ? `Wait ${retryAfter}s` : isLoading ? 'Creating…' : 'Create client account'}
                </button>
              </form>
            {:else}
            {#if samlAvailable}
              <button
                type="button"
                onclick={handleSamlLogin}
                class="w-full h-10 px-4 text-sm rounded-control font-semibold bg-brand-500 hover:bg-brand-600 text-white shadow-sm transition-colors cursor-pointer"
              >
                {samlLoginLabel}
              </button>
            {/if}

            {#if oidcAvailable}
              <button
                type="button"
                onclick={handleOidcLogin}
                class="w-full h-10 px-4 text-sm rounded-control font-semibold bg-brand-500 hover:bg-brand-600 text-white shadow-sm transition-colors cursor-pointer"
              >
                {oidcLoginLabel}
              </button>
            {/if}

            {#if ssoAvailable && passwordAvailable}
              <div class="h-px bg-border-subtle"></div>
            {/if}

            {#if clientKeyOnly}
              <div class="h-px bg-border-subtle"></div>
              <p class="text-xs text-text-muted">Clients sign in with their email and API key.</p>
            {/if}

            {#if passwordAvailable || clientKeyOnly}
              <form onsubmit={handleSubmit} class="flex flex-col gap-4">
                {#if isSsoEnabled && !ssoAvailable}
                  <p class="text-xs text-amber-600 dark:text-amber-400">
                    {activeSsoType === 'saml' ? 'SAML SSO' : 'OIDC'} login is enabled, but configuration is incomplete. Password login is still available for recovery.
                  </p>
                {/if}

                {#if passwordAvailable && ssoAvailable}
                  <p class="text-xs text-text-muted">
                    Password and {activeSsoType === 'saml' ? 'SAML SSO' : 'OIDC'} login are both enabled.
                  </p>
                {/if}

                <div class="flex flex-col gap-2">
                  <label for="login-email" class="text-sm font-medium text-text-main">Client email</label>
                  <input
                    id="login-email"
                    type="email"
                    autocomplete="email"
                    required={clientKeyOnly}
                    placeholder={clientKeyOnly ? 'client@email.com' : 'Leave empty if you are the owner'}
                    bind:value={email}
                    class={inputClass}
                  />
                </div>

                <div class="flex flex-col gap-2">
                  <label for="login-password" class="text-sm font-medium text-text-main">{clientKeyOnly ? 'API key' : 'Password'}</label>
                  <div class="relative">
                    <input
                      id="login-password"
                      type={showPassword ? 'text' : 'password'}
                      placeholder={email || clientKeyOnly ? 'sk-... API key' : 'Master password or sk-... API key'}
                      bind:value={password}
                      required
                      data-login-focus
                      class="w-full h-10 px-3 pr-10 text-sm text-text-main rounded-control placeholder-text-muted/70 transition-colors border border-field bg-surface"
                    />
                    <button
                      type="button"
                      onclick={() => (showPassword = !showPassword)}
                      class="absolute inset-y-0 right-0 flex items-center pr-3 text-text-muted hover:text-text-main transition-colors cursor-pointer"
                      aria-label={showPassword ? 'Hide password' : 'Show password'}
                    >
                      <span class="material-symbols-outlined text-[20px]">
                        {showPassword ? 'visibility_off' : 'visibility'}
                      </span>
                    </button>
                  </div>
                  {#if totpRequired}
                    <div class="flex flex-col gap-2 pt-1">
                      <label for="login-totp" class="text-sm font-medium text-text-main">Two-factor code</label>
                      <input
                        id="login-totp"
                        type="text"
                        inputmode="numeric"
                        autocomplete="one-time-code"
                        placeholder="6-digit code or backup code"
                        bind:value={totpCode}
                        class="w-full h-10 px-3 text-sm text-text-main rounded-control placeholder-text-muted/70 transition-colors border border-field bg-surface"
                      />
                    </div>
                  {/if}
                  {#if errorMessage}
                    <p class="text-xs text-red-500">{errorMessage}</p>
                  {/if}
                  {#if retryAfter > 0}
                    <p class="text-xs text-amber-600 dark:text-amber-400">
                      Locked. Retry in <span class="font-mono">{retryAfter}s</span>.
                    </p>
                  {/if}
                  {#if resetHint}
                    <p class="text-xs text-text-muted">{resetHint}</p>
                  {/if}
                </div>

                <button
                  type="submit"
                  disabled={isLoading || !password || retryAfter > 0}
                  class="w-full h-10 px-4 text-sm rounded-control font-semibold bg-brand-500 hover:bg-brand-600 text-white shadow-sm disabled:bg-surface-3 disabled:text-text-muted disabled:cursor-not-allowed transition-colors flex items-center justify-center gap-2 cursor-pointer"
                >
                  {#if isLoading}
                    <span class="inline-block animate-spin rounded-full h-4 w-4 border-2 border-white/20 border-t-white"></span>
                    <span>Logging in…</span>
                  {:else if retryAfter > 0}
                    <span>Wait {retryAfter}s</span>
                  {:else}
                    <span>Login</span>
                  {/if}
                </button>

                {#if !clientKeyOnly}
                <p class="text-xs text-text-muted mt-2">
                  Clients use their email and <code class="bg-surface-2 px-1.5 py-0.5 rounded text-text-main font-mono">sk-...</code> API key.
                </p>
                <p class="text-xs text-text-muted">
                  Default password is <code class="bg-surface-2 px-1.5 py-0.5 rounded text-text-main font-mono">123456</code>
                </p>
                {#if hasPassword === false}
                  <p class="text-xs text-amber-600 dark:text-amber-400">
                    Security risk: no password set. You will be asked to set one when logging in remotely.
                  </p>
                {/if}
                {/if}
              </form>
            {:else if errorMessage}
              <p class="text-xs text-red-500">{errorMessage}</p>
            {/if}
            {/if}
          </div>
        {/if}
      </div>
    {/if}
  </div>
</div>
