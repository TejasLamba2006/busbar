<script lang="ts">
  import SettingsSection from '../../lib/ui/SettingsSection.svelte'
  import SettingRow from '../../lib/ui/SettingRow.svelte'
  import { BRAND } from '../../lib/brand'
  import Input from '../../lib/ui/Input.svelte'
  import { api } from '../../api/client'

  interface Props {
    appName: string
    appLogoUrl: string
    appDescription: string
    appTagline: string
    loginLogo: string
    trayAppName: string
    trayIcon: string
    onRefresh?: () => void
  }

  let isUploadingLogo = $state(false)
  let logoUploadError = $state('')
  let logoFileInput = $state<HTMLInputElement | null>(null)

  /** Uploads the white-label logo and adopts the URL the gateway stored it
      under. The upload writes appLogoUrl on the server, so the field is
      refreshed from the response rather than guessed here. */
  async function uploadLogoFile(file: File) {
    isUploadingLogo = true
    logoUploadError = ''
    try {
      const res = await api.uploadLogo(file)
      appLogoUrl = res.appLogoUrl
      onRefresh?.()
    } catch (err) {
      logoUploadError = err instanceof Error ? err.message : String(err)
    } finally {
      isUploadingLogo = false
    }
  }
  /** Reads the picked file off the input and clears it afterwards, so choosing
      the same file twice in a row fires change again. The File is captured
      before the reset: clearing the input drops its files list. */
  function handleLogoFileSelected(e: Event) {
    const input = e.target as HTMLInputElement
    const file = input.files?.[0]
    input.value = ''
    if (file) uploadLogoFile(file)
  }

  let {
    appName = $bindable(),
    appLogoUrl = $bindable(),
    appDescription = $bindable(),
    appTagline = $bindable(),
    loginLogo = $bindable(),
    trayAppName = $bindable(),
    trayIcon = $bindable(),
    onRefresh,
  }: Props = $props()
</script>

<!-- White-label branding. An empty value falls back to the project defaults. -->
<SettingsSection
  id="branding"
  title="White-label branding"
  help={`The name and logo this dashboard shows. Leave a field blank to use the ${BRAND.name} default.`}
>
  <SettingRow label="Application name" for="brand-name">
    <Input id="brand-name" bind:value={appName} placeholder={BRAND.name} />
  </SettingRow>
  <SettingRow label="Logo URL" for="brand-logo" help="An HTTPS URL, or a local absolute path such as /logo.png">
    <div class="space-y-3">
      <Input id="brand-logo" bind:value={appLogoUrl} placeholder="https://example.com/logo.png" />
      <div class="flex items-center gap-2">
        <input
          type="file"
          accept=".png,.svg,.webp,.jpg,.jpeg,image/png,image/svg+xml,image/webp,image/jpeg"
          bind:this={logoFileInput}
          onchange={handleLogoFileSelected}
          class="hidden"
        />
        <button
          type="button"
          class="inline-flex h-10 shrink-0 cursor-pointer items-center gap-1.5 rounded-control border border-border px-3 text-xs font-semibold text-text-main transition-colors hover:border-text-subtle disabled:opacity-50 sm:h-9"
          disabled={isUploadingLogo}
          onclick={() => logoFileInput?.click()}
        >
          <span class="material-symbols-outlined text-[16px]" aria-hidden="true">upload</span>
          {isUploadingLogo ? 'Uploading…' : 'Upload image'}
        </button>
        <span class="text-2xs text-text-subtle">PNG, SVG, WebP or JPEG, up to 2 MB</span>
      </div>
      {#if logoUploadError}
        <p class="text-2xs font-medium text-danger">{logoUploadError}</p>
      {/if}
      {#if appLogoUrl}
        <div class="flex items-center gap-3 ">
          <img src={appLogoUrl} alt="Logo preview" class="h-10 w-10 rounded object-contain" />
          <span class="text-xs text-text-muted">Preview</span>
        </div>
      {/if}
    </div>
  </SettingRow>
  <SettingRow label="Application description" for="brand-description">
    <textarea
      id="brand-description"
      bind:value={appDescription}
      placeholder="A short description shown in the dashboard footer."
      rows="3"
      class="field-control"
    ></textarea>
  </SettingRow>
  <SettingRow label="Tagline" for="brand-tagline" help="Shown on the login screen beneath the app name.">
    <Input id="brand-tagline" bind:value={appTagline} placeholder="Your gateway, your rules" />
  </SettingRow>
  <SettingRow label="Login logo URL" for="brand-login-logo" help="An HTTPS URL, or a local absolute path such as /login-logo.png">
    <Input id="brand-login-logo" bind:value={loginLogo} placeholder="https://example.com/login-logo.png" />
  </SettingRow>
  <SettingRow label="Tray app name" for="brand-tray-name" help="Name shown in the system tray companion.">
    <Input id="brand-tray-name" bind:value={trayAppName} placeholder={BRAND.name} />
  </SettingRow>
  <SettingRow label="Tray icon URL" for="brand-tray-icon" help="An HTTPS URL for the tray companion icon (.ico, .png).">
    <Input id="brand-tray-icon" bind:value={trayIcon} placeholder="https://example.com/tray-icon.ico" />
  </SettingRow>
</SettingsSection>
