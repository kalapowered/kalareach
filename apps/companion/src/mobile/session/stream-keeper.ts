/**
 * What the conversation keeps while the person reads it, held above the stream because the stream is
 * unmounted whenever the screen shows another view: the rows the person has opened, the window of
 * rows that is drawn, and the place the reader holds.
 */

import { useCallback, useMemo, useState } from 'react'

import { FIRST_VIEW, type Anchor, type View } from '../model/stream'

/** Where the reader is, kept apart from what the screen draws: changing it draws nothing. */
export interface Place {
  /** The first row that reaches into the pane, and where its top lies from the pane's top. */
  anchor: Anchor | null
  /** How many host rows the reader had seen when they left the end, for the control that says there are more. */
  known: number
}

/** What the screen keeps for the stream. */
export interface Keeper {
  /** The rows (and the parts of a row) that the person has opened, by key. */
  readonly opened: ReadonlySet<string>
  /** Opens a part that is shut, and shuts one that is open. */
  readonly toggle: (key: string) => void
  /** The window of host rows that is drawn, and whether it follows the end. */
  readonly view: View
  readonly setView: (change: (current: View) => View) => void
  readonly place: Place
}

export function useStreamKeeper(): Keeper {
  const [opened, setOpened] = useState<ReadonlySet<string>>(new Set())
  const [view, setView] = useState<View>(FIRST_VIEW)
  // One object for the life of the screen, changed by the stream's handlers and effects and never while drawing.
  const [place] = useState<Place>(() => ({ anchor: null, known: 0 }))
  const toggle = useCallback((key: string) => {
    setOpened((current) => {
      const next = new Set(current)
      if (!next.delete(key)) next.add(key)
      return next
    })
  }, [])
  return useMemo(
    () => ({ opened, toggle, view, setView, place }),
    [opened, toggle, view, place]
  )
}
