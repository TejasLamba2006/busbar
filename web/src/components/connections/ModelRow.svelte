<script lang="ts">
  import Menu from '../../lib/ui/Menu.svelte'
  import MenuItem from '../../lib/ui/MenuItem.svelte'
  import Toggle from '../../lib/ui/Toggle.svelte'
  import DeprecatedBadge from '../../lib/ui/DeprecatedBadge.svelte'
  import type { ModelTestStatus } from './modelCheckAll'
  import type { ModelTableRow } from './modelRows'

  interface Props {
    row: ModelTableRow
    provider: string
    fullId: string
    level: string | null
    status?: ModelTestStatus
    error?: string | null
    latency?: number
    off: boolean
    selected: boolean
    /** Timestamp of a newer real failure that contradicts a passed test. */
    staleAt: string | null
    activeSession: boolean
    copied: boolean
    showContext: boolean
    showPrice: boolean
    dense: boolean
    /** 1 to 3 models: no checkbox, no head. */
    plain: boolean
    phone: boolean
    selecting: boolean
    onSelect: (id: string) => void
    onStartSelecting: (id: string) => void
    onCopy: (id: string) => void
    onTest: (row: ModelTableRow) => void
    onToggle: (id: string, on: boolean) => void
    onCaps: (id: string) => void
    onEdit: (row: ModelTableRow) => void
    onDelete: (row: ModelTableRow) => void
  }
  let {
    row,
    provider,
    fullId,
    level,
    status,
    error,
    latency,
    off,
    selected,
    staleAt,
    activeSession,
    copied,
    showContext,
    showPrice,
    dense,
    plain,
    phone,
    selecting,
    onSelect,
    onStartSelecting,
    onCopy,
    onTest,
    onToggle,
    onCaps,
    onEdit,
    onDelete,
  }: Props = $props()

  let testing = $derived(status === 'testing')
  let testLabel = $derived(row.media ? 'Try' : 'Test')
  let verdict = $derived(
    testing
      ? 'Testing'
      : status === 'ok'
        ? latency === undefined
          ? 'Passed'
          : latency >= 1000
            ? `${(latency / 1000).toFixed(1)} s`
            : `${latency} ms`
        : status === 'error'
          ? 'Failed'
          : status === 'blocked'
            ? 'Blocked'
            : 'Not tested',
  )
  let tone = $derived(
    staleAt !== null || status === 'blocked'
      ? 'text-amber-600 dark:text-amber-400'
      : status === 'error'
        ? 'text-red-600 dark:text-red-400'
        : status === 'ok'
          ? 'text-emerald-700 dark:text-emerald-400'
          : 'text-text-muted',
  )
  let meta = $derived(
    [
      showContext && row.context,
      showPrice && row.price,
      row.canUse,
      status && (status === 'ok' ? `passed in ${verdict}` : verdict),
      off && 'off',
    ]
      .filter(Boolean)
      .join(', '),
  )

  const iconButton =
    'shrink-0 cursor-pointer items-center justify-center rounded text-text-muted hover:bg-surface-2 hover:text-text-main focus-visible:outline-2 focus-visible:outline-brand-500 disabled:cursor-not-allowed disabled:opacity-50 size-10 md:size-7'
</script>

<tr
  data-model={row.id}
  data-status={status ?? ''}
  class="border-t border-border-subtle align-middle {selected ? 'bg-brand-500/10' : 'hover:bg-surface-2/60'} {dense ? 'md:h-8' : 'md:h-10'}"
>
  {#if !plain && (!phone || selecting)}
    <td class="w-10 pl-2 md:w-8">
      <label class="flex size-10 items-center justify-center md:size-7">
        <input
          type="checkbox"
          checked={selected}
          onchange={() => onSelect(row.id)}
          class="size-3.5 cursor-pointer accent-brand-500"
          aria-label="Select {row.id}"
        />
      </label>
    </td>
  {/if}
  <td class="min-w-0 py-1 pl-2 pr-1 md:py-0.5">
    <div class="flex min-w-0 flex-wrap items-center gap-1 md:flex-nowrap">
      <code
        class="min-w-0 break-all font-mono text-xs md:truncate md:break-normal {off ? 'text-text-muted' : 'text-text-main'}"
        title={fullId}
      >{row.id}{level ? `(${level})` : ''}</code>
      <button type="button" class="{iconButton} hidden md:inline-flex" aria-label="Copy {fullId}" title="Copy {fullId}" onclick={() => onCopy(row.id)}>
        <span class="material-symbols-outlined text-[16px]" aria-hidden="true">{copied ? 'check' : 'content_copy'}</span>
      </button>
      {#if activeSession}
        <span class="shrink-0 rounded border border-emerald-500/30 bg-emerald-500/15 px-1.5 text-2xs font-semibold text-emerald-700 dark:text-emerald-400">Active session</span>
      {/if}
      <DeprecatedBadge {provider} model={row.id} />
      {#if staleAt !== null}
        <span
          data-testid="latest-request-failed"
          class="shrink-0 rounded border border-amber-500/30 bg-amber-500/15 px-1.5 text-2xs font-semibold text-amber-700 dark:text-amber-400"
          title="Latest real request failed at {staleAt}: the passed test is stale. Test again to check."
        >Last failed, probe stale</span>
      {/if}
    </div>
    <p class="text-2xs text-text-muted md:hidden">{meta}</p>
    {#if error}
      <p class="break-words text-2xs font-medium {status === 'blocked' ? 'text-amber-600 dark:text-amber-400' : 'text-red-600 dark:text-red-400'}">{error}</p>
    {/if}
  </td>
  <td class="hidden w-44 truncate px-2 min-[1400px]:table-cell" title={row.name}>{row.name ?? ''}</td>
  {#if showContext}
    <td class="hidden w-20 px-2 text-right font-mono lg:table-cell">{row.context}</td>
  {/if}
  {#if showPrice}
    <td class="hidden w-28 truncate px-2 text-right font-mono xl:table-cell" title={row.price}>{row.price}</td>
  {/if}
  <td class="hidden w-40 truncate px-2 text-text-muted xl:table-cell" title={row.canUse}>{row.canUse}</td>
  <td class="hidden w-24 truncate px-2 md:table-cell {tone}">{verdict}</td>
  <td class="pr-2 md:w-36 {phone && selecting ? 'w-14' : 'w-32'}">
    <div class="flex items-center justify-end gap-1">
      {#if phone && !selecting}
        <button type="button" class="{iconButton} inline-flex" aria-label="Copy {fullId}" onclick={() => onCopy(row.id)}>
          <span class="material-symbols-outlined text-[18px]" aria-hidden="true">{copied ? 'check' : 'content_copy'}</span>
        </button>
      {/if}
      {#if !phone}
        {#if row.media}
          <button type="button" class="{iconButton} inline-flex gap-1 text-xs md:w-auto md:px-1.5" disabled={testing} aria-label="Try {row.id}" onclick={() => onTest(row)}>
            <span class="material-symbols-outlined text-[16px] {testing ? 'animate-spin' : ''}" aria-hidden="true">{testing ? 'progress_activity' : 'play_arrow'}</span>
            Try
          </button>
        {:else}
          <button type="button" class="{iconButton} inline-flex" disabled={testing} aria-label="Test {row.id}" title={error || 'Test'} onclick={() => onTest(row)}>
            <span class="material-symbols-outlined text-[16px] {testing ? 'animate-spin' : ''}" aria-hidden="true">{testing ? 'progress_activity' : 'science'}</span>
          </button>
        {/if}
      {/if}
      <div class="[&>div>button]:size-10! md:[&>div>button]:size-7! {phone && selecting ? 'hidden' : ''}">
        <Menu label="Actions for {row.id}" triggerIcon="more_horiz" hideLabel iconOnly compact>
          {#if phone}
            <MenuItem label="Copy {fullId}" icon="content_copy" onSelect={() => onCopy(row.id)} />
            <MenuItem label={testLabel} icon="science" disabled={testing} onSelect={() => onTest(row)} />
            {#if !plain}
              <MenuItem label="Select models" icon="check" onSelect={() => onStartSelecting(row.id)} />
            {/if}
          {/if}
          <MenuItem label="Edit capabilities" icon="tune" onSelect={() => onCaps(row.id)} />
          {#if row.source === 'custom'}
            <MenuItem label="Edit model" icon="edit" note="custom" onSelect={() => onEdit(row)} />
          {/if}
          {#if row.source !== 'registry'}
            <MenuItem label="Delete model" icon="delete" danger onSelect={() => onDelete(row)} />
          {/if}
        </Menu>
      </div>
      <!-- The switch is 16px tall; its tap area is stretched to 40px. -->
      <div class="flex [&>button]:after:inset-y-[-12px]!">
        <Toggle size="sm" checked={!off} label="Use {row.id}" title={off ? 'Off: hidden from /v1/models and the pickers' : 'On'} onChange={(on) => onToggle(row.id, on)} />
      </div>
    </div>
  </td>
</tr>
