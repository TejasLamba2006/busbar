<script lang="ts">
  // What the provider says a free or promo account gets. Live usage is the
  // quota page's job, so this only links there.
  import { api } from '../../api/client'
  import { formatDay, tierLabel } from '../../lib/providerTier'
  import type { ProviderCatalogItem } from '../../lib/providers'

  let { item, connected }: { item: ProviderCatalogItem; connected: boolean } = $props()

  const label = $derived(tierLabel(item))
  const stated = $derived(item.freeLimits)
  const promo = $derived(item.tier === 'promo' ? item.promo : undefined)
  const rows = $derived([
    ...(promo
      ? promo.endsAt
        ? [{ label: 'Promo ends', value: formatDay(promo.endsAt), applies: promo.note }]
        : promo.note
          ? [{ label: 'Promo', value: promo.note, applies: undefined }]
          : []
      : []),
    ...(stated?.limits ?? []),
  ])

  let hasQuota = $state(false)
  $effect(() => {
    hasQuota = false
    if (!connected || !label) return
    const id = item.id
    const controller = new AbortController()
    api
      .getProvidersClientPage(new URLSearchParams({ provider: id, pageSize: '1' }).toString(), controller.signal)
      .then((page) => (hasQuota = page.providerOptions?.includes(id) ?? false))
      .catch(() => {})
    return () => controller.abort()
  })
</script>

{#if label}
  <section aria-labelledby="free-limits" class="w-full border border-border-subtle bg-surface p-4">
    <h3 id="free-limits" class="text-sm font-semibold text-text-main">{label.name} limits</h3>
    {#if rows.length > 0}
      <dl class="mt-3 divide-y divide-border-subtle border-t border-border-subtle">
        {#each rows as row (row.label + (row.applies ?? ''))}
          <div class="grid gap-x-6 gap-y-0.5 py-2 text-sm sm:grid-cols-[14rem_minmax(0,1fr)]">
            <dt class="text-text-muted">{row.label}</dt>
            <dd class="min-w-0 break-words font-medium tabular-nums text-text-main">
              {row.value}
              {#if row.applies}<span class="block text-xs font-normal text-text-muted">{row.applies}</span>{/if}
            </dd>
          </div>
        {/each}
      </dl>
    {/if}
    {#if !stated}
      <p class="mt-3 text-sm text-text-muted">Limits not checked yet.</p>
    {:else if stated.limits.length === 0}
      <p class="mt-3 text-sm text-text-muted">
        {stated.source ? 'This provider does not publish its limits.' : 'No published limits found.'}
      </p>
    {/if}
    {#if stated?.source || hasQuota}
      <p class="mt-3 flex flex-wrap gap-x-4 gap-y-1 text-xs text-text-muted">
        {#if stated?.checked}<span>Checked {formatDay(stated.checked)}</span>{/if}
        {#if stated?.source}
          <a href={stated.source} target="_blank" rel="noopener noreferrer" class="text-primary underline">See the source</a>
        {/if}
        {#if hasQuota}<a href="/dashboard/quota" class="text-primary underline">See what your accounts have left</a>{/if}
      </p>
    {/if}
  </section>
{/if}
