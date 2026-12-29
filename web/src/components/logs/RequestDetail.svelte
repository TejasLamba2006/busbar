<script lang="ts">
  // One stored request: facts, payload tabs, copy as cURL / JSON. Mount it keyed by `id`.
  import logs from '../../api/endpoints/logs'
  import Button from '../../lib/ui/Button.svelte'
  import Badge from '../../lib/ui/Badge.svelte'
  import Skeleton from '../Skeleton.svelte'
  import { copyToClipboard } from '../../lib/clipboard'
  import { costIn } from '../../lib/currency.svelte'
  import { notifications } from '../../lib/notifications'
  import { buildCurlSnippet } from './curlSnippet'
  import { formatMs, replyOf } from './filters'
  import MessageBlock from './MessageBlock.svelte'
  import PayloadViewer from './PayloadViewer.svelte'
  import type { Payload, RequestDetail } from './types'

  let { id, maxJsonKB }: { id: string; maxJsonKB?: number } = $props()

  let detail = $state.raw<RequestDetail | null>(null)
  let error = $state('')
  let loading = $state(false)
  let showSkeleton = $state(false)
  let selected = $state('messages')

  const empty = (v: Payload | undefined) => !v || Object.keys(v).length === 0

  async function load(signal: AbortSignal) {
    loading = true
    error = ''
    const timer = detail ? undefined : setTimeout(() => (showSkeleton = true), 150)
    try {
      const res = await logs.requestLogDetail(id, signal)
      if (!signal.aborted) detail = res.detail
    } catch (err) {
      if (!signal.aborted) error = err instanceof Error ? err.message : 'Request details failed to load'
    } finally {
      if (timer !== undefined) clearTimeout(timer)
      showSkeleton = false
      loading = false
    }
  }

  $effect(() => {
    const controller = new AbortController()
    void load(controller.signal)
    return () => controller.abort()
  })

  const tabs = $derived.by(() => {
    if (!detail) return []
    const all = [
      { value: 'messages', label: 'Messages', payload: empty(detail.request) && empty(detail.response) ? undefined : {} },
      { value: 'request', label: 'Request', payload: detail.request },
      { value: 'providerRequest', label: 'Provider request', payload: detail.providerRequest },
      { value: 'providerResponse', label: 'Provider response', payload: detail.providerResponse },
      { value: 'response', label: 'Response', payload: detail.response },
    ]
    return all.filter((t) => !empty(t.payload) || (t.value === 'messages' && t.payload))
  })
  const active = $derived(tabs.find((t) => t.value === selected) ?? tabs[0])

  // What the Messages view shows for chat and non-chat (decision, image, search) requests alike.
  const talk = $derived.by(() => {
    const req = detail?.request
    const res = detail?.response && replyOf(detail.response)
    const messages = Array.isArray(req?.messages) ? req.messages : []
    const input = messages.length ? undefined : (req?.state ?? req?.prompt ?? req?.input ?? req?.query ?? req?.url ?? req?.file)
    const answered = res && !res._truncated && (res.content || res.thinking || res.tool_calls?.length)
    const output = answered || !res || res._truncated || empty(res) ? undefined : (res.answers ?? res.text ?? res.results ?? res)
    return { messages, input, reply: answered ? res : undefined, output }
  })

  async function copy(what: 'cURL' | 'JSON') {
    if (!detail) return
    const text = what === 'cURL' ? buildCurlSnippet(detail, window.location.origin) : JSON.stringify(detail, null, 2)
    if (await copyToClipboard(text)) notifications.success(`${what} copied`)
    else notifications.error(`Could not copy the ${what}`)
  }
</script>

{#if error}
  <p class="mb-3 text-sm text-danger" role="alert">Failed to load: {error} <button type="button" class="underline" disabled={loading} onclick={() => { const controller = new AbortController(); void load(controller.signal) }}>Retry</button></p>
  {#if detail}<p class="text-sm text-text-muted">Showing last loaded details.</p>{/if}
{:else if !detail && showSkeleton}
  <Skeleton variant="lines" rows={5} />
{:else if !detail}
  <div class="min-h-24"></div>
{:else}
  <div class="flex flex-col gap-3">
    <div class="flex flex-wrap items-center gap-2">
      <span class="break-all font-mono text-sm text-text-main">{detail.model}</span>
      <Badge tone={detail.status === 'success' ? 'success' : 'danger'} size="sm">{detail.status || '?'}</Badge>
      {#if detail.timestamp}<span class="text-xs text-text-muted">{new Date(detail.timestamp).toLocaleString()}</span>{/if}
    </div>
    <dl class="flex flex-wrap gap-1.5 text-2xs">
      {#each [
        ['provider', detail.provider || '-'],
        ['connection', detail.connectionId?.slice(0, 8) || '-'],
        ['duration', formatMs(detail.latency?.total)],
        ['TTFB', detail.latency?.ttft ? formatMs(detail.latency.ttft) : '-'],
        ['in', (detail.tokens?.prompt_tokens ?? 0).toLocaleString()],
        ['out', (detail.tokens?.completion_tokens ?? 0).toLocaleString()],
        ['cached', (detail.tokens?.cached_tokens ?? 0).toLocaleString()],
        ['cost', detail.unpriced ? 'no price' : costIn(detail.cost ?? 0, 6)],
      ] as [label, value] (label)}
        <div class="inline-flex gap-1 rounded border border-border-subtle bg-surface-2 px-2 py-0.5">
          <dt class="text-text-muted">{label}</dt>
          <dd class="font-mono text-text-main">{value}</dd>
        </div>
      {/each}
    </dl>
    <div class="flex flex-wrap gap-2">
      <Button size="sm" variant="outline" icon="terminal" onclick={() => copy('cURL')}>Copy as cURL</Button>
      <Button size="sm" variant="outline" icon="content_copy" onclick={() => copy('JSON')}>Copy all as JSON</Button>
    </div>
    {#if active}
      <div class="flex flex-wrap gap-1" role="group" aria-label="Payload">
        {#each tabs as tab (tab.value)}
          <Button size="sm" variant={tab === active ? 'secondary' : 'ghost'} onclick={() => (selected = tab.value)}>{tab.label}</Button>
        {/each}
      </div>
      {#if active.value !== 'messages'}
        {#key active.value}<PayloadViewer value={active.payload ?? {}} {maxJsonKB} />{/key}
      {:else if detail.request?._truncated}
        <PayloadViewer value={detail.request} {maxJsonKB} />
      {:else}
        <div class="flex flex-col gap-2">
          {#each talk.messages as message, i (i)}
            {#if message._omitted !== undefined}
              <p class="text-center text-2xs text-text-muted">… {message._omitted} earlier messages omitted to fit the limit …</p>
            {:else}
              <MessageBlock role={message.role ?? 'unknown'} content={message.content} toolCalls={message.tool_calls} />
            {/if}
          {/each}
          {#if talk.input !== undefined}<MessageBlock role="user" content={talk.input} />{/if}
          {#if talk.reply}
            <MessageBlock role="assistant" content={talk.reply.content} thinking={talk.reply.thinking} toolCalls={talk.reply.tool_calls} />
          {/if}
          {#if talk.output !== undefined}<MessageBlock role="assistant" content={talk.output} />{/if}
        </div>
      {/if}
    {:else}
      <p class="text-xs text-text-muted">No payload stored for this request.</p>
    {/if}
  </div>
{/if}
