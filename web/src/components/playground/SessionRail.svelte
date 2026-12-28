<script lang="ts">
  import Button from '../../lib/ui/Button.svelte'
  import { MODES, type Session } from './types'

  let {
    sessions,
    activeId,
    onselect,
    onnew,
    onrename,
    ondelete,
  }: {
    sessions: Session[]
    activeId: string
    onselect: (id: string) => void
    onnew: () => void
    onrename: (id: string, title: string) => void
    ondelete: (session: Session) => void
  } = $props()

  let renaming = $state('')
  let draft = $state('')

  function start(session: Session) {
    renaming = session.id
    draft = session.title
  }

  function commit() {
    if (renaming && draft.trim()) onrename(renaming, draft.trim())
    renaming = ''
  }

  function focus(node: HTMLInputElement) {
    node.focus()
    node.select()
  }
</script>

<div class="flex flex-col gap-2">
  <Button variant="secondary" size="sm" icon="add" onclick={onnew} fullWidth>New conversation</Button>
  {#if sessions.length === 0}
    <p class="text-xs text-text-subtle">Saved conversations appear here. They stay in this browser.</p>
  {/if}
  <ul class="flex max-h-[60vh] flex-col gap-1 overflow-y-auto">
    {#each sessions as session (session.id)}
      <li class="flex items-center gap-1 rounded-lg {session.id === activeId ? 'bg-surface-2' : ''}">
        {#if renaming === session.id}
          <input
            bind:value={draft}
            use:focus
            aria-label="Conversation name"
            onblur={commit}
            onkeydown={(event) => {
              if (event.key === 'Enter') commit()
              if (event.key === 'Escape') renaming = ''
            }}
            class="min-w-0 flex-1 rounded-lg border-brand-500 px-2 py-1.5 text-xs text-text-main outline-none border border-field bg-surface"
          />
        {:else}
          <button
            type="button"
            onclick={() => onselect(session.id)}
            aria-current={session.id === activeId}
            class="flex min-h-10 min-w-0 flex-1 cursor-pointer items-center gap-2 px-2 text-left text-xs text-text-main"
          >
            <span class="material-symbols-outlined text-[16px] text-text-muted" aria-hidden="true">
              {MODES.find((m) => m.mode === session.mode)?.icon}
            </span>
            <span class="truncate">{session.title}</span>
          </button>
          <button type="button" onclick={() => start(session)} aria-label="Rename {session.title}" class="inline-flex size-9 shrink-0 cursor-pointer items-center justify-center rounded-lg text-text-muted hover:text-text-main">
            <span class="material-symbols-outlined text-[16px]" aria-hidden="true">edit</span>
          </button>
          <button type="button" onclick={() => ondelete(session)} aria-label="Delete {session.title}" class="inline-flex size-9 shrink-0 cursor-pointer items-center justify-center rounded-lg text-text-muted hover:text-danger">
            <span class="material-symbols-outlined text-[16px]" aria-hidden="true">delete</span>
          </button>
        {/if}
      </li>
    {/each}
  </ul>
</div>
