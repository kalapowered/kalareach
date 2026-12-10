/**
 * The history entry that an open sheet holds on a phone, so that the platform's Back closes the sheet
 * and nothing else.
 *
 * A sheet that asks for it pushes one entry as it opens. A Back that takes the entry closes the
 * sheet, and the place under it stays. A sheet that is closed by its own controls (its cross, a drag,
 * Escape, an applied action) takes its entry away by going back one, so that no stray entry stays and
 * the next Back does what it did before the sheet opened.
 *
 * Every `popstate` is first heard here. A pop that this code asked for by `history.back()` is
 * answered by a `popstate` that is not the person's, and is counted and set aside. A Back that is the
 * person's takes the entry of the sheet on top, if there is one. The application's own handler asks
 * `takeSheetPop` before it decides anything about the place, and leaves the place as it is when the
 * answer is yes.
 *
 * A Back always closes the sheet on top, whether it holds its own controls (a request is out) or not:
 * the entry is never pushed again to refuse a Back. A web view can mark an entry that was pushed with
 * no touch of the person as one to skip, so that a later Back would leave the place or the
 * application. The owner of a held sheet says the outcome of what is out in a message in passing.
 *
 * Two sheets are not open at once on the phone. If they ever were, the entries stack in the order the
 * sheets opened and a Back closes the one opened last.
 *
 * Known limit: the count of pops above and the shell's own count for its settings entry each take
 * "the next `popstate`" without knowing which entry went. Two traversals at once (the settings
 * closing beside a sheet; a reload with a sheet's entry in the history) can be told apart by neither.
 * One owner of the history for places, settings and sheets is a part of its own, which needs a design
 * first, and has to land before the application is released for Android. Nothing of it is here.
 */
import { useEffect, useRef } from 'react'

interface SheetEntry {
  /** What a Back that took this entry does. */
  readonly back: () => void
}

const ENTRY_STATE = { kr: 'sheet' }

/** The entries that stand in the history now, in the order they were pushed: the last is on top. */
const standing: SheetEntry[] = []

/** The pops that this code asked for, each of which is answered by a `popstate` that is not the person's. */
let ownPops = 0

/** What each `popstate` was, so that the one event is decided once whoever asks first. */
const verdicts = new WeakMap<Event, boolean>()

/**
 * Whether a `popstate` was the sheets': a pop they asked for, or a Back that took the entry of the
 * sheet on top and closed it. The place the sheets are over stays as it is when this is true.
 */
export function takeSheetPop(event: Event): boolean {
  const known = verdicts.get(event)
  if (known !== undefined) return known
  const taken = decide()
  verdicts.set(event, taken)
  return taken
}

function decide(): boolean {
  if (ownPops > 0) {
    ownPops -= 1
    return true
  }
  const top = standing.pop()
  if (top === undefined) return false
  top.back()
  return true
}

let listening = false

/**
 * Hears each `popstate` once a sheet has pushed an entry, whether or not the application is asking:
 * a pop that was asked for is counted off when it arrives, and never waits for a later one.
 */
function listen(): void {
  if (listening) return
  listening = true
  window.addEventListener('popstate', (event) => {
    takeSheetPop(event)
  })
}

/**
 * Holds one history entry for as long as `active` is true. `close` is what a Back that takes it asks
 * of the sheet: it closes the sheet, whatever else the sheet holds.
 */
export function useSheetBackEntry(active: boolean, close: () => void): void {
  const latest = useRef(close)
  useEffect(() => {
    latest.current = close
  })
  useEffect(() => {
    if (!active) return
    listen()
    const entry: SheetEntry = {
      back: () => {
        latest.current()
      }
    }
    window.history.pushState(ENTRY_STATE, '')
    standing.push(entry)
    return () => {
      const at = standing.indexOf(entry)
      // A Back that took the entry has already taken it away: there is nothing to go back over.
      if (at < 0) return
      standing.splice(at, 1)
      // After the rest of this commit's effects: the screen that the sheet's close leads to can push
      // an entry of its own in the same commit, and a back that came first would take that one.
      queueMicrotask(() => {
        ownPops += 1
        window.history.back()
      })
    }
  }, [active])
}
