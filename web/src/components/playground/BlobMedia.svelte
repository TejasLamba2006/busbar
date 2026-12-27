<script lang="ts">
  let { blob, kind, name }: { blob: Blob; kind: 'audio' | 'image'; name: string } = $props()

  let url = $state('')
  $effect(() => {
    const next = URL.createObjectURL(blob)
    url = next
    return () => URL.revokeObjectURL(next)
  })
</script>

{#if url}
  {#if kind === 'audio'}
    <audio src={url} controls aria-label={name} class="w-full max-w-md"></audio>
    <a href={url} download={name} class="text-xs text-brand-500 hover:underline">Download</a>
  {:else}
    <img src={url} alt={name} class="max-h-32 rounded-lg border border-border-subtle" />
  {/if}
{/if}
