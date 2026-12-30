<script lang="ts">
  // The Providers page of a client session: only its own connections, and nothing that edits
  // the gateway (the server refuses every other route).
  import { api, type ProviderConnection } from '../../api/client'
  import { request } from '../../api/runtime'
  import { providerCatalog } from '../../lib/providers'
  import Badge from '../../lib/ui/Badge.svelte'
  import Button from '../../lib/ui/Button.svelte'
  import Card from '../../lib/ui/Card.svelte'
  import Input from '../../lib/ui/Input.svelte'
  import Toggle from '../../lib/ui/Toggle.svelte'
  import { shortName } from './shortName'

  // The server refuses these whatever the form offers (crates/busbar-api providers/client_rules.rs).
  const LOCAL = ['comfyui', 'coqui', 'ollama-local', 'sdwebui', 'searxng', 'tortoise']
  const KEYED = ['apikey', 'freeTier', 'webCookie']

  let connections = $state<ProviderConnection[]>([])
  let assigned = $state<string[]>([])
  let disabled = $state<Record<string, string[]>>({})
  let loaded = $state(false)
  let error = $state('')
  let notice = $state('')
  let busy = $state('')
  let provider = $state('')
  let name = $state('')
  let apiKey = $state('')
  let hideProvider = $state('')
  let hideModel = $state('')

  const options = $derived(
    providerCatalog().filter((p) => KEYED.includes(p.category) && !p.noAuth && !LOCAL.includes(p.id)),
  )
  const label = (id: string) => providerCatalog().find((p) => p.id === id)?.name || id
  const hidden = $derived(Object.entries(disabled).flatMap(([p, ids]) => ids.map((id) => ({ p, id }))))

  const fail = (err: unknown) => (error = err instanceof Error ? err.message : String(err))

  async function load() {
    try {
      const [root, off] = await Promise.all([
        request<{ connections: ProviderConnection[]; assignedModels: string[] }>('/api/providers'),
        request<Record<string, string[]>>('/api/models/disabled'),
      ])
      connections = root.connections
      assigned = root.assignedModels
      disabled = off
    } catch (err) {
      fail(err)
    } finally {
      loaded = true
    }
  }
  load()

  async function act(id: string, work: () => Promise<unknown>) {
    busy = id
    error = ''
    notice = ''
    try {
      await work()
      await load()
    } catch (err) {
      fail(err)
    } finally {
      busy = ''
    }
  }

  const add = (event: Event) => {
    event.preventDefault()
    act('add', async () => {
      await request('/api/providers', {
        method: 'POST',
        body: JSON.stringify({ provider, name, apiKey }),
      })
      name = ''
      apiKey = ''
      notice = 'Added. Your key uses it from now on.'
    })
  }

  const test = (id: string) =>
    act(id, async () => {
      const res = await request<{ valid?: boolean; error?: string }>(
        `/api/providers/${encodeURIComponent(id)}/test`,
        { method: 'POST' },
      )
      notice = res.valid ? 'Connection works.' : res.error || 'Connection failed.'
    })

  const remove = (c: ProviderConnection) => {
    if (confirm(`Delete ${shortName(c)}?`)) act(c.id, () => api.deleteConnection(c.id))
  }

  const setHidden = (p: string, id: string, off: boolean) =>
    act('models', async () => {
      if (off) {
        await request('/api/models/disabled', {
          method: 'POST',
          body: JSON.stringify({ providerAlias: p, ids: [id] }),
        })
        hideModel = ''
      } else {
        await request(
          `/api/models/disabled?providerAlias=${encodeURIComponent(p)}&id=${encodeURIComponent(id)}`,
          { method: 'DELETE' },
        )
      }
    })

  const field =
    'w-full px-3 py-2 rounded-control bg-surface-2 border border-border-subtle text-sm text-text-main outline-none focus:border-brand-500'
</script>

<div class="flex min-w-0 flex-col gap-4">
  {#if error}<p role="alert" class="text-sm text-danger">{error}</p>{/if}
  {#if notice}<p role="status" class="text-sm text-text-muted">{notice}</p>{/if}
  {#if assigned.length}
    <p class="text-sm text-text-muted">Models your key may call: <span class="font-code">{assigned.join(', ')}</span></p>
  {/if}

  <Card title="Your connections">
    {#if !loaded}
      <p class="text-sm text-text-muted">Loading...</p>
    {:else if !connections.length}
      <p class="text-sm text-text-muted">No connections yet. Add a provider key below.</p>
    {:else}
      <ul class="divide-y divide-border-subtle">
        {#each connections as c (c.id)}
          <li class="flex flex-wrap items-center justify-end gap-3 py-3">
            <div class="min-w-0 basis-full sm:flex-1 sm:basis-0">
              <p class="truncate text-sm font-medium text-text-main">{shortName(c)}</p>
              <p class="truncate text-xs text-text-muted">
                {label(c.provider)} <span class="font-code">{c.apiKeyMasked || ''}</span>
              </p>
            </div>
            {#if c.testStatus === 'error'}<Badge tone="danger">{c.lastError || 'error'}</Badge>{/if}
            <Toggle
              checked={c.isActive === 1}
              label={`Use ${shortName(c)}`}
              disabled={busy === c.id}
              onChange={(on) => act(c.id, () => api.updateConnection(c.id, { isActive: on ? 1 : 0 }))}
            />
            <Button variant="secondary" size="sm" disabled={busy === c.id} onclick={() => test(c.id)}>Test</Button>
            <Button variant="ghost" size="sm" disabled={busy === c.id} onclick={() => remove(c)}>Delete</Button>
          </li>
        {/each}
      </ul>
    {/if}
  </Card>

  <Card title="Add a provider key">
    <form class="grid gap-3 sm:grid-cols-2" onsubmit={add}>
      <label class="block space-y-1.5">
        <span class="text-xs text-text-muted">Provider</span>
        <select bind:value={provider} required class={field}>
          <option value="" disabled>Choose a provider</option>
          {#each options as p (p.id)}<option value={p.id}>{p.name}</option>{/each}
        </select>
      </label>
      <Input label="Name" bind:value={name} placeholder="Optional" id="client-connection-name" />
      <Input label="API key or cookie" type="password" bind:value={apiKey} required id="client-connection-key" class="sm:col-span-2" />
      <div><Button type="submit" disabled={busy === 'add'}>Add connection</Button></div>
    </form>
  </Card>

  <Card title="Hidden models" subtitle="Models you hide are refused for your key only.">
    {#if hidden.length}
      <ul class="mb-3 divide-y divide-border-subtle">
        {#each hidden as h (`${h.p}/${h.id}`)}
          <li class="flex items-center gap-3 py-2">
            <span class="min-w-0 flex-1 truncate font-code text-xs">{h.p}/{h.id}</span>
            <Button variant="ghost" size="sm" onclick={() => setHidden(h.p, h.id, false)}>Show</Button>
          </li>
        {/each}
      </ul>
    {/if}
    <form
      class="flex flex-wrap items-end gap-3"
      onsubmit={(event) => {
        event.preventDefault()
        setHidden(hideProvider.trim(), hideModel.trim(), true)
      }}
    >
      <Input label="Provider" bind:value={hideProvider} placeholder="openai" required id="hide-provider" />
      <Input label="Model" bind:value={hideModel} placeholder="gpt-4o" required id="hide-model" />
      <Button type="submit" variant="secondary" disabled={busy === 'models'}>Hide model</Button>
    </form>
  </Card>
</div>
