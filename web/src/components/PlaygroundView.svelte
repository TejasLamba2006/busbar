<script lang="ts">
  import { tick } from 'svelte'
  import { api, type APIKey } from '../api/client'
  import Button from '../lib/ui/Button.svelte'
  import ConfirmModal from '../lib/ui/ConfirmModal.svelte'
  import { generate, listModels, parseTools, plainError, pollVideo, streamChat } from './playground/api'
  import Composer from './playground/Composer.svelte'
  import MessageList from './playground/MessageList.svelte'
  import ModeTabs from './playground/ModeTabs.svelte'
  import SessionRail from './playground/SessionRail.svelte'
  import Skeleton from './Skeleton.svelte'
  import { openSessionStore, type SessionStore } from './playground/storage'
  import { BILLED, MODES, newId, newSession, titleFrom, type Attachment, type Message, type Mode, type Session } from './playground/types'

  /** `client` is a signed-in key owner: the server runs every call on that key. */
  let { client = false }: { client?: boolean } = $props()

  let sessions = $state<Session[]>([])
  /** The open conversation. It joins `sessions` with its first message. */
  let session = $state<Session>(newSession('chat'))
  let store: SessionStore | null = null
  let storageError = $state('')

  let keys = $state<APIKey[]>([])
  let keyId = $state('')
  let models = $state<string[]>([])
  let modelsError = $state('')
  let modelsLoading = $state(false)
  let showModelsSkeleton = $state(false)
  let modelsLoadTimer: ReturnType<typeof setTimeout> | undefined

  let text = $state('')
  let attachments = $state<Attachment[]>([])
  let raw = $state(false)
  let busy = $state(false)
  let error = $state('')
  let railOpen = $state(false)
  let rail: HTMLElement | undefined = $state()
  let controller: AbortController | null = null

  let confirming = $state<{ title: string; message: string; button: string; run: () => void } | null>(null)

  let modelListError = $state(false)
  let keyListError = $state(false)
  let keysLoaded = $state(false)
  let keyLoading = $state(false)
  const VIDEO_POLL_MS = 5000
  const VIDEO_POLLS = 120

  const mode = $derived(session.mode)

  $effect(() => {
    const owner = client ? 'client' : 'owner'
    void openSessionStore(owner).then(
      async (opened) => {
        store = opened
        sessions = await opened.list()
      },
      () => (storageError = 'This browser does not allow saving, so conversations end with this page.'),
    )
    return () => controller?.abort()
  })

  $effect(() => {
    if (client) return
    keyListError = false
    api.getApiKeys().then(
      (list) => {
        keys = Array.isArray(list) ? list : []
        keysLoaded = true
      },
      () => {
        keyListError = true
        keysLoaded = true
      },
    )
  })

  $effect(() => {
    const kind = mode
    const key = keyId
    const ac = new AbortController()
    modelsError = ''
    modelListError = false
    modelsLoading = true
    showModelsSkeleton = false
    clearTimeout(modelsLoadTimer)
    modelsLoadTimer = setTimeout(() => (showModelsSkeleton = true), 150)
    listModels(kind, key, ac.signal).then(
      (list) => {
        models = list
        modelsLoading = false
        clearTimeout(modelsLoadTimer)
        showModelsSkeleton = false
        if (!session.model && session.mode === kind) session.model = list[0] ?? ''
      },
      (cause) => {
        if (ac.signal.aborted) return
        modelsError = plainError(cause)
        modelListError = true
        modelsLoading = false
        clearTimeout(modelsLoadTimer)
        showModelsSkeleton = false
      },
    )
    return () => ac.abort()
  })

  async function save(target: Session) {
    if (target.messages.length === 0) return
    target.updatedAt = Date.now()
    if (!sessions.some((s) => s.id === target.id)) sessions = [target, ...sessions]
    try {
      await store?.put($state.snapshot(target) as Session)
    } catch {
      storageError = 'Saving failed: the browser storage is full or blocked.'
    }
  }

  function leave() {
    controller?.abort()
    text = ''
    attachments = []
    error = ''
    railOpen = false
  }

  async function retryModels() {
    if (modelsLoading) return
    const ac = new AbortController()
    modelsLoading = true
    try {
      models = await listModels(mode, keyId, ac.signal)
      modelListError = false
      modelsError = ''
    } catch (cause) {
      modelsError = plainError(cause)
      modelListError = true
    } finally {
      modelsLoading = false
    }
  }

  async function retryKeys() {
    if (keyLoading) return
    keyLoading = true
    keyListError = false
    try {
      const list = await api.getApiKeys()
      keys = Array.isArray(list) ? list : []
      keysLoaded = true
    } catch {
      keyListError = true
      keysLoaded = true
    } finally {
      keyLoading = false
    }
  }

  async function toggleRail() {
    railOpen = !railOpen
    await tick()
    if (railOpen) rail?.scrollIntoView({ block: 'nearest' })
  }

  function open(next: Session) {
    leave()
    session = next
  }

  function changeMode(next: Mode) {
    if (next === mode) return
    open(sessions.find((s) => s.mode === next) ?? newSession(next))
  }

  function remove(target: Session) {
    confirming = {
      title: 'Delete conversation',
      message: `Delete "${target.title}" and its files from this browser?`,
      button: 'Delete',
      run: () => {
        sessions = sessions.filter((s) => s.id !== target.id)
        void store?.delete(target.id)
        if (session.id === target.id) open(newSession(target.mode))
      },
    }
  }

  function rename(id: string, title: string) {
    const target = sessions.find((s) => s.id === id)
    if (!target) return
    target.title = title
    void store?.put($state.snapshot(target) as Session)
  }

  /** Runs `run`, first asking when the call costs money. */
  function billed(run: () => void) {
    if (!BILLED.has(mode)) return run()
    const what = { image: 'an image', tts: 'speech', video: 'a video' }[mode as 'image' | 'tts' | 'video']
    confirming = {
      title: 'This costs money',
      message: `${session.model} will be asked for ${what}. The provider bills each request.`,
      button: 'Generate',
      run,
    }
  }

  function send() {
    error = ''
    if (mode === 'chat') {
      try {
        parseTools(session.settings.tools)
      } catch (cause) {
        error = plainError(cause)
        return
      }
    }
    const message: Message = {
      id: newId(),
      role: 'user',
      content: mode === 'stt' ? '' : text.trim(),
      ...(attachments.length ? { attachments } : {}),
    }
    billed(() => {
      if (session.messages.length === 0) session.title = titleFrom(message.content || attachments[0]?.name || session.title)
      session.messages.push(message)
      text = ''
      attachments = []
      void answer()
    })
  }

  /** Asks the model to answer the conversation as it stands. */
  async function answer() {
    const target = session
    const history = target.messages.slice()
    const question = history.findLast((m) => m.role === 'user')!
    target.messages.push({ id: newId(), role: 'assistant', content: '' })
    // Read back through the array so later writes are seen.
    const reply = target.messages[target.messages.length - 1]
    const ac = new AbortController()
    controller = ac
    busy = true
    const started = performance.now()
    const seconds = () => `${((performance.now() - started) / 1000).toFixed(1)}s`
    void save(target)
    try {
      if (target.mode === 'chat') {
        let tokens: number | null = null
        let served = ''
        await streamChat(
          { model: target.model, history, settings: target.settings, keyId, signal: ac.signal },
          (update) => {
            reply.content = update.content
            reply.reasoning = update.reasoning || undefined
            if (update.toolCalls.length) reply.toolCalls = update.toolCalls.filter(Boolean).map((call) => ({ ...call }))
            tokens = update.tokens
            served = update.model
          },
        )
        reply.note = [served || target.model, seconds(), tokens === null ? '' : `${tokens} tokens`].filter(Boolean).join(' · ')
        if (!reply.content && !reply.reasoning && !reply.toolCalls) reply.error = 'The model returned nothing.'
      } else {
        reply.result = await generate({
          mode: target.mode,
          model: target.model,
          text: question.content,
          file: question.attachments?.[0],
          settings: target.settings,
          keyId,
          signal: ac.signal,
        })
        reply.note = `${target.model} · ${seconds()}`
        if (reply.result.kind === 'video') await watch(reply, ac.signal)
      }
    } catch (cause) {
      if (ac.signal.aborted) reply.note = `Stopped · ${seconds()}`
      else reply.error = plainError(cause)
    } finally {
      if (controller === ac) {
        controller = null
        busy = false
      }
      // A stopped or deleted conversation is not written back.
      if (sessions.some((s) => s.id === target.id)) void save(target)
    }
  }

  /** Polls a video job until it ends, the user stops, or ten minutes pass. */
  async function watch(message: Message, signal: AbortSignal, polls = VIDEO_POLLS) {
    for (let i = 0; i < polls; i++) {
      const video = message.result
      if (video?.kind !== 'video' || video.status !== 'pending' || !video.job || !video.token) return
      if (polls > 1) {
        await new Promise<void>((resolve) => {
          const done = () => (clearTimeout(timer), signal.removeEventListener('abort', done), resolve())
          const timer = setTimeout(done, VIDEO_POLL_MS)
          signal.addEventListener('abort', done)
        })
      }
      signal.throwIfAborted()
      message.result = await pollVideo(video.job, video.token, keyId, signal)
    }
  }

  async function checkVideo(message: Message) {
    const ac = new AbortController()
    controller = ac
    busy = true
    message.error = undefined
    try {
      await watch(message, ac.signal, 1)
    } catch (cause) {
      if (!ac.signal.aborted) message.error = plainError(cause)
    } finally {
      if (controller === ac) {
        controller = null
        busy = false
      }
      void save(session)
    }
  }

  function stop() {
    controller?.abort()
    controller = null
    busy = false
  }

  /** Puts a question back in the composer and drops it with everything after it. */
  function edit(index: number) {
    const message = session.messages[index]
    text = message.content
    attachments = message.attachments ?? []
    session.messages.splice(index)
    void save(session)
  }

  function retry(index: number) {
    billed(() => {
      session.messages.splice(index)
      void answer()
    })
  }
</script>

<div class="grid min-w-0 gap-4 lg:grid-cols-[14rem_minmax(0,1fr)]">
  <aside bind:this={rail} class="min-w-0 {railOpen ? '' : 'hidden'} lg:block" aria-label="Saved conversations">
    <SessionRail {sessions} activeId={session.id} onselect={(id) => open(sessions.find((s) => s.id === id)!)} onnew={() => open(newSession(mode))} onrename={rename} ondelete={remove} />
  </aside>

  <div class="flex min-w-0 flex-col gap-3">
    <ModeTabs {mode} onchange={changeMode} />

    <div class="flex flex-wrap items-end gap-3">
      <div class="lg:hidden">
        <Button variant="secondary" size="sm" icon="history" onclick={() => void toggleRail()}>Saved ({sessions.length})</Button>
      </div>
      {#if !client}
        <label class="flex min-w-0 flex-col gap-1 text-xs text-text-muted">
          {#if keyListError && keysLoaded}<span class="text-danger" role="alert">Could not load API keys. <button type="button" class="underline" disabled={keyLoading} onclick={retryKeys}>Retry</button></span>{/if}
          API key
          <select bind:value={keyId} disabled={keyLoading} class="h-10 max-w-full cursor-pointer rounded-control px-3 text-xs text-text-main outline-none sm:h-8 border border-field bg-surface">
            <option value="">No key (global)</option>
            {#each keys as key (key.id)}
              <option value={key.id}>{key.name || key.keyDisplay || key.id}</option>
            {/each}
          </select>
        </label>
      {/if}
      <label class="flex min-w-0 flex-1 basis-56 flex-col gap-1 text-xs text-text-muted">
        Model
        <input bind:value={session.model} list="playground-models" placeholder={modelsLoading ? 'Loading models…' : 'Pick or type a model'} class="h-10 w-full rounded-control px-3 font-code text-xs text-text-main outline-none sm:h-8 border border-field bg-surface" />
      </label>
      <datalist id="playground-models">
        {#each models as model (model)}<option value={model}></option>{/each}
      </datalist>
      {#if mode === 'chat' && session.messages.length}
        <Button variant="ghost" size="sm" onclick={() => (raw = !raw)}>{raw ? 'Show formatted' : 'Show raw'}</Button>
      {/if}
    </div>

    {#if modelListError && models.length === 0}
      <div class="flex flex-wrap items-center gap-2" role="alert">
        <p class="text-xs text-danger">{modelsError}</p>
        <Button variant="secondary" size="sm" loading={modelsLoading} onclick={retryModels}>Retry</Button>
      </div>
    {:else if modelListError}
      <p class="text-xs text-danger" role="alert">{modelsError}</p>
    {:else if modelsLoading && showModelsSkeleton}
      <Skeleton variant="lines" rows={2} />
    {:else if !modelsLoading && models.length === 0}
      <div class="flex items-center gap-2">
        <p class="text-xs text-warning">
          No {MODES.find((m) => m.mode === mode)?.label.toLowerCase()} model is available{client || keyId ? ' to this key' : ''}. Connect a provider that serves one.
        </p>
        <Button variant="secondary" size="sm" onclick={retryModels}>Retry</Button>
      </div>
    {/if}
    {#if storageError}<p class="text-xs text-warning">{storageError}</p>{/if}

    {#if session.messages.length}
      <MessageList messages={session.messages} {busy} {raw} onedit={edit} onretry={retry} ontoolresults={() => void answer()} oncheckvideo={checkVideo} />
    {/if}

    <Composer {mode} bind:text bind:attachments settings={session.settings} {busy} ready={!!session.model.trim()} {error} onsend={send} onstop={stop} />
  </div>
</div>

<ConfirmModal
  isOpen={!!confirming}
  title={confirming?.title}
  message={confirming?.message}
  confirmText={confirming?.button}
  variant={confirming?.button === 'Delete' ? 'danger' : 'primary'}
  onClose={() => (confirming = null)}
  onConfirm={() => {
    const run = confirming?.run
    confirming = null
    run?.()
  }}
/>
