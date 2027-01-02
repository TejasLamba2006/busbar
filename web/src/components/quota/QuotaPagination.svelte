<script lang="ts">
  import {
    ACCOUNT_PAGE_SIZE_MAX,
    ACCOUNT_PAGE_SIZE_OPTIONS,
    getConnectionsPaginationSummary,
    type Pagination,
  } from './types'

  interface Props {
    pagination: Pagination
    pageSize: number
    disabled: boolean
    onPage: (page: number) => void
    onPageSize: (size: number) => void
  }
  let { pagination, pageSize, disabled, onPage, onPageSize }: Props = $props()

  let custom = $derived(String(pageSize))
  const isCustom = $derived(!ACCOUNT_PAGE_SIZE_OPTIONS.includes(pageSize))
  const first = $derived(pagination.page <= 1 || disabled)
  const last = $derived(pagination.page >= pagination.totalPages || disabled)

  function commit() {
    const parsed = Number.parseInt(custom, 10)
    if (!Number.isFinite(parsed)) {
      custom = String(pageSize)
      return
    }
    const next = Math.min(ACCOUNT_PAGE_SIZE_MAX, Math.max(1, parsed))
    custom = String(next)
    if (next !== pageSize) onPageSize(next)
  }

  const button =
    'flex h-10 min-w-10 sm:h-8 sm:min-w-8 items-center justify-center rounded-lg border border-border-subtle px-2 text-xs text-text-main transition-colors hover:bg-surface-3 disabled:cursor-not-allowed disabled:opacity-40'
  const field = 'h-10 sm:h-8 rounded-lg border border-field bg-surface px-2 text-xs text-text-main'
</script>

<div class="flex flex-wrap items-center justify-between gap-2">
  <span class="text-xs text-text-muted">{getConnectionsPaginationSummary(pagination)}</span>
  <div class="flex flex-wrap items-center gap-2">
    <select
      value={isCustom ? 'custom' : String(pageSize)}
      onchange={(e) => {
        const next = Number.parseInt(e.currentTarget.value, 10)
        if (Number.isFinite(next)) onPageSize(next)
      }}
      class={field}
      aria-label="Accounts per page"
    >
      {#each ACCOUNT_PAGE_SIZE_OPTIONS as option (option)}
        <option value={String(option)}>{option} / page</option>
      {/each}
      <option value="custom">Custom</option>
    </select>
    <input
      type="number"
      min="1"
      max={String(ACCOUNT_PAGE_SIZE_MAX)}
      inputmode="numeric"
      value={custom}
      oninput={(e) => (custom = e.currentTarget.value)}
      onblur={commit}
      onkeydown={(e) => e.key === 'Enter' && commit()}
      class="{field} w-20"
      aria-label="Custom accounts per page"
    />
    <span class="text-xs text-text-muted">Page {pagination.page} / {pagination.totalPages}</span>
  </div>
  <div class="flex items-center gap-1.5">
    <button type="button" class={button} disabled={first} onclick={() => onPage(1)}>First page</button>
    <button type="button" class={button} disabled={first} aria-label="Previous accounts page" onclick={() => onPage(Math.max(1, pagination.page - 1))}>
      <span class="material-symbols-outlined text-[16px]" aria-hidden="true">chevron_left</span>
    </button>
    <button type="button" class={button} disabled={last} aria-label="Next accounts page" onclick={() => onPage(Math.min(pagination.totalPages, pagination.page + 1))}>
      <span class="material-symbols-outlined text-[16px]" aria-hidden="true">chevron_right</span>
    </button>
    <button type="button" class={button} disabled={last} onclick={() => onPage(pagination.totalPages)}>Last page</button>
  </div>
</div>
