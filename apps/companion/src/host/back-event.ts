/**
 * The platform's Back, as the framework gives it to the page.
 *
 * On Android the framework hands the page each Back as an event and does nothing else with it, so the
 * page decides what a Back closes. This is the one file that asks for the event. It asks once for
 * each page load, when the host port is built, and never takes the request back: a request that is
 * taken back fails after the page is loaded again, because the framework keeps the old page's
 * channel until it is named, and a Back that comes between a request and its answer would reach the
 * system's own Back with a sheet still open.
 *
 * A request that fails is logged once and the framework's own Back goes on as it did. Other
 * platforms ask for nothing: the phone of Apple has no Back key and its web view's swipe-back is
 * off, and a computer has no Back.
 */

import { onBackButtonPress } from '@tauri-apps/api/app'

import { detectSurface } from '../mobile/platform'

const listeners = new Set<() => void>()
let started = false

/** Asks the framework for the Back event on Android, once for the life of this page. */
export function startBackEvent(): void {
  if (started) return
  started = true
  if (typeof navigator === 'undefined') return
  if (detectSurface(navigator.userAgent, navigator.maxTouchPoints) !== 'android') return
  onBackButtonPress(() => {
    for (const listener of [...listeners]) listener()
  }).catch((error: unknown) => {
    console.error('The Back event could not be asked for; the system keeps its own Back.', error)
  })
}

/** Tells `listener` each Back that reaches the page. Returns the function that stops it. */
export function subscribeBack(listener: () => void): () => void {
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
  }
}
