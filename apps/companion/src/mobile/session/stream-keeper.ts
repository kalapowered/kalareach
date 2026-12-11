/**
 * What the conversation keeps while the person reads it, held above the stream because the stream is
 * unmounted whenever the screen shows another view: the rows the person has opened, the window of
 * rows that is drawn, and the place the reader holds.
 */

import { useCallback, useMemo, useRef, useState } from 'react'

import { FIRST_VIEW, type Anchor, type View } from '../model/stream'

/** What the screen keeps for the stream. */
export interface Keeper {
  /** The rows (and the parts of a row) that the person has opened, by key. */
  readonly opened: ReadonlySet<string>
  /** Opens a part that is shut, and shuts one that is open. */
  readonly toggle: (key: string) => void
  /** The window of host rows that is drawn, and whether it follows the end. */
  readonly view: View
  readonly setView: (change: (current: View) => View) => void
  /** How many host rows the reader had seen when they left the end, for the control that says there are more. */
  readonly known: number
  readonly setKnown: (count: number) => void
  /** The row the reader holds and where its top lies from the pane's top: kept without drawing, read by effects and handlers. */
  readonly setAnchor: (anchor: Anchor | null) => void
  readonly getAnchor: () => Anchor | null
}

export function useStreamKeeper(): Keeper {
  const [opened, setOpened] = useState<ReadonlySet<string>>(new Set())
  const [view, setView] = useState<View>(FIRST_VIEW)
  const [known, setKnown] = useState(0)
  const held = useRef<Anchor | null>(null)
  const setAnchor = useCallback((anchor: Anchor | null) => {
    held.current = anchor
  }, [])
  const getAnchor = useCallback(() => held.current, [])
  const toggle = useCallback((key: string) => {
    setOpened((current) => {
      const next = new Set(current)
      if (!next.delete(key)) next.add(key)
      return next
    })
  }, [])
  return useMemo(
    () => ({ opened, toggle, view, setView, known, setKnown, setAnchor, getAnchor }),
    [opened, toggle, view, known, setAnchor, getAnchor]
  )
}
