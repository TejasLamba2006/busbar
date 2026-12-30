<script lang="ts">
  import { onDestroy, tick, untrack } from 'svelte'
  import { filterVoices, voiceList, type Voice, type VoiceRow } from '../../lib/voices'
  import Button from '../../lib/ui/Button.svelte'
  import Modal from '../../lib/ui/Modal.svelte'
  import Skeleton from '../Skeleton.svelte'

  let {
    open,
    model,
    selected,
    load,
    onPick,
    onClose,
  }: {
    open: boolean
    model: string
    /** The id of the voice in use. */
    selected: string
    load: () => Promise<VoiceRow[]>
    onPick: (voice: Voice) => void
    onClose: () => void
  } = $props()

  let rows = $state.raw<VoiceRow[] | null>(null)
  let loading = $state(false)
  let error = $state('')
  let search = $state('')
  let language = $state('')
  let gender = $state('')
  /** The one row that Tab reaches; the arrow keys move it. */
  let current = $state(0)
  let searchField: HTMLInputElement | undefined = $state()
  let list: HTMLUListElement | undefined = $state()

  const all = $derived(voiceList(rows ?? [], model))
  const genders = $derived([...new Set(all.voices.map((voice) => voice.gender).filter(Boolean))].sort())
  // A filter chosen for one model may not exist for the next.
  const filter = $derived({
    search,
    language: all.languages.some((l) => l.code === language) ? language : '',
    gender: genders.includes(gender) ? gender : '',
  })
  const shown = $derived(filterVoices(all.voices, filter))
  const tabRow = $derived(Math.min(current, shown.length - 1))

  let audio: HTMLAudioElement | undefined
  let playing = $state('')
  let previewError = $state('')

  async function read() {
    if (loading) return
    loading = true
    error = ''
    try {
      rows = await load()
    } catch (err) {
      error = err instanceof Error ? err.message : String(err)
    } finally {
      loading = false
    }
  }

  $effect(() => {
    if (!open) return
    current = 0
    // Untracked: a failed read must wait for "Try again", not start over by itself.
    untrack(() => {
      if (rows === null) void read()
    })
    return stop
  })
  onDestroy(stop)

  // The field appears with the list. On a phone the focus would open the keyboard over it.
  $effect(() => {
    if (!searchField || !matchMedia('(pointer: fine)').matches) return
    const field = searchField
    // After the dialog has noted which button to give the focus back to.
    void tick().then(() => field.focus())
  })

  function stop() {
    audio?.pause()
    audio = undefined
    playing = ''
  }

  function preview(voice: Voice) {
    const again = playing === voice.id
    stop()
    previewError = ''
    if (again) return
    const player = new Audio(voice.previewUrl)
    audio = player
    playing = voice.id
    const failed = () => {
      if (audio !== player) return
      stop()
      previewError = voice.id
    }
    player.onended = () => audio === player && stop()
    player.onerror = failed
    player.play().catch(failed)
  }

  function focusRow(index: number) {
    current = Math.max(0, Math.min(index, shown.length - 1))
    list?.children[current]?.querySelector('button')?.focus()
  }

  function onListKey(event: KeyboardEvent) {
    const to = { ArrowDown: tabRow + 1, ArrowUp: tabRow - 1, Home: 0, End: shown.length - 1 }[event.key]
    if (to === undefined) return
    event.preventDefault()
    if (to < 0) searchField?.focus()
    else focusRow(to)
  }

  const label = (text: string) => text.charAt(0).toUpperCase() + text.slice(1)
</script>

<Modal isOpen={open} {onClose} title="Choose a voice" size="xl">
  <div class="min-h-80">
    {#if error}
      <div role="alert" class="flex flex-col items-start gap-3 text-sm text-text-main">
        <p class="break-words">The voices could not be loaded: {error}</p>
        <p class="text-text-muted">You can close this and type a voice id instead.</p>
        <Button size="sm" variant="outline" onclick={read}>Try again</Button>
      </div>
    {:else if rows === null}
      <Skeleton variant="table" rows={5} />
    {:else if all.voices.length === 0}
      <p class="text-sm text-text-muted">The provider returned no voices for this account and model.</p>
    {:else}
      <div class="sticky -top-6 z-10 -mx-6 -mt-6 flex flex-col gap-2 border-b border-border-subtle bg-surface px-6 pb-3 pt-4">
        <input
          bind:this={searchField}
          type="search"
          bind:value={search}
          aria-label="Search voices"
          placeholder="Search by name or id"
          class="field-control"
          oninput={() => (current = 0)}
          onkeydown={(event) => {
            if (event.key !== 'ArrowDown') return
            event.preventDefault()
            focusRow(0)
          }}
        />
        {#if all.languages.length > 1 || genders.length > 1}
          <div class="flex gap-2">
            {#if all.languages.length > 1}
              <select bind:value={language} onchange={() => (current = 0)} aria-label="Language" class="field-control min-w-0 flex-1">
                <option value="">Any language</option>
                {#each all.languages as item (item.code)}<option value={item.code}>{item.name}</option>{/each}
              </select>
            {/if}
            {#if genders.length > 1}
              <select bind:value={gender} onchange={() => (current = 0)} aria-label="Gender" class="field-control min-w-0 flex-1">
                <option value="">Any gender</option>
                {#each genders as item (item)}<option value={item}>{label(item)}</option>{/each}
              </select>
            {/if}
          </div>
        {/if}
        <p class="text-xs text-text-muted" role="status">{shown.length} of {all.voices.length} voices</p>
      </div>

      {#if shown.length === 0}
        <p class="py-6 text-sm text-text-muted">No voice matches. Change the search or the filters.</p>
      {:else}
        <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
        <ul bind:this={list} onkeydown={onListKey} class="-mx-3 pt-2">
          {#each shown as voice, index (voice.id)}
            <!-- Rows off the screen cost no layout or paint, which keeps 600 of them quick. -->
            <li
              class="flex items-center gap-2 rounded-control px-3 [contain-intrinsic-size:auto_3.5rem] [content-visibility:auto] hover:bg-surface-2 {voice.id === selected ? 'bg-surface-2' : ''}"
              onfocusin={() => (current = index)}
            >
              <button
                type="button"
                tabindex={index === tabRow ? 0 : -1}
                aria-current={voice.id === selected ? 'true' : undefined}
                onclick={() => onPick(voice)}
                class="min-h-14 min-w-0 flex-1 cursor-pointer py-2 text-left"
              >
                <span class="flex min-w-0 items-baseline gap-2">
                  <span class="truncate text-sm font-medium text-text-main" title={voice.name}>{voice.name}</span>
                  {#if voice.id !== voice.name}
                    <span class="min-w-0 truncate font-mono text-2xs text-text-muted" title={voice.id}>{voice.id}</span>
                  {/if}
                  {#if voice.id === selected}
                    <span class="shrink-0 text-2xs font-semibold text-success">In use</span>
                  {/if}
                </span>
                {#if voice.gender || voice.about}
                  <span class="line-clamp-2 text-xs text-text-muted" title={voice.about}
                    >{[label(voice.gender), voice.about].filter(Boolean).join('. ')}</span
                  >
                {/if}
                {#if previewError === voice.id}
                  <span role="alert" class="block text-xs text-danger">This preview could not be played.</span>
                {/if}
              </button>
              {#if voice.previewUrl}
                <button
                  type="button"
                  tabindex={index === tabRow ? 0 : -1}
                  aria-label="{playing === voice.id ? 'Stop' : 'Preview'} {voice.name}"
                  onclick={() => preview(voice)}
                  class="inline-flex size-10 shrink-0 cursor-pointer items-center justify-center rounded-control border border-border text-text-main hover:border-text-subtle sm:size-8"
                >
                  <span class="material-symbols-outlined text-[18px]" aria-hidden="true">{playing === voice.id ? 'stop' : 'play_arrow'}</span>
                </button>
              {/if}
            </li>
          {/each}
        </ul>
      {/if}
    {/if}
  </div>
</Modal>
