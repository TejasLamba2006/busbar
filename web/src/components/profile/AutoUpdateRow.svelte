<script lang="ts">
  import { onMount } from 'svelte'
  import { api } from '../../api/client'
  import SettingRow from '../../lib/ui/SettingRow.svelte'
  import Toggle from '../../lib/ui/Toggle.svelte'

  let status = $state<Awaited<ReturnType<typeof api.getUpdateStatus>> | null>(null)
  let saving = $state(false)
  let error = $state('')

  const message = (err: unknown) => (err instanceof Error ? err.message : String(err))

  onMount(async () => {
    try {
      status = await api.getUpdateStatus()
    } catch (err) {
      error = message(err)
    }
  })

  async function save(enabled: boolean) {
    if (!status) return
    saving = true
    error = ''
    try {
      status.autoUpdateEnabled = (await api.setAutoUpdate(enabled)).autoUpdateEnabled
      if (status.autoUpdateEnabled !== enabled) error = 'Busbar was started with --auto-update or AUTO_UPDATE=true, which keeps this on.'
    } catch (err) {
      error = message(err)
    } finally {
      saving = false
    }
  }
</script>

<SettingRow label="Automatic updates" layout="switch">
  {#snippet help()}
    {#if status && !status.canUpdate}
      {status.updateHint}
    {:else}
      Checks npm every 6 hours, installs a new version and restarts when no chat request is running, after 10 minutes at the latest. A version that does not start is replaced by the old one.
    {/if}
    {#if error}<span class="mt-1 block text-danger" role="alert">{error}</span>{/if}
  {/snippet}
  <span data-save-hint="off">
    <Toggle
      checked={status?.autoUpdateEnabled ?? false}
      label="Automatic updates"
      disabled={!status || saving || (!status.canUpdate && !status.autoUpdateEnabled)}
      onChange={save}
    />
  </span>
</SettingRow>
