/**
 * The computers the account lists, read from the backend for the sign-in that is shown.
 *
 * A listed row is information for the person and never a way to a computer: nothing here reaches
 * pairing, a grant, a connection or an owner action, and the rows hold no key. Each read belongs to
 * one sign-in, which the backend names in the view and in the list it reads. A list is kept only
 * while that sign-in is still the one the view shows, so rows read for one sign-in are never shown
 * for another, however late they arrive. Reads are counted too, and only the answer of the latest
 * read is kept: an older read that ends later changes nothing.
 */

import { useCallback, useEffect, useRef, useState } from 'react'

import { follow, type HostPort } from '../host/port'
import type { ListedComputer, MachinesView, RemovalView } from '../model/account'

/** What one row's remove stands at: not yet settled, or not done and the row still listed. */
export type Removal = 'removing' | 'failed'

/** The account's computers, and the one act on them. */
export interface ListedHandle {
  /**
   * What the latest read of this sign-in said, or null before it has: while it is read, and while
   * no account is signed in.
   */
  readonly read: MachinesView | null
  /** Whether the list is being read for a signed-in account. */
  readonly loading: boolean
  /**
   * Each row's remove that is in flight, or that did not go and whose row the list still holds, by
   * the row's reference.
   */
  readonly removals: ReadonlyMap<string, Removal>
  /**
   * Asks the backend to remove the row `reference` names. Answers whether the service took it. After
   * any other end the list is read again, and the row stays as it was while that read is out; if
   * the fresh list still holds the row, `removals` marks it failed. If the fresh read takes the row
   * away, `vanished` is called before the screen draws without it, so that the caller can see where
   * the focus stands while the row is still on the screen.
   */
  readonly remove: (reference: string, vanished?: () => void) => Promise<boolean>
  /** Forgets what was read and reads again, for a read that could not be done. */
  readonly retry: () => void
}

/**
 * Reads the account's computers while a sign-in stands, and follows a sign-in that changes.
 *
 * Which listed rows are paired here is worked out by the backend as it reads, so `pairings` names
 * the computers this device is paired with, and the list is read again whenever that changes.
 */
export function useListedComputers(port: HostPort, pairings: string): ListedHandle {
  const [generation, setGeneration] = useState<string | null>(null)
  const [kept, setKept] = useState<{
    readonly generation: string
    readonly view: MachinesView
  } | null>(null)
  const [removals, setRemovals] = useState<ReadonlyMap<string, Removal>>(new Map())
  const current = useRef<string | null>(null)
  const reads = useRef(0)
  // The rows whose remove ended without the row going, and whose fresh read has not yet answered,
  // each with what to call if that read takes the row away.
  const checking = useRef(new Map<string, (() => void) | undefined>())

  // A sign-in that really changed leaves nothing of the old one: no row waits on a read, and no
  // line of an old row stays.
  const follows = useCallback((next: string | null): void => {
    if (next !== current.current) {
      checking.current.clear()
      setRemovals(new Map())
    }
    current.current = next
    setGeneration(next)
  }, [])

  // Where the device stands is read once the listener is registered, so no change falls between the
  // two, and a change heard before the read answers is the newer one.
  useEffect(
    () =>
      follow(
        (listener) => port.onAccount(listener),
        () => port.accountStatus(),
        (view) => {
          follows(view.state === 'signed_in' ? view.generation : null)
        },
        () => {
          follows(null)
        }
      ),
    [port, follows]
  )

  // A read that answers settles the rows that waited on it: a row the fresh list still holds under
  // its reference did not go, so it says so; a row that is not in it needs nothing said. `drawn` says
  // whether the screen goes on to draw this list: only then does a row that the list lacks vanish.
  const settle = useCallback((standing: ReadonlySet<string>, drawn: boolean): void => {
    if (checking.current.size === 0) return
    const waited = [...checking.current]
    checking.current.clear()
    // A row that the fresh list no longer holds is still on the screen here: its caller looks at the
    // focus now, before the screen is drawn without the row. A list that is not drawn takes no row
    // away, so nothing is told.
    if (drawn) {
      for (const [reference, vanished] of waited) {
        if (!standing.has(reference)) vanished?.()
      }
    }
    setRemovals((held) => {
      const copy = new Map(held)
      for (const [reference] of waited) {
        if (standing.has(reference)) copy.set(reference, 'failed')
        else copy.delete(reference)
      }
      return copy
    })
  }, [])

  const read = useCallback(() => {
    const asked = current.current
    if (asked === null) return
    // Reads are counted: an answer that is not the latest read's is an older read ending late, and
    // it changes nothing, whether it lists rows or fails.
    reads.current += 1
    const mine = reads.current
    const keep = (view: MachinesView): void => {
      if (asked !== current.current || mine !== reads.current) return
      if (view.state === 'listed' && view.generation !== asked) {
        // A list of another sign-in is not drawn: the rows stay, and none of them vanishes.
        settle(new Set(), false)
        return
      }
      // The rows that waited on this read are settled before the screen is told of the list, so that
      // a row it takes away is still on the screen when its caller looks at the focus.
      settle(new Set(view.state === 'listed' ? view.rows.map((row) => row.reference) : []), true)
      setKept({ generation: asked, view })
    }
    port
      .accountMachines()
      .then(keep)
      .catch(() => {
        keep({ state: 'could_not_read' })
      })
  }, [port, settle])

  useEffect(() => {
    if (generation !== null) read()
  }, [generation, pairings, read])

  const mark = useCallback((reference: string, next: Removal | null): void => {
    setRemovals((held) => {
      const copy = new Map(held)
      if (next === null) copy.delete(reference)
      else copy.set(reference, next)
      return copy
    })
  }, [])

  const remove = useCallback(
    async (reference: string, vanished?: () => void): Promise<boolean> => {
      const at = current.current
      checking.current.delete(reference)
      mark(reference, 'removing')
      let answer: RemovalView | null
      try {
        answer = await port.accountMachineRemove(reference)
      } catch {
        answer = null
      }
      // The sign-in changed while the remove was out: the fresh state shows, and no line of the old
      // row is left for it.
      if (at !== current.current) return false
      if (answer?.state === 'removed') {
        // The service has taken it: the row goes now, and the read that follows says what stands.
        mark(reference, null)
        setKept((held) =>
          held !== null && held.view.state === 'listed'
            ? {
                generation: held.generation,
                view: {
                  ...held.view,
                  rows: held.view.rows.filter((row: ListedComputer) => row.reference !== reference)
                }
              }
            : held
        )
        read()
        return true
      }
      // Every other end, a call that was rejected too, leaves the list this page holds in doubt: it
      // is read again, and the row stays as it was while that read is out. The row then says it was
      // not removed only if the fresh list still holds it.
      checking.current.set(reference, vanished)
      read()
      return false
    },
    [port, mark, read]
  )

  const retry = useCallback(() => {
    setKept(null)
    read()
  }, [read])

  const view = kept !== null && kept.generation === generation ? kept.view : null
  return { read: view, loading: generation !== null && view === null, removals, remove, retry }
}
