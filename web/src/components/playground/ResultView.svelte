<script lang="ts">
  import Button from '../../lib/ui/Button.svelte'
  import BlobMedia from './BlobMedia.svelte'
  import type { Result } from './types'

  let { result, oncheck, checking = false }: { result: Result; oncheck?: () => void; checking?: boolean } = $props()

  const VIDEO_WORDS = { pending: 'Still being made', done: 'Ready', failed: 'The provider could not make this video' }
</script>

{#if result.kind === 'image'}
  <div class="grid gap-3 sm:grid-cols-2">
    {#each result.images as image, i (i)}
      <figure class="overflow-hidden rounded-[12px] border border-border-subtle bg-surface-2">
        <img src={image.src} alt={image.caption || `Generated image ${i + 1}`} referrerpolicy="no-referrer" class="h-auto w-full" />
        <figcaption class="flex items-center justify-between gap-2 p-2 text-xs text-text-muted">
          <span class="line-clamp-2">{image.caption || `Image ${i + 1}`}</span>
          <a href={image.src} download="image-{i + 1}" target="_blank" rel="noreferrer" class="text-brand-500 hover:underline">Download</a>
        </figcaption>
      </figure>
    {/each}
  </div>
{:else if result.kind === 'audio'}
  <div class="flex flex-col items-start gap-1">
    <BlobMedia blob={result.blob} kind="audio" name="speech.mp3" />
  </div>
{:else if result.kind === 'text'}
  <p class="whitespace-pre-wrap break-words text-sm text-text-main">{result.text || 'No words were heard.'}</p>
{:else if result.kind === 'embedding'}
  {#each result.vectors as vector (vector.index)}
    <div class="rounded-[10px] border border-border-subtle bg-surface-2 p-3">
      <p class="text-sm text-text-main">
        Vector {vector.index}: {vector.dimensions === null ? 'encoded' : `${vector.dimensions} dimensions`}
      </p>
      <p class="mt-1 break-all font-code text-xs text-text-muted">{vector.preview}</p>
    </div>
  {/each}
{:else}
  <div class="flex flex-col items-start gap-2">
    <p class="text-sm {result.status === 'failed' ? 'text-danger' : 'text-text-muted'}" role="status">{VIDEO_WORDS[result.status]}</p>
    {#each result.videos as src, i (src)}
      <!-- svelte-ignore a11y_media_has_caption -->
      <video {src} controls class="max-h-[28rem] w-full rounded-[12px] bg-black"></video>
      <a href={src} download="video-{i + 1}" target="_blank" rel="noreferrer" class="text-xs text-brand-500 hover:underline">Download</a>
    {/each}
    {#if result.status === 'pending' && oncheck}
      <Button variant="secondary" size="sm" icon="refresh" loading={checking} onclick={oncheck}>Check again</Button>
    {/if}
  </div>
{/if}
