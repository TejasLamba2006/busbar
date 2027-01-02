<script lang="ts">
  import Button from '../../lib/ui/Button.svelte'
  import Menu from '../../lib/ui/Menu.svelte'
  import MenuItem from '../../lib/ui/MenuItem.svelte'
  import Modal from '../../lib/ui/Modal.svelte'

  interface Props {
    searchQuery: string
    isReconciling: boolean
    onCreateClick: () => void
    onReconcile: () => void
  }

  let { searchQuery = $bindable(), isReconciling, onCreateClick, onReconcile }: Props = $props()
  let showGuide = $state(false)
</script>

<div class="flex min-w-0 flex-wrap items-center gap-2">
  <div class="relative w-full min-w-0 sm:w-auto sm:flex-1">
    <span class="material-symbols-outlined text-[18px] pointer-events-none absolute left-3 top-1/2 -translate-y-1/2 text-text-muted" aria-hidden="true">search</span>
    <input
      type="text"
      bind:value={searchQuery}
      placeholder="Search combos"
      aria-label="Search combos"
      class="h-10 w-full rounded-control border border-field bg-surface pl-9 pr-10 text-[16px] text-text-main placeholder-text-muted/70 sm:h-9 sm:text-sm"
    />
    {#if searchQuery}
      <button
        type="button"
        onclick={() => (searchQuery = '')}
        aria-label="Clear search"
        class="absolute right-0 top-1/2 inline-flex size-10 -translate-y-1/2 items-center justify-center rounded-control text-text-muted hover:text-text-main sm:size-9"
      >
        <span class="material-symbols-outlined text-[18px]" aria-hidden="true">close</span>
      </button>
    {/if}
  </div>
  <Button icon="add" class="flex-1 sm:flex-none" onclick={onCreateClick}>Create combo</Button>
  <div class="max-sm:[&>div>button]:size-10">
    <Menu label="Combo page actions" triggerIcon="more_horiz" iconOnly hideLabel>
      <MenuItem icon="refresh" label="Update smart rules now" disabled={isReconciling} onSelect={onReconcile} />
      <MenuItem icon="info" label="Routing strategy guide" onSelect={() => (showGuide = true)} />
    </Menu>
  </div>
</div>

<Modal isOpen={showGuide} onClose={() => (showGuide = false)} title="Routing strategy guide">
  <ul class="grid gap-2 text-sm text-text-muted">
    <li><strong class="text-text-main">Fallback</strong> tries models in order and moves on after a failure.</li>
    <li><strong class="text-text-main">Round Robin</strong> rotates models across requests to spread load.</li>
    <li><strong class="text-text-main">Fusion</strong> queries models in parallel. The judge combines their answers, so each request bills the models and the judge.</li>
  </ul>
</Modal>
