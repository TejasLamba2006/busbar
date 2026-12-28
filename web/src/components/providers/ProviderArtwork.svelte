<script lang="ts">
  // A provider's logo, or a tile with its initials on its own colour. Which of
  // the two is known at build time, so a missing logo never costs a request.
  import { getArtworkPath, getProviderGlyph } from '../connections/types'
  interface Props {
    /** Provider id or alias; falls back to the glyph when absent. */
    id?: string | null
    /** apiType picks between the OpenAI chat and Responses glyphs. */
    apiType?: string
    /** Alt text; the provider's display name when omitted. */
    alt?: string
    /** Has to set the size: the tile scales its initials from it. */
    class?: string
    /** Inline style forwarded to the image, for per-surface sizing. */
    style?: string
  }

  let { id, apiType, alt, class: klass = '', style = '' }: Props = $props()

  const src = $derived(getArtworkPath(id, apiType))
  const glyph = $derived(getProviderGlyph(id))
  const label = $derived(alt ?? glyph.name)
</script>

{#if src}
  <img {src} alt={label} class={klass} {style} loading="lazy" decoding="async" />
{:else}
  <span class="provider-tile {klass}" style="--tile:{glyph.color};{style}" role="img" aria-label={label} title={label}>
    <span aria-hidden="true">{glyph.initials}</span>
  </span>
{/if}
