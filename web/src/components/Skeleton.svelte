<script lang="ts">
  interface Props {
    variant: 'lines' | 'table' | 'grid' | 'stats'
    rows?: number
  }

  let { variant, rows = 3 }: Props = $props()
</script>

<div class="min-w-0 space-y-3 loading-skeleton" aria-busy="true">
  <span class="sr-only">Loading</span>
  {#if variant === 'lines'}
    {#each Array.from({ length: rows }) as _, i (i)}
      <div class="h-4 rounded-sm bg-surface-2 loading-skeleton-block" class:loading-skeleton-short={i % 3 === 2}></div>
    {/each}
  {:else if variant === 'table'}
    <div class="space-y-2" role="presentation">
      <div class="flex gap-3 border-b border-border-subtle pb-3">
        {#each Array.from({ length: 4 }) as _, i (i)}
          <div class="h-3 flex-1 rounded-sm bg-surface-2 loading-skeleton-block" class:loading-skeleton-short={i === 3}></div>
        {/each}
      </div>
      {#each Array.from({ length: rows }) as _, row (row)}
        <div class="flex min-h-12 items-center gap-3 border-b border-border-subtle py-2">
          {#each Array.from({ length: 4 }) as _, cell (cell)}
            <div class="h-4 flex-1 rounded-sm bg-surface-2 loading-skeleton-block" class:loading-skeleton-short={cell === 3}></div>
          {/each}
        </div>
      {/each}
    </div>
  {:else if variant === 'grid'}
    <div class="grid grid-cols-1 gap-px bg-border-subtle sm:grid-cols-2 lg:grid-cols-3">
      {#each Array.from({ length: rows }) as _, i (i)}
        <div class="flex min-h-28 flex-col gap-4 bg-surface p-4">
          <div class="flex items-center gap-3">
            <div class="size-9 shrink-0 rounded-sm bg-surface-2 loading-skeleton-block"></div>
            <div class="min-w-0 flex-1 space-y-2">
              <div class="h-4 w-2/3 rounded-sm bg-surface-2 loading-skeleton-block"></div>
              <div class="h-3 w-1/3 rounded-sm bg-surface-2 loading-skeleton-block"></div>
            </div>
          </div>
          <div class="h-3 w-4/5 rounded-sm bg-surface-2 loading-skeleton-block"></div>
        </div>
      {/each}
    </div>
  {:else}
    <div class="grid grid-cols-2 gap-px bg-border-subtle sm:grid-cols-4">
      {#each Array.from({ length: rows }) as _, i (i)}
        <div class="flex min-h-20 flex-col justify-between gap-3 bg-surface p-4">
          <div class="h-3 w-2/3 rounded-sm bg-surface-2 loading-skeleton-block"></div>
          <div class="h-6 w-1/2 rounded-sm bg-surface-2 loading-skeleton-block"></div>
        </div>
      {/each}
    </div>
  {/if}
</div>
