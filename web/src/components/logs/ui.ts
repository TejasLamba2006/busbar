/** The compact field look shared by the log tabs; 40px tall on a phone, 28px from `sm:`. */
export const FIELD =
  'h-10 sm:h-7 rounded-[8px] border border-border-subtle bg-surface-2 px-2 text-xs text-text-main outline-none focus:border-brand-500/50 disabled:opacity-50'

/**
 * Runs `run` now and every `ms` while the tab is visible, one call at a time.
 * The returned stop aborts the call in flight, so it serves as an `$effect` teardown.
 */
export function poll(run: (signal: AbortSignal) => Promise<void>, ms: number): () => void {
  const controller = new AbortController()
  let busy = false
  const tick = async () => {
    if (busy || document.hidden) return
    busy = true
    try {
      await run(controller.signal)
    } finally {
      busy = false
    }
  }
  void tick()
  const timer = setInterval(tick, ms)
  document.addEventListener('visibilitychange', tick)
  return () => {
    controller.abort()
    clearInterval(timer)
    document.removeEventListener('visibilitychange', tick)
  }
}

/** Follows a link inside the Logs page without a reload; modified clicks stay the browser's. */
export function goTo(event: MouseEvent, href: string) {
  if (event.button !== 0 || event.ctrlKey || event.metaKey || event.shiftKey) return
  event.preventDefault()
  window.history.pushState({ tab: 'console-log' }, '', href)
  window.dispatchEvent(new Event('app:navigate'))
}
