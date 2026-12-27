<script lang="ts">
  import { renderMarkdown } from '../../lib/markdown'
  import Button from '../../lib/ui/Button.svelte'
  import BlobMedia from './BlobMedia.svelte'
  import ResultView from './ResultView.svelte'
  import type { Message, ToolCall } from './types'

  let {
    messages,
    busy,
    raw,
    onedit,
    onretry,
    ontoolresults,
    oncheckvideo,
  }: {
    messages: Message[]
    /** A request is running; its reply is the last message. */
    busy: boolean
    raw: boolean
    onedit: (index: number) => void
    onretry: (index: number) => void
    ontoolresults: () => void
    oncheckvideo: (message: Message) => void
  } = $props()

  let log: HTMLDivElement | undefined = $state()
  $effect(() => {
    void messages.length
    void messages.at(-1)?.content
    if (log) log.scrollTop = log.scrollHeight
  })

  const answered = (calls: ToolCall[]) => calls.every((call) => call.result !== undefined && call.result !== '')
</script>

<div bind:this={log} role="log" aria-label="Conversation" class="flex max-h-[60vh] min-h-24 flex-col gap-4 overflow-y-auto rounded-[14px] border border-border-subtle bg-surface p-3">
  {#each messages as message, i (message.id)}
    {@const last = i === messages.length - 1}
    <article class="flex min-w-0 flex-col gap-1.5">
      <div class="flex items-center gap-2 text-[11px] text-text-subtle">
        <span class="font-semibold uppercase tracking-wider text-text-muted">{message.role === 'user' ? 'You' : 'Reply'}</span>
        {#if message.note}<span>{message.note}</span>{/if}
        {#if busy && last}<span class="text-brand-500" role="status">working…</span>{/if}
        {#if !busy}
          <span class="ml-auto flex gap-1">
            {#if message.role === 'user'}
              <button type="button" onclick={() => onedit(i)} class="min-h-8 cursor-pointer px-1.5 hover:text-text-main">Edit</button>
            {:else}
              <button type="button" onclick={() => onretry(i)} class="min-h-8 cursor-pointer px-1.5 hover:text-text-main">Retry</button>
            {/if}
          </span>
        {/if}
      </div>

      {#if message.content}
        {#if message.role === 'user' || raw || (busy && last)}
          <p class="whitespace-pre-wrap break-words text-sm text-text-main">{message.content}</p>
        {:else}
          <!-- renderMarkdown escapes raw HTML and drops script URLs. -->
          <div class="markdown-body break-words text-sm text-text-main">{@html renderMarkdown(message.content)}</div>
        {/if}
      {/if}

      {#each message.attachments ?? [] as attachment (attachment)}
        {#if attachment.type.startsWith('image/')}
          <BlobMedia blob={attachment.file} kind="image" name={attachment.name} />
        {:else}
          <p class="flex items-center gap-1 text-xs text-text-muted">
            <span class="material-symbols-outlined text-[16px]" aria-hidden="true">attach_file</span>{attachment.name}
          </p>
        {/if}
      {/each}

      {#if message.reasoning}
        <details class="text-xs text-text-muted">
          <summary class="cursor-pointer select-none">Reasoning</summary>
          <p class="mt-1 whitespace-pre-wrap break-words font-code text-text-subtle">{message.reasoning}</p>
        </details>
      {/if}

      {#if message.toolCalls?.length}
        {#each message.toolCalls as call (call.id)}
          <div class="rounded-[10px] border border-border-subtle bg-surface-2 p-3">
            <p class="flex items-center gap-1.5 text-xs font-semibold text-text-main">
              <span class="material-symbols-outlined text-[16px]" aria-hidden="true">build</span>
              Tool call: <span class="font-code">{call.name}</span>
            </p>
            <pre class="mt-1 whitespace-pre-wrap break-all font-code text-xs text-text-muted">{call.arguments}</pre>
            <textarea
              bind:value={call.result}
              rows="2"
              aria-label="Result of {call.name}"
              placeholder="Type what this tool returned"
              disabled={busy || !last}
              class="mt-2 w-full rounded-[8px] border border-border-subtle bg-surface px-2 py-1.5 font-code text-xs text-text-main outline-none focus:border-brand-500 disabled:opacity-60"
            ></textarea>
          </div>
        {/each}
        {#if last && !busy}
          <Button size="sm" icon="send" disabled={!answered(message.toolCalls)} onclick={ontoolresults}>Send tool results</Button>
        {/if}
      {/if}

      {#if message.result}
        <ResultView result={message.result} oncheck={busy ? undefined : () => oncheckvideo(message)} />
      {/if}
      {#if message.error}
        <p class="text-sm text-danger" role="alert">{message.error}</p>
      {/if}
    </article>
  {/each}
</div>
