<script lang="ts">
  import ProviderArtwork from '../providers/ProviderArtwork.svelte'
  import { getArtworkPath, getProviderGlyph } from './types'

  interface Props {
    id?: string | null
    apiType?: string
    size?: 'sm' | 'md' | 'lg'
    class?: string
  }

  let { id, apiType, size = 'sm', class: klass = '' }: Props = $props()

  const box = $derived(size === 'lg' ? 'size-10' : size === 'md' ? 'size-8' : 'size-6')
  const art = $derived(size === 'lg' ? 'size-7' : size === 'md' ? 'size-6' : 'size-[18px]')
</script>

{#if getArtworkPath(id, apiType)}
  <span
    class="{box} flex shrink-0 items-center justify-center overflow-hidden rounded border border-border-subtle bg-surface {klass}"
    title={getProviderGlyph(id).name}
  >
    <ProviderArtwork {id} {apiType} class="{art} object-contain" />
  </span>
{:else}
  <ProviderArtwork {id} class="{box} {klass}" />
{/if}
