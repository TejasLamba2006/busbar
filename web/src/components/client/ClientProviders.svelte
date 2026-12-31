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
  import { CODEX_REDIRECT_URI, oauthLoopbackCallbackURL } from '../../lib/oauth-handoff'

  // The server refuses these whatever the form offers (crates/busbar-api providers/client_rules.rs).
  const LOCAL = ['comfyui', 'coqui', 'ollama-local', 'sdwebui', 'searxng', 'tortoise']
  const KEYED = ['apikey', 'freeTier', 'webCookie']

  let connections = $state<ProviderConnection[]>([])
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
        request<{ connections: ProviderConnection[] }>('/api/providers'),
        request<Record<string, string[]>>('/api/models/disabled'),
      ])
      connections = root.connections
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

  let signInProvider = $state<'claude' | 'codex'>('claude')
  let session = $state<{ provider: string; url: string; state: string; codeVerifier: string; redirectUri: string } | null>(null)
  let pasted = $state('')

  // Both providers only accept their own loopback address, so the browser ends on a page that
  // does not load and the client pastes its address here.
  const startSignIn = () =>
    act('signin', async () => {
      const provider = signInProvider
      const { port, protocol } = window.location
      const redirectUri =
        provider === 'codex' ? CODEX_REDIRECT_URI : oauthLoopbackCallbackURL(port, protocol === 'https:')
      session = { ...(await api.pkceAuthorize(provider, { redirectUri })), provider }
    })

  const finishSignIn = (event: Event) => {
    event.preventDefault()
    act('signin', async () => {
      if (!session) return
      const text = pasted.trim()
      const back = text.includes('://') ? new URL(text).searchParams : new URLSearchParams({ code: text })
      const code = back.get('code')
      if (!code) throw new Error(back.get('error_description') || back.get('error') || 'This address has no code in it.')
      if (back.has('state') && back.get('state') !== session.state) {
        throw new Error('This address is from another sign-in. Start again.')
      }
      const { provider, codeVerifier, redirectUri, state } = session
      await api.pkceExchange({ provider, code, codeVerifier, redirectUri, state })
      session = null
      pasted = ''
      notice = 'Signed in. The models your key may call use this account first.'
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

  <Card title="Sign in with an account">
    {#if !session}
      <div class="flex flex-wrap items-end gap-3">
        <label class="block space-y-1.5">
          <span class="text-xs text-text-muted">Account</span>
          <select bind:value={signInProvider} class={field}>
            <option value="claude">Claude</option>
            <option value="codex">ChatGPT (Codex)</option>
          </select>
        </label>
        <Button disabled={busy === 'signin'} onclick={startSignIn}>Start sign-in</Button>
      </div>
    {:else}
      <form class="flex flex-col gap-3" onsubmit={finishSignIn}>
        <p class="text-sm text-text-muted">
          <a class="underline" href={session.url} target="_blank" rel="noopener noreferrer">Open the sign-in page</a>
          and approve. The page after that may not load. Copy its address and paste it here.
        </p>
        <Input label="Address or code" bind:value={pasted} required id="client-sign-in-code" />
        <div class="flex gap-3">
          <Button type="submit" disabled={busy === 'signin'}>Finish sign-in</Button>
          <Button variant="ghost" onclick={() => (session = null)}>Cancel</Button>
        </div>
      </form>
    {/if}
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
