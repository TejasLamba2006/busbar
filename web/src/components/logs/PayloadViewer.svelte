<script lang="ts">
  import Button from '../../lib/ui/Button.svelte'
  import { copyToClipboard } from '../../lib/clipboard'
  import { highlightJson } from './filters'
  import { FIELD } from './ui'
  import type { Payload } from './types'

  // Past this much text the browser stalls on layout and highlighting.
  const RENDER_CAP = 200 * 1024
  const SEARCH_CAP = 500 * 1024

  let { value, maxJsonKB }: { value: Payload; maxJsonKB?: number } = $props()

  let wrap = $state(true)
  let showAll = $state(false)
  let query = $state('')
  let copied = $state(false)

  const size = (n: number) => (n >= 1048576 ? `${(n / 1048576).toFixed(1)} MB` : `${Math.max(1, Math.round(n / 1024))} KB`)
  const text = $derived(value._truncated ? '' : JSON.stringify(value, null, 2))
  const matched = $derived.by(() => {
    const needle = query.trim().toLowerCase()
    return needle && text.length < SEARCH_CAP
      ? text.split('\n').filter((line) => line.toLowerCase().includes(needle)).join('\n')
      : text
  })
  const shown = $derived(!showAll && matched.length > RENDER_CAP ? matched.slice(0, RENDER_CAP) : matched)

  async function copy() {
    copied = await copyToClipboard(text)
  }
</script>

{#if value._truncated}
  <div class="rounded-[10px] border border-warning/30 bg-warning/10 p-3 text-xs text-text-main">
    Payload cut at the {maxJsonKB || '?'} KB limit (original {value._originalSize ? size(value._originalSize) : 'unknown'}). Raise the limit in the
    logging settings to keep more.
    {#if value._preview}<pre class="mt-2 max-h-72 overflow-auto whitespace-pre-wrap break-words font-mono text-[11px] text-text-muted">{value._preview}</pre>{/if}
  </div>
{:else}
  <div class="flex flex-col gap-2">
    {#if value._shrunk}
      <div class="rounded-[10px] border border-warning/30 bg-warning/10 p-2 text-xs text-text-main">
        Long text was trimmed to {value._shrunk.stringLimit} characters per field{value._shrunk.arrayKeep
          ? `, and long lists keep only the first 2 and the latest ${value._shrunk.arrayKeep} items`
          : ''} (original {size(value._shrunk.originalSize)}).
      </div>
    {/if}
    <div class="flex flex-wrap items-center gap-2">
      {#if text.length < SEARCH_CAP}
        <input class="{FIELD} w-44" type="search" bind:value={query} placeholder="Filter lines..." aria-label="Filter payload lines" />
      {/if}
      <div class="ml-auto flex gap-2">
        <Button size="sm" variant="outline" icon="wrap_text" onclick={() => (wrap = !wrap)}>{wrap ? 'Wrap on' : 'Wrap off'}</Button>
        <Button size="sm" variant="outline" icon={copied ? 'check' : 'content_copy'} onclick={copy}>Copy</Button>
      </div>
    </div>
    <!-- svelte-ignore a11y_no_noninteractive_tabindex: a scrolling region must be reachable by keyboard -->
    <pre tabindex="0" aria-label="Payload" class="max-h-[60vh] overflow-auto rounded-[10px] bg-surface-2 p-3 font-mono text-[11px] leading-relaxed text-text-main {wrap ? 'whitespace-pre-wrap break-words' : 'whitespace-pre'}">{#if shown.length <= RENDER_CAP}{@html highlightJson(shown)}{:else}{shown}{/if}</pre>
    {#if !showAll && matched.length > RENDER_CAP}
      <Button size="sm" variant="outline" onclick={() => (showAll = true)}>Show all ({size(matched.length)})</Button>
    {/if}
  </div>
{/if}
