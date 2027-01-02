<script lang="ts">
  import SettingsSection from '../../lib/ui/SettingsSection.svelte'
  import SettingRow from '../../lib/ui/SettingRow.svelte'
  import Button from '../../lib/ui/Button.svelte'
  import { BRAND } from '../../lib/brand'
  import { api } from '../../api/client'
  import type { AuthMode } from '../../lib/oidcSettings'

  interface Props {
    authMode: AuthMode
    ssoType: 'oidc' | 'saml'
    storedAuthMode: AuthMode
    oidcIssuerUrl: string
    oidcClientId: string
    oidcClientSecret: string
    oidcScopes: string
    samlEntryPoint: string
    samlIssuer: string
    samlCert: string
    ssoAllowedEmails: string
  }

  let {
    authMode = $bindable(),
    ssoType,
    storedAuthMode,
    oidcIssuerUrl = $bindable(),
    oidcClientId = $bindable(),
    oidcClientSecret = $bindable(),
    oidcScopes = $bindable(),
    samlEntryPoint = $bindable(),
    samlIssuer = $bindable(),
    samlCert = $bindable(),
    ssoAllowedEmails = $bindable(),
  }: Props = $props()

  let protocol = $derived(authMode === 'oidc' || authMode === 'saml' ? authMode : ssoType)
  let isTesting = $state(false)
  let testResult = $state<{ ok: boolean; text: string } | null>(null)

  // A result belongs to the protocol it was run for.
  $effect(() => {
    void protocol
    testResult = null
  })

  async function testConnection() {
    isTesting = true
    testResult = null
    try {
      // Blank fields make the server test the stored value.
      const res = await api.testSso(
        protocol,
        protocol === 'saml'
          ? { samlEntryPoint, samlIssuer, samlCert }
          : { issuerUrl: oidcIssuerUrl, clientId: oidcClientId, clientSecret: oidcClientSecret.trim(), scopes: oidcScopes }
      )
      testResult = { ok: res.ok, text: res.error || res.message || '' }
    } catch (err) {
      testResult = { ok: false, text: err instanceof Error ? err.message : String(err) }
    } finally {
      isTesting = false
    }
  }
</script>

<SettingsSection id="single-sign-on" title="Single Sign-On (SSO)" help="Let people sign in with your company's identity provider.">
  <SettingRow label="Authentication Mode" for="auth-mode-select">
    <select id="auth-mode-select" bind:value={authMode} class="field-control">
      <option value="password">Password Only</option>
      <option value="oidc">OpenID Connect (OIDC)</option>
      <option value="saml">SAML 2.0 SSO</option>
      {#if storedAuthMode === 'sso'}<option value="sso">SSO only</option>{/if}
      {#if storedAuthMode === 'both'}<option value="both">Password and SSO</option>{/if}
    </select>
  </SettingRow>
  {#if authMode !== 'password' && protocol === 'oidc'}
    <SettingRow label="Issuer URL" for="oidc-issuer">
      <input id="oidc-issuer" type="text" bind:value={oidcIssuerUrl} placeholder="https://accounts.google.com or Okta URL" class="field-control" />
    </SettingRow>
    <SettingRow label="Client ID" for="oidc-client-id">
      <input id="oidc-client-id" type="text" bind:value={oidcClientId} placeholder="client-id" class="field-control" />
    </SettingRow>
    <SettingRow label="Client Secret" for="oidc-client-secret" help="Required for confidential clients. The saved secret is never shown; leave this blank to keep it, or type a new value to replace it.">
      <input id="oidc-client-secret" type="password" autocomplete="new-password" bind:value={oidcClientSecret} placeholder="Leave blank to keep the saved secret" class="field-control" />
    </SettingRow>
    <SettingRow label="Scopes" for="oidc-scopes">
      <input id="oidc-scopes" type="text" bind:value={oidcScopes} placeholder="openid profile email" class="field-control" />
    </SettingRow>
  {:else if authMode !== 'password'}
    <SettingRow label="SAML EntryPoint (SSO URL)" for="saml-entrypoint">
      <input id="saml-entrypoint" type="text" bind:value={samlEntryPoint} placeholder="https://idp.example.com/sso" class="field-control" />
    </SettingRow>
    <SettingRow label="SP Entity ID / Issuer" for="saml-issuer">
      <input id="saml-issuer" type="text" bind:value={samlIssuer} placeholder={`https://${BRAND.slug}.local`} class="field-control" />
    </SettingRow>
    <SettingRow label="X.509 Certificate (PEM)" for="saml-cert">
      <textarea
        id="saml-cert"
        bind:value={samlCert}
        rows={3}
        placeholder="-----BEGIN CERTIFICATE-----&#10;...&#10;-----END CERTIFICATE-----"
        class="field-control font-mono"
      ></textarea>
    </SettingRow>
  {/if}
  {#if authMode !== 'password'}
    <SettingRow label="Connection" help="Test before saving. A setup that turns off password login is saved only after it passes.">
      <Button variant="secondary" size="sm" onclick={testConnection} disabled={isTesting}>
        {isTesting ? 'Testing…' : 'Test connection'}
      </Button>
      {#if testResult}
        <p class="mt-1 text-xs {testResult.ok ? 'text-success' : 'text-danger'}" role="status">{testResult.text}</p>
      {/if}
    </SettingRow>
    <SettingRow
      label="Allowed emails or domains"
      for="sso-allowed"
      help="Everyone listed here becomes an admin, one address or domain per line. While this is empty, SSO login is refused. The password keeps working until someone on the list has signed in with SSO."
    >
      <textarea
        id="sso-allowed"
        bind:value={ssoAllowedEmails}
        rows={3}
        placeholder="you@example.com&#10;example.com"
        class="field-control font-mono"
      ></textarea>
    </SettingRow>
  {/if}
</SettingsSection>
