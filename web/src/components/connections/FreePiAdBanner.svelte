<script lang="ts">
  // Free Pi's banner ad.
  //
  // free-pi pays for inference with advertising, and upstream gates completions
  // on ad impression records. This component renders a creative this gateway
  // served and reports the impression only after a person could have seen it
  // (see watchAdView): a fabricated impression is a false claim to the
  // advertiser whose spend funds the inference.
  //
  // If the ad service has nothing or fails, it renders nothing and reports
  // nothing. An ad is decoration; it must never make the page look broken.
  import { api } from '../../api/client'
  import { watchAdView } from '../../lib/ad-view'

  interface Props {
    connectionId: string
  }

  let { connectionId }: Props = $props()

  interface Ad {
    adId: string
    clickUrl?: string
    source?: string
    creative: { title?: string; brandName?: string; body?: string; cta?: string; imageUrl?: string }
  }

  let shown = $state.raw<{ connectionId: string; ad: Ad } | null>(null)
  let card = $state<HTMLElement | null>(null)
  let ad = $derived(shown?.ad)

  $effect(() => {
    let disposed = false
    const id = connectionId
    shown = null
    if (id) {
      api.freePiAd(id).then(
        (res) => {
          if (!disposed && res.ad) shown = { connectionId: id, ad: res.ad }
        },
        // Silently absent: a broken ad service is not a broken dashboard.
        () => {},
      )
    }
    return () => {
      disposed = true
    }
  })

  // One watch per served ad, so one report per ad. A refused report is not the user's problem.
  $effect(() => {
    if (!card || !shown) return
    const { connectionId: id, ad } = shown
    return watchAdView(card, () => void api.freePiImpression(id, ad.adId).catch(() => {}))
  })
</script>

{#if ad}
  <div
    bind:this={card}
    class="mb-4 rounded-[14px] border border-border-subtle bg-surface-2 px-3 py-2.5"
    aria-label="Sponsored"
  >
    <div class="flex items-start gap-3">
      {#if ad.creative.imageUrl}
        <img
          src={ad.creative.imageUrl}
          alt=""
          class="h-12 w-12 shrink-0 rounded-lg object-cover"
          loading="eager"
        />
      {/if}
      <div class="min-w-0 flex-1">
        <p class="mb-0.5 flex items-center gap-1.5 text-[10px] font-medium uppercase tracking-wide text-text-subtle">
          <span class="material-symbols-outlined text-[12px]" aria-hidden="true">campaign</span>
          Sponsored{ad.creative.brandName ? ` · ${ad.creative.brandName}` : ''}
        </p>
        {#if ad.creative.title}
          <p class="truncate text-xs font-semibold text-text-main">{ad.creative.title}</p>
        {/if}
        {#if ad.creative.body}
          <p class="line-clamp-2 text-[11px] text-text-muted">{ad.creative.body}</p>
        {/if}
      </div>
      {#if ad.creative.cta && ad.clickUrl}
        <a
          href={ad.clickUrl}
          target="_blank"
          rel="noreferrer sponsored"
          class="shrink-0 self-center rounded-lg border border-border px-2.5 py-1 text-[11px] font-medium text-text-main hover:bg-surface-3"
        >
          {ad.creative.cta}
        </a>
      {/if}
    </div>
  </div>
{/if}
