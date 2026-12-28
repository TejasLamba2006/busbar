<script lang="ts">
  // Pagination for a paged list: the page label on the left, the prev/next
  // pair on the right. Both lists on the jailbreak page used to carry this
  // markup twice, so a change to the button treatment had to be made twice.
  interface Props {
    page: number
    pageCount: number
    total: number
    noun?: string
    onPage: (page: number) => void
  }
  let { page, pageCount, total, noun = 'preset', onPage }: Props = $props()
</script>

<div class="flex flex-wrap items-center justify-between gap-2 pt-2 border-t border-border-subtle">
  <span class="text-2xs text-text-subtle">
    Page {page} of {pageCount}, {total} {noun}{total === 1 ? '' : 's'}
  </span>
  <div class="flex items-center gap-2">
    <button
      type="button"
      onclick={() => onPage(Math.max(1, page - 1))}
      disabled={page <= 1}
      aria-label="Previous page"
      class="flex size-10 items-center justify-center rounded-control border border-border text-text-main transition-colors hover:bg-surface-2 disabled:cursor-not-allowed disabled:opacity-50 sm:size-8"
    >
      <span class="material-symbols-outlined text-[16px]" aria-hidden="true">chevron_left</span>
    </button>
    <button
      type="button"
      onclick={() => onPage(Math.min(pageCount, page + 1))}
      disabled={page >= pageCount}
      aria-label="Next page"
      class="flex size-10 items-center justify-center rounded-control border border-border text-text-main transition-colors hover:bg-surface-2 disabled:cursor-not-allowed disabled:opacity-50 sm:size-8"
    >
      <span class="material-symbols-outlined text-[16px]" aria-hidden="true">chevron_right</span>
    </button>
  </div>
</div>
