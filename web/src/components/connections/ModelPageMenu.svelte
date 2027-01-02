<script lang="ts">
  // Everything the model list can do that does not belong to one row. The counts
  // are of shown rows: a search or filter narrows what these act on.
  import Menu from '../../lib/ui/Menu.svelte'
  import MenuItem from '../../lib/ui/MenuItem.svelte'
  import type { SortMode } from './modelListFilter'
  import { formatThinkingOptionLabel } from './providerThinking'

  interface Props {
    providerId: string
    phone: boolean
    busy: boolean
    filtered: boolean
    shownOn: number
    shownOff: number
    shownImported: number
    testable: number
    canImport: boolean
    importDisabled: boolean
    canImportFree: boolean
    canSync: boolean
    syncing: boolean
    plain: boolean
    sorts: Array<[SortMode, string]>
    sort: SortMode
    thinkingLevels: string[] | null
    thinkingLevel: string
    onTestAll: () => void
    onSort: (sort: SortMode) => void
    onThinking: (level: string) => void
    onSelectModels: () => void
    onImport: (freeOnly: boolean) => void
    onSync: () => void
    onPrices: () => void
    onTurnOffFailed: () => void
    onTurnOn: () => void
    onTurnOff: () => void
    onRemoveImported: () => void
  }
  let {
    providerId,
    phone,
    busy,
    filtered,
    shownOn,
    shownOff,
    shownImported,
    testable,
    canImport,
    importDisabled,
    canImportFree,
    canSync,
    syncing,
    plain,
    sorts,
    sort,
    thinkingLevels,
    thinkingLevel,
    onTestAll,
    onSort,
    onThinking,
    onSelectModels,
    onImport,
    onSync,
    onPrices,
    onTurnOffFailed,
    onTurnOn,
    onTurnOff,
    onRemoveImported,
  }: Props = $props()

  let scope = $derived(filtered ? 'shown' : 'all')
  let importLabel = $derived(
    providerId === 'qoder' || providerId === 'qoder-cn' || providerId === 'qoder-team'
      ? 'Fetch Qoder models'
      : providerId === 'workbuddy' ? 'Refresh WorkBuddy models' : 'Import from /models',
  )
</script>

<div class="[&>div>button]:size-10! sm:[&>div>button]:size-8!">
  <Menu label="Model actions" triggerIcon="more_horiz" hideLabel iconOnly>
    <!-- The phone list is long and the menu panel does not scroll itself. -->
    <div class="max-h-[70vh] overflow-y-auto">
    {#if phone}
      <MenuItem label="Test all" icon="science" disabled={testable === 0} onSelect={onTestAll} />
      {#if !plain}
        <MenuItem label="Select models" icon="check" onSelect={onSelectModels} />
        {#each sorts as [mode, label] (mode)}
          <MenuItem label="Order: {label}" checkbox pressed={sort === mode} onSelect={() => onSort(mode)} />
        {/each}
      {/if}
      {#each thinkingLevels ?? [] as level (level)}
        <MenuItem label="Thinking: {formatThinkingOptionLabel(level)}" checkbox pressed={thinkingLevel === level} onSelect={() => onThinking(level)} />
      {/each}
    {/if}
    {#if canImport}
      <MenuItem label={importLabel} icon="download" disabled={importDisabled} onSelect={() => onImport(false)} />
    {/if}
    {#if canImportFree}
      <MenuItem label="Import free models only" icon="savings" disabled={importDisabled} onSelect={() => onImport(true)} />
    {/if}
    {#if canSync}
      <MenuItem label="Sync models" icon="sync" disabled={syncing} onSelect={onSync} />
    {/if}
    <MenuItem label="Edit prices" icon="payments" onSelect={onPrices} />
    <div role="separator" class="my-1 border-t border-border-subtle"></div>
    {#if shownOn > 0}
      <MenuItem label="Turn off failed models" icon="heart_broken" disabled={busy} onSelect={onTurnOffFailed} />
    {/if}
    {#if shownImported > 0}
      <MenuItem label="Remove imported models" icon="delete_sweep" danger disabled={busy} onSelect={onRemoveImported} />
    {/if}
    {#if shownOff > 0}
      <MenuItem label="Turn on {scope} models" icon="check" onSelect={onTurnOn} />
    {/if}
    {#if shownOn > 0}
      <MenuItem label="Turn off {scope} models" icon="block" onSelect={onTurnOff} />
    {/if}
    </div>
  </Menu>
</div>
