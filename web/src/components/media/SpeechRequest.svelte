<script lang="ts">
  // Where a speech request goes, with which key, and the same request as curl.
  import { onMount } from 'svelte'
  import { api, getStoredAPIKey, type APIKey, type ProviderConnection } from '../../api/client'
  import { copyToClipboard } from '../../lib/clipboard'
  import { exampleKey } from '../../lib/exampleKey'
  import Button from '../../lib/ui/Button.svelte'
  import FieldRow from './FieldRow.svelte'

  let {
    path,
    providerId,
    apiKeys = [],
    connections = [],
    curl,
    blocked = '',
    running,
    onRun,
    live = '',
  }: {
    path: string
    providerId: string
    apiKeys?: APIKey[]
    connections?: ProviderConnection[]
    curl: (url: string, key: string) => string
    /** What is missing before the request can run. */
    blocked?: string
    running: boolean
    onRun: (url: string, headers: Record<string, string>) => void
    /** WebSocket path of live speech, when the provider has it. */
    live?: string
  } = $props()

  let tunnel = $state('')
  let useTunnel = $state(false)
  let copied = $state(false)
  let apiKey = $state('')

  const accounts = $derived(connections.filter((c) => c.provider === providerId && c.isActive !== 0).length)
  const url = $derived(`${useTunnel && tunnel ? tunnel : window.location.origin}${path}`)
  const liveUrl = $derived(live ? `${new URL(url).origin.replace(/^http/, 'ws')}${live}` : '')
  const hiddenKey = $derived(apiKey ? `${apiKey.slice(0, 8)}${'•'.repeat(12)}` : 'YOUR_KEY')

  onMount(() => {
    apiKey = getStoredAPIKey() || exampleKey(apiKeys)
    api.getTunnelStatus?.().then((d: any) => {
      tunnel = d?.tunnel?.publicUrl || d?.tunnel?.tunnelUrl || d?.publicUrl || ''
    }).catch(() => {})
  })

  async function copy() {
    if (!(await copyToClipboard(curl(url, apiKey || 'YOUR_KEY')))) return
    copied = true
    setTimeout(() => (copied = false), 2000)
  }
</script>

<div class="flex flex-col gap-3 border-t border-border-subtle pt-4">
  <FieldRow label="Endpoint">
    <div class="flex min-w-0 items-center gap-2">
      <span class="min-w-0 flex-1 truncate rounded-control bg-sidebar px-3 py-2 font-mono text-xs text-text-main" title={url}>{url}</span>
      {#if tunnel}
        <Button size="sm" variant={useTunnel ? 'secondary' : 'outline'} onclick={() => (useTunnel = !useTunnel)}>
          {useTunnel ? 'Use local address' : 'Use tunnel'}
        </Button>
      {/if}
    </div>
  </FieldRow>
  {#if liveUrl}
    <FieldRow label="Live endpoint">
      <span class="block break-all rounded-control bg-sidebar px-3 py-2 font-mono text-xs text-text-main">{liveUrl}</span>
    </FieldRow>
  {/if}
  <FieldRow label="API key">
    <span class="block truncate rounded-control bg-sidebar px-3 py-2 text-xs text-text-muted">
      {#if apiKey}
        <span class="font-mono text-text-main">{hiddenKey}</span>
      {:else if accounts > 0}
        Using the stored key of {accounts} {accounts === 1 ? 'account' : 'accounts'}
      {:else}
        No key configured
      {/if}
    </span>
  </FieldRow>

  <div class="flex flex-wrap items-center justify-between gap-2">
    <h3 class="text-xs font-semibold text-text-muted">Request</h3>
    <div class="flex items-center gap-2">
      <Button size="sm" variant="outline" icon={copied ? 'check' : 'content_copy'} onclick={copy}>{copied ? 'Copied' : 'Copy'}</Button>
      <Button
        size="sm"
        icon="play_arrow"
        loading={running}
        disabled={!!blocked}
        onclick={() => onRun(url, apiKey ? { Authorization: `Bearer ${apiKey}` } : {})}
      >
        Run
      </Button>
    </div>
  </div>
  {#if blocked}
    <p class="text-xs text-text-muted sm:text-right">{blocked}</p>
  {/if}
  <pre class="whitespace-pre-wrap break-all rounded-control bg-sidebar px-3 py-2.5 font-mono text-xs text-text-main">{curl(url, hiddenKey)}</pre>
</div>
