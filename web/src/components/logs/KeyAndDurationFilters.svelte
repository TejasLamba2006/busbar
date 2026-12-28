<script lang="ts">
  // The caller-key and minimum-duration selects the Requests and Timeline tabs share.
  import { MIN_DURATIONS } from './filters'
  import { FIELD } from './ui'
  import type { KeyChoice } from './types'

  let { apiKey = $bindable(), minMs = $bindable(), keys, onchange }:
    { apiKey: string; minMs: number; keys: KeyChoice[]; onchange?: () => void } = $props()

  // A choice from the URL keeps its option before the list arrives, or after its key is deleted.
  const unlisted = $derived(!!apiKey && apiKey !== 'none' && !keys.some((k) => k.id === apiKey))
  const durations = $derived(!minMs || MIN_DURATIONS.includes(minMs) ? MIN_DURATIONS : [...MIN_DURATIONS, minMs])
</script>

<select class="{FIELD} max-w-full" bind:value={apiKey} {onchange} aria-label="API key">
  <option value="">All API keys</option>
  <option value="none">No API key</option>
  {#each keys as key (key.id)}<option value={key.id}>{key.name}</option>{/each}
  {#if unlisted}<option value={apiKey}>Unknown key</option>{/if}
</select>
<select class={FIELD} bind:value={minMs} {onchange} aria-label="Minimum duration">
  <option value={0}>Any duration</option>
  {#each durations as ms (ms)}<option value={ms}>Over {ms / 1000}s</option>{/each}
</select>
