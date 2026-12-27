<script lang="ts">
  import Button from '../../lib/ui/Button.svelte'
  import { MAX_FILE_BYTES, MAX_FILES } from './api'
  import { MODES, type Attachment, type Mode, type Settings } from './types'

  let {
    mode,
    text = $bindable(''),
    attachments = $bindable([]),
    settings,
    busy,
    ready,
    error = '',
    onsend,
    onstop,
  }: {
    mode: Mode
    text?: string
    attachments?: Attachment[]
    settings: Settings
    busy: boolean
    /** A model is chosen. */
    ready: boolean
    error?: string
    onsend: () => void
    onstop: () => void
  } = $props()

  const info = $derived(MODES.find((m) => m.mode === mode)!)
  const canSend = $derived(ready && (mode === 'stt' ? attachments.length === 1 : !!text.trim() || (mode === 'chat' && attachments.length > 0)))
  let problem = $state('')

  const field = 'w-full rounded-[10px] border border-border-subtle bg-surface-2 px-3 py-1.5 text-xs text-text-main outline-none focus:border-brand-500'

  function pick(event: Event) {
    const input = event.currentTarget as HTMLInputElement
    const picked = [...(input.files ?? [])].map((file) => ({ name: file.name, type: file.type, size: file.size, file }))
    input.value = ''
    const next = mode === 'stt' ? picked.slice(0, 1) : [...attachments, ...picked]
    if (next.length > MAX_FILES) problem = `Attach at most ${MAX_FILES} files.`
    else if (next.some((a) => a.size > MAX_FILE_BYTES)) problem = 'Each file must be 20 MB or smaller.'
    else if (mode === 'chat' && next.some((a) => !/^(image\/|text\/|application\/(json|xml|x-yaml))/.test(a.type) && !/\.(md|txt|csv|json|ya?ml|toml|log|rs|ts|js|py)$/i.test(a.name)))
      problem = 'Chat takes images and text files.'
    else {
      problem = ''
      attachments = next
    }
  }

  function onkeydown(event: KeyboardEvent) {
    if (event.key === 'Enter' && !event.shiftKey && !event.isComposing) {
      event.preventDefault()
      if (canSend && !busy) onsend()
    }
  }
</script>

<div class="flex flex-col gap-2">
  {#if mode === 'chat'}
    <details class="rounded-[10px] border border-border-subtle px-3 py-2">
      <summary class="cursor-pointer select-none text-xs text-text-muted">Settings and tools</summary>
      <div class="mt-2 grid gap-2 sm:grid-cols-2">
        <label class="text-xs text-text-muted sm:col-span-2">System prompt<textarea bind:value={settings.system} rows="2" class={field}></textarea></label>
        <label class="text-xs text-text-muted">Temperature<input bind:value={settings.temperature} inputmode="decimal" placeholder="Model default" class={field} /></label>
        <label class="text-xs text-text-muted">Max tokens<input bind:value={settings.maxTokens} inputmode="numeric" placeholder="Model default" class={field} /></label>
        <label class="text-xs text-text-muted sm:col-span-2">Tools (JSON array of function tools)<textarea bind:value={settings.tools} rows="4" spellcheck="false" class="{field} font-code"></textarea></label>
      </div>
    </details>
  {:else if mode === 'image'}
    <label class="max-w-xs text-xs text-text-muted">Size<input bind:value={settings.size} placeholder="Provider default, e.g. 1024x1024" class={field} /></label>
  {:else if mode === 'tts'}
    <label class="max-w-xs text-xs text-text-muted">Voice<input bind:value={settings.voice} class={field} /></label>
  {:else if mode === 'stt'}
    <label class="max-w-xs text-xs text-text-muted">Language<input bind:value={settings.language} placeholder="Detect, or e.g. en" class={field} /></label>
  {/if}

  {#if attachments.length}
    <ul class="flex flex-wrap gap-2">
      {#each attachments as attachment, i (attachment)}
        <li class="flex items-center gap-1 rounded-full border border-border-subtle bg-surface-2 py-1 pl-3 pr-1 text-xs text-text-main">
          <span class="max-w-48 truncate">{attachment.name}</span>
          <button type="button" aria-label="Remove {attachment.name}" onclick={() => (attachments = attachments.filter((_, j) => j !== i))} class="inline-flex size-7 cursor-pointer items-center justify-center text-text-muted hover:text-danger">
            <span class="material-symbols-outlined text-[16px]" aria-hidden="true">close</span>
          </button>
        </li>
      {/each}
    </ul>
  {/if}

  {#if mode !== 'stt'}
    <textarea bind:value={text} {onkeydown} rows="3" aria-label="Prompt" placeholder={info.hint} class="w-full resize-y rounded-[10px] border border-border-subtle bg-surface-2 px-3 py-2 text-sm text-text-main outline-none placeholder:text-text-subtle focus:border-brand-500"></textarea>
  {:else}
    <p class="text-xs text-text-subtle">{info.hint}</p>
  {/if}

  <div class="flex flex-wrap items-center gap-2">
    {#if busy}
      <Button variant="danger" size="sm" icon="stop" onclick={onstop}>Stop</Button>
    {:else}
      <Button size="sm" icon="send" onclick={onsend} disabled={!canSend}>{mode === 'stt' ? 'Transcribe' : mode === 'chat' ? 'Send' : 'Generate'}</Button>
    {/if}
    {#if mode === 'chat' || mode === 'stt'}
      <label class="inline-flex h-10 cursor-pointer items-center gap-1.5 rounded-[8px] px-3 text-xs font-semibold text-text-muted focus-within:outline-2 focus-within:outline-brand-500 hover:bg-surface-2 sm:h-7">
        <span class="material-symbols-outlined text-[18px]" aria-hidden="true">attach_file</span>
        {mode === 'stt' ? 'Choose audio' : 'Attach'}
        <input type="file" class="sr-only" multiple={mode === 'chat'} accept={mode === 'stt' ? 'audio/*,video/mp4,video/webm' : undefined} onchange={pick} />
      </label>
    {/if}
    {#if problem || error}
      <p class="text-xs text-danger" role="alert">{problem || error}</p>
    {/if}
  </div>
</div>
