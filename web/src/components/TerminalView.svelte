<script lang="ts">
  // Console Log page. Owns the authenticated SSE transport, the server log
  // level, and the buffer window; ConsoleLogStream owns how rows are read.
  import ConsoleLogStream from './ConsoleLogStream.svelte'
  import Button from '../lib/ui/Button.svelte'
  import Card from '../lib/ui/Card.svelte'
  import { getAuthHeaders, responseErrorMessage } from '../api/client'
  import { notifications } from '../lib/notifications'
  import { toConsoleEntry, type ConsoleEntry } from '../lib/consoleLog'

  const MAX_LINES = 5000
  const LOG_LEVELS = ['debug', 'info', 'warn', 'error'] as const

  let entries = $state<ConsoleEntry[]>([])
  let logLevel = $state<string>('info')
  let levelBusy = $state(false)
  // Nothing may be called empty until the stream has sent its buffer.
  let stream = $state<'connecting' | 'open' | 'failed'>('connecting')
  // Bumped by Retry, which restarts the stream without waiting for the timer.
  let attempt = $state(0)
  let seq = 0
  let pendingEntries: ConsoleEntry[] = []
  let publishTimer: ReturnType<typeof setTimeout> | null = null

  function publishEntries() {
    publishTimer = null
    if (!pendingEntries.length) return
    entries = [...entries, ...pendingEntries].slice(-MAX_LINES)
    pendingEntries = []
  }

  function queueEntry(entry: ConsoleEntry) {
    pendingEntries.push(entry)
    publishTimer ??= setTimeout(publishEntries, 100)
  }

  // A reconnect replays the whole buffer as "init", so the old rows have to go
  // or the same line would appear twice.
  function adoptBuffer(raw: unknown[]): void {
    seq = 0
    pendingEntries = []
    entries = raw.slice(-MAX_LINES).map((item) => toConsoleEntry(item as Record<string, unknown>, seq++))
  }

  async function fetchLogLevel() {
    try {
      const res = await fetch('/api/translator/console-logs/level', {
        headers: getAuthHeaders(),
      })
      if (!res.ok) return
      const data = await res.json()
      if (typeof data.level === 'string') logLevel = data.level
    } catch {
      // keep default; the selector still writes a level
    }
  }

  async function handleLevelChange(e: Event) {
    const next = (e.target as HTMLSelectElement).value
    const prev = logLevel
    logLevel = next
    levelBusy = true
    try {
      const res = await fetch('/api/translator/console-logs/level', {
        method: 'PUT',
        headers: getAuthHeaders(),
        body: JSON.stringify({ level: next }),
      })
      if (!res.ok) throw new Error(await responseErrorMessage(res, `HTTP ${res.status}`))
      const data = await res.json()
      if (!data?.success) throw new Error('Log level update was rejected')
      logLevel = data.level || next
      notifications.success(`Log level set to ${logLevel} (no restart needed)`)
    } catch (err) {
      logLevel = prev
      notifications.error(`Failed to set log level: ${err instanceof Error ? err.message : err}`)
    } finally {
      levelBusy = false
    }
  }

  async function handleClear() {
    try {
      const res = await fetch('/api/translator/console-logs', {
        method: 'DELETE',
        headers: getAuthHeaders(),
      })
      if (!res.ok) throw new Error(await responseErrorMessage(res, `HTTP ${res.status}`))
      // The view clears via the SSE "clear" event, so the server stays the
      // single owner of the buffer.
    } catch (err) {
      notifications.error(`Failed to clear console logs: ${err instanceof Error ? err.message : err}`)
    }
  }

  fetchLogLevel()

  function retryStream() {
    stream = 'connecting'
    attempt++
  }

  $effect(() => {
    void attempt
    let cancelled = false
    let controller: AbortController | null = null
    let reconnect: ReturnType<typeof setTimeout> | undefined

    // Read through fetch so the stream rides the same authenticated transport
    // and error handling as the rest of the dashboard.
    const connect = async () => {
      try {
        controller = new AbortController()
        const res = await fetch('/api/translator/console-logs/stream', {
          headers: getAuthHeaders(),
          signal: controller.signal,
        })
        if (!res.ok) throw new Error(await responseErrorMessage(res, `HTTP ${res.status}`))

        const reader = res.body?.getReader()
        if (!reader) return

        const decoder = new TextDecoder()
        let buffer = ''
        while (!cancelled) {
          const { done, value } = await reader.read()
          if (done) break

          buffer += decoder.decode(value, { stream: true })
          const frames = buffer.split('\n')
          buffer = frames.pop() || ''

          for (const frame of frames) {
            const trimmed = frame.trim()
            if (!trimmed.startsWith('data: ')) continue

            let msg: Record<string, unknown>
            try {
              msg = JSON.parse(trimmed.slice(6))
            } catch {
              continue
            }

            if (msg.type === 'init') {
              stream = 'open'
              adoptBuffer(Array.isArray(msg.entries) ? msg.entries : [])
            } else if (msg.type === 'line') {
              queueEntry(toConsoleEntry(msg.entry as Record<string, unknown>, seq++))
            } else if (msg.type === 'clear') {
              if (publishTimer !== null) clearTimeout(publishTimer)
              publishTimer = null
              pendingEntries = []
              entries = []
            }
          }
        }
      } catch {
        // stream closed or aborted — reconnect below
      }

      if (!cancelled) {
        stream = 'failed'
        reconnect = setTimeout(connect, 5000)
      }
    }

    connect()

    return () => {
      cancelled = true
      clearTimeout(reconnect)
      controller?.abort()
      if (publishTimer !== null) clearTimeout(publishTimer)
      publishTimer = null
      pendingEntries = []
    }
  })
</script>

<Card padding="none" class="flex flex-col">
  <div class="flex flex-wrap items-center gap-2 border-b border-border-subtle px-4 py-2.5">
    <label class="text-xs text-text-muted" for="console-log-level">Level</label>
    <select
      id="console-log-level"
      class="rounded-lg px-2 py-1 text-xs text-text-main disabled:opacity-50 border border-field bg-surface"
      bind:value={logLevel}
      disabled={levelBusy}
      onchange={handleLevelChange}
    >
      {#each LOG_LEVELS as level (level)}
        <option value={level}>{level}</option>
      {/each}
    </select>
    <span class="text-2xs text-text-muted">
      Applies immediately: lines below this level are not buffered.
    </span>

    <Button size="sm" variant="outline" class="ml-auto" onclick={handleClear}>
      <span class="material-symbols-outlined text-[16px]" aria-hidden="true">delete</span>
      Clear
    </Button>
  </div>

  {#if stream === 'failed'}
    <p class="border-b border-border-subtle px-4 py-2 text-sm text-danger" role="alert">
      Could not reach the log stream.
      <button type="button" class="ml-1 font-medium underline" onclick={retryStream}>Retry</button>
    </p>
  {/if}

  <ConsoleLogStream {entries} connected={stream === 'open'} />
</Card>