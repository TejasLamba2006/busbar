<script lang="ts">
  import type { ProviderCatalogItem } from '../../lib/providers'
  import { shortLimit, tierLabel } from '../../lib/providerTier'

  interface Props {
    item: Partial<Pick<ProviderCatalogItem, 'tier' | 'promo' | 'freeLimits'>> | undefined
    /** Only the word: the provider's own page states the end date and the limits in full. */
    short?: boolean
  }

  let { item, short = false }: Props = $props()
  const label = $derived(tierLabel(item))
  const detail = $derived(label && !short ? [label.detail, shortLimit(item)].filter(Boolean).join(', ') : '')
</script>

{#if label}
  <span class="inline-flex min-w-0 items-start gap-1.5 text-2xs" title={detail || item?.promo?.note}>
    <span
      class="shrink-0 rounded-sm px-1.5 font-semibold {label.tier === 'free'
        ? 'bg-emerald-100 text-success'
        : 'bg-brand-100 text-primary'}">{label.name}</span
    >
    {#if detail}<span class="min-w-0 text-text-muted">{detail}</span>{/if}
  </span>
{/if}
