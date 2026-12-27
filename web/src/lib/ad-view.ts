/**
 * Calls `onView` once, after a person could have seen `el`: at least half of it on screen in a
 * foreground tab for `ms` without a break. Leaving either condition restarts the wait.
 * Without IntersectionObserver nothing is ever reported. Returns the cleanup.
 */
export function watchAdView(el: Element, onView: () => void, ms = 1000): () => void {
  if (typeof IntersectionObserver !== 'function') return () => {}

  let onScreen = false
  let cancel: (() => void) | undefined

  const update = () => {
    if (onScreen && document.visibilityState === 'visible') {
      if (cancel) return
      const timer = setTimeout(() => {
        stop()
        onView()
      }, ms)
      cancel = () => clearTimeout(timer)
    } else {
      cancel?.()
      cancel = undefined
    }
  }
  const observer = new IntersectionObserver(
    (entries) => {
      const last = entries[entries.length - 1]
      onScreen = !!last && last.isIntersecting && last.intersectionRatio >= 0.5
      update()
    },
    { threshold: 0.5 },
  )
  const stop = () => {
    cancel?.()
    observer.disconnect()
    document.removeEventListener('visibilitychange', update)
  }

  document.addEventListener('visibilitychange', update)
  observer.observe(el)
  return stop
}
