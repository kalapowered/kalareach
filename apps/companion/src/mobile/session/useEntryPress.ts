/**
 * What decides whether a press on one of the agent's command entries shows the terminal.
 *
 * An entry does one small thing, and writes nothing to the terminal, but the guard of the row's starts
 * (`useStartPress`) is the form a press on this palette takes, so the entries keep its two parts:
 *
 * - The settle time (`SETTLE_MS`). A list that comes where none stood a moment before takes no press that
 *   begins within the settle time after it came: a tap that was meant for what stood there before does not
 *   change the view, and nothing is said of it.
 * - The press's own values. A press commits only where the entry stayed live for the whole press and, at the
 *   release, the entry that was pressed is still in the list. A press that began live, passed a moment in
 *   which the list was not live, or met a list without its entry, commits nothing.
 *
 * The click that follows a press is told by the order of events, as the shared commit button tells it: this
 * guard reads no pointer. The shared commit button is not changed: the list hands it this guard.
 */

import { useLayoutEffect, useMemo, useRef } from 'react'

import type { PressGuard } from '../../components/ui'
import { SETTLE_MS } from './settle'

/** What a press keeps from its begin, and meets again at its release. */
interface Kept {
  readonly name: string
  /** How many times the entries have gone from live to not live. */
  readonly run: number
}

/**
 * The guard of the command entries.
 *
 * `names` are the names of the entries that stand now, and `live` whether they can be pressed.
 */
export function useEntryPress({ names, live }: { readonly names: readonly string[]; readonly live: boolean }): PressGuard {
  const standing = live && names.length > 0
  // When the list last came where none stood, on the clock that a press's begin is read on.
  const settleFrom = useRef(Number.NEGATIVE_INFINITY)
  const stood = useRef(false)
  useLayoutEffect(() => {
    if (standing && !stood.current) settleFrom.current = performance.now()
    stood.current = standing
  }, [standing])

  // How many times the entries have gone from live to not live, and whether they are live now.
  const run = useRef(0)
  const wasLive = useRef(false)
  useLayoutEffect(() => {
    if (!standing && wasLive.current) run.current += 1
    wasLive.current = standing
  }, [standing])

  const shown = useRef(names)
  useLayoutEffect(() => {
    shown.current = names
  })

  return useMemo<PressGuard>(
    () => ({
      begin: (button, began) => {
        if (began < settleFrom.current + SETTLE_MS) return null
        const name = button.dataset['command']
        if (name === undefined || !wasLive.current || !shown.current.includes(name)) return null
        const kept: Kept = { name, run: run.current }
        return kept
      },
      end: (_button, kept) => {
        const was = kept as Kept
        return wasLive.current && was.run === run.current && shown.current.includes(was.name)
      }
    }),
    []
  )
}
