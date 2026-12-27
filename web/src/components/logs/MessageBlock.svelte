<script lang="ts">
  import type { ContentPart, ToolCall } from './types'

  const CAP = 20_000
  const ROLE: Record<string, string> = {
    system: 'border-purple-500/30 bg-purple-500/5',
    user: 'border-blue-500/30 bg-blue-500/5',
    assistant: 'border-green-500/30 bg-green-500/5',
    tool: 'border-amber-500/30 bg-amber-500/5',
  }

  let { role, content, toolCalls = [], thinking = '' }: {
    role: string
    content: unknown
    toolCalls?: ToolCall[]
    thinking?: string
  } = $props()

  let full = $state(false)

  const pretty = (v: unknown) => (typeof v === 'string' ? v : JSON.stringify(v, null, 2))
  // Text, tool calls and anything else, as labelled chunks of text.
  const parts = $derived.by(() => {
    const out: { label: string; text: string }[] = []
    const list: unknown[] = Array.isArray(content) ? content : content == null ? [] : [content]
    for (const item of list) {
      if (typeof item !== 'object' || item === null) out.push({ label: '', text: String(item) })
      else {
        const part = item as ContentPart // captured JSON; every member is read defensively
        if (part.type === 'tool_use') out.push({ label: `tool call ${part.name ?? ''}`, text: pretty(part.input ?? '') })
        else if (part.type === 'tool_result') out.push({ label: 'tool result', text: pretty(part.content ?? '') })
        else if (typeof part.text === 'string') out.push({ label: '', text: part.text })
        else out.push({ label: part.type ?? '', text: pretty(part) })
      }
    }
    for (const call of toolCalls) {
      out.push({
        label: `tool call ${call.function?.name ?? call.name ?? ''}`,
        text: pretty(call.function?.arguments ?? call.arguments ?? call.input ?? ''),
      })
    }
    return out
  })
  const long = $derived(parts.some((part) => part.text.length > CAP))
</script>

<div class="rounded-[10px] border p-3 [content-visibility:auto] [contain-intrinsic-size:auto_80px] {ROLE[role] ?? 'border-border-subtle bg-surface-2'}">
  <div class="mb-1 text-[10px] font-semibold uppercase tracking-wide text-text-muted">{role}</div>
  {#if thinking}
    <details class="mb-2">
      <summary class="cursor-pointer text-[11px] text-text-muted">Thinking</summary>
      <div class="mt-1 whitespace-pre-wrap break-words text-xs italic text-text-muted">{thinking}</div>
    </details>
  {/if}
  {#each parts as part, i (i)}
    {#if part.label}<div class="mt-1 font-mono text-[11px] text-text-muted">{part.label}</div>{/if}
    <div class="whitespace-pre-wrap break-words text-xs text-text-main">{full ? part.text : part.text.slice(0, CAP)}</div>
  {/each}
  {#if long}
    <button type="button" class="mt-2 text-xs text-brand-500 underline" onclick={() => (full = !full)}>{full ? 'Show less' : 'Show the whole text'}</button>
  {/if}
</div>
