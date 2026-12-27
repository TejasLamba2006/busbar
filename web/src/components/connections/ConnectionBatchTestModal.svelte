<script lang="ts">
  import Badge from '../../lib/ui/Badge.svelte'
  import Button from '../../lib/ui/Button.svelte'
  import Modal from '../../lib/ui/Modal.svelte'
  import { testConnectionGroup, type ConnectionTestMode, type ConnectionTestRun } from './modelToolsApi'

  interface Props {
    /** The group to test; `null` keeps the dialog closed. */
    mode: ConnectionTestMode | null
    title: string
    onClose: () => void
    /** Tests write each connection's status, so the page reloads after a run. */
    onDone: () => void
  }

  let { mode, title, onClose, onDone }: Props = $props()

  let running = $state(false)
  let run = $state<ConnectionTestRun | null>(null)
  let error = $state('')

  async function start(group: ConnectionTestMode) {
    running = true
    run = null
    error = ''
    try {
      run = await testConnectionGroup(group)
      onDone()
    } catch (err) {
      error = err instanceof Error ? err.message : String(err)
    } finally {
      running = false
    }
  }

  $effect(() => {
    if (mode) void start(mode)
  })
</script>

<Modal isOpen={mode !== null} {onClose} {title} icon="science" size="lg">
  {#if running}
    <p role="status" class="flex items-center gap-2 text-sm text-text-muted">
      <span class="material-symbols-outlined animate-spin text-[18px]" aria-hidden="true">progress_activity</span>
      Testing connections one at a time…
    </p>
  {:else if error}
    <p role="alert" class="text-sm text-red-500">{error}</p>
  {:else if run}
    <p role="status" class="mb-3 text-sm text-text-main">
      {run.summary.total === 0
        ? 'No active connections in this group.'
        : `${run.summary.passed} of ${run.summary.total} passed.`}
    </p>
    <ul class="flex flex-col gap-2">
      {#each run.results as result (result.connectionId)}
        <li class="rounded-lg border border-border-subtle bg-surface-2/40 px-3 py-2 text-xs">
          <div class="flex flex-wrap items-center gap-2">
            <Badge variant={result.valid ? 'success' : 'error'} size="sm" dot>{result.valid ? 'Passed' : 'Failed'}</Badge>
            <span class="font-medium text-text-main">{result.connectionName}</span>
            <span class="text-text-muted">{result.provider}</span>
            <span class="ml-auto font-mono text-text-muted">{result.latencyMs} ms</span>
          </div>
          {#if result.error}
            <p class="mt-1 break-words {result.valid ? 'text-text-muted' : 'text-red-500'}">{result.error}</p>
          {/if}
        </li>
      {/each}
    </ul>
  {/if}
  {#snippet footer()}
    <Button variant="secondary" size="sm" onclick={onClose}>Close</Button>
    <Button size="sm" disabled={running || mode === null} onclick={() => mode && start(mode)}>Run again</Button>
  {/snippet}
</Modal>
