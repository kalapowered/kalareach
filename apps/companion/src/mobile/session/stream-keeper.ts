/**
 * What the conversation keeps while the person reads it, held above the stream because the stream is
 * unmounted whenever the screen shows another view: the rows the person has opened.
 */

import { useCallback, useMemo, useState } from 'react'

/** What the screen keeps for the stream. */
export interface Keeper {
  /** The rows (and the parts of a row) that the person has opened, by key. */
  readonly opened: ReadonlySet<string>
  /** Opens a part that is shut, and shuts one that is open. */
  readonly toggle: (key: string) => void
}

export function useStreamKeeper(): Keeper {
  const [opened, setOpened] = useState<ReadonlySet<string>>(new Set())
  const toggle = useCallback((key: string) => {
    setOpened((current) => {
      const next = new Set(current)
      if (!next.delete(key)) next.add(key)
      return next
    })
  }, [])
  return useMemo(() => ({ opened, toggle }), [opened, toggle])
}
