<script lang="ts">
  interface Props {
    hasRiskNotice: boolean
    providerNoticeText?: string
    providerNoticeApiKeyUrl?: string
  }

  let { hasRiskNotice, providerNoticeText, providerNoticeApiKeyUrl }: Props = $props()
</script>

{#if hasRiskNotice}
  <div class="flex items-center gap-2 px-3 py-2 rounded-lg bg-yellow-500/10 border border-yellow-500/30">
    <span class="material-symbols-outlined text-[16px] text-yellow-500 mt-0.5 shrink-0">warning</span>
    <p class="text-xs text-text-main leading-relaxed">
      This provider signs in with a subscription that is not licensed for use through a gateway. The account can be restricted or banned, so use it at your own risk.
    </p>
  </div>
{/if}

{#if providerNoticeText}
  <div class="flex flex-col gap-2 rounded-lg border border-blue-500/30 bg-blue-500/10 px-3 py-2 sm:flex-row sm:items-center">
    <span class="material-symbols-outlined text-[16px] text-blue-500 shrink-0">info</span>
    <p class="min-w-0 flex-1 text-xs leading-relaxed text-text-main">{providerNoticeText}</p>
    {#if providerNoticeApiKeyUrl}
      <a
        href={providerNoticeApiKeyUrl}
        target="_blank"
        rel="noopener noreferrer"
        class="inline-flex justify-center rounded-control border border-border bg-surface px-2 py-1 text-xs font-medium text-text-main transition-colors hover:border-text-subtle"
      >
        Get API Key
      </a>
    {/if}
  </div>
{/if}
