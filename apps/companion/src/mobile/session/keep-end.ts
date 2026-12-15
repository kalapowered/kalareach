/**
 * Keeps the end of a body that scrolls in view, for the terminal view: where the screen cannot hold
 * the program's floor the body scrolls, and what matters is its end, where the program's cursor row
 * is. A finger cannot scroll that body (the screen owns the touch), so after each change of its
 * layout the session puts it back at its end. The top rows are then out of view until the keyboard
 * goes down. Returns what ends the watch.
 */

import { endRest } from '../model/terminal-room'

export function keepEnd(body: HTMLElement): () => void {
  const measureCover = () => {
    const covered = body.scrollTop
    if (covered > 0) body.style.setProperty('--switch-cover', `${String(covered)}px`)
    else body.style.removeProperty('--switch-cover')
  }
  const rest = () => {
    const at = endRest(body.clientHeight, body.scrollHeight, body.scrollTop)
    if (at !== null) body.scrollTop = at
    measureCover()
  }
  rest()
  body.addEventListener('scroll', measureCover)
  // The body and each slot in it: a slot growing changes what scrolls without changing the body's box.
  const observer = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(rest)
  observer?.observe(body)
  for (const slot of Array.from(body.children)) observer?.observe(slot)
  return () => {
    observer?.disconnect()
    body.removeEventListener('scroll', measureCover)
    body.style.removeProperty('--switch-cover')
  }
}
