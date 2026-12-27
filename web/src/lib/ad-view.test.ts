import { afterEach, beforeEach, expect, jest, test } from 'bun:test'
import { watchAdView } from './ad-view'

let intersect: (ratio: number) => void = () => {}
let tab: 'visible' | 'hidden' = 'visible'
const listeners = new Set<() => void>()
const saved = { observer: globalThis.IntersectionObserver, document: globalThis.document }

function setTab(state: typeof tab) {
  tab = state
  for (const listener of listeners) listener()
}

beforeEach(() => {
  jest.useFakeTimers()
  tab = 'visible'
  listeners.clear()
  Object.assign(globalThis, {
    document: {
      get visibilityState() {
        return tab
      },
      addEventListener: (_: string, listener: () => void) => listeners.add(listener),
      removeEventListener: (_: string, listener: () => void) => listeners.delete(listener),
    },
    IntersectionObserver: class {
      constructor(callback: (entries: unknown[]) => void) {
        intersect = (ratio) => callback([{ isIntersecting: ratio > 0, intersectionRatio: ratio }])
      }
      observe() {}
      disconnect() {
        intersect = () => {}
      }
    },
  })
})

afterEach(() => {
  jest.useRealTimers()
  Object.assign(globalThis, { document: saved.document, IntersectionObserver: saved.observer })
})

const card = {} as Element

test('reports once, after one unbroken second half on screen', () => {
  const seen = jest.fn()
  watchAdView(card, seen)
  intersect(0.5)
  jest.advanceTimersByTime(999)
  expect(seen).not.toHaveBeenCalled()
  jest.advanceTimersByTime(1)
  intersect(0)
  intersect(1)
  jest.advanceTimersByTime(5000)
  expect(seen).toHaveBeenCalledTimes(1)
})

test('an ad off screen, barely on screen or in a background tab is never reported', () => {
  const seen = jest.fn()
  watchAdView(card, seen)
  jest.advanceTimersByTime(5000)
  intersect(0.49)
  jest.advanceTimersByTime(5000)
  setTab('hidden')
  intersect(1)
  jest.advanceTimersByTime(5000)
  expect(seen).not.toHaveBeenCalled()
})

test('leaving the screen or the tab restarts the second', () => {
  const seen = jest.fn()
  watchAdView(card, seen)
  intersect(1)
  jest.advanceTimersByTime(900)
  intersect(0.2)
  intersect(1)
  jest.advanceTimersByTime(900)
  setTab('hidden')
  setTab('visible')
  jest.advanceTimersByTime(900)
  expect(seen).not.toHaveBeenCalled()
  jest.advanceTimersByTime(100)
  expect(seen).toHaveBeenCalledTimes(1)
})

test('a removed ad is not reported', () => {
  const seen = jest.fn()
  const stop = watchAdView(card, seen)
  intersect(1)
  stop()
  jest.advanceTimersByTime(5000)
  expect(seen).not.toHaveBeenCalled()
})
