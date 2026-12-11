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

/** What one row's remove stands at: asked and not answered, or answered with a failure. */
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
  /** Each row's remove that is in flight or failed, by the row's reference. */
  readonly removals: ReadonlyMap<string, Removal>
  /**
   * Asks the backend to remove the row `reference` names. Answers whether the row is gone. A row
   * that did not go stays, and says why in `removals`.
   */
  readonly remove: (reference: string) => Promise<boolean>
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

  // Where the device stands is read once the listener is registered, so no change falls between the
  // two, and a change heard before the read answers is the newer one.
  useEffect(
    () =>
      follow(
        (listener) => port.onAccount(listener),
        () => port.accountStatus(),
        (view) => {
          const next = view.state === 'signed_in' ? view.generation : null
          current.current = next
          setGeneration(next)
        },
        () => {
          current.current = null
          setGeneration(null)
        }
      ),
    [port]
  )

  const read = useCallback(() => {
    const asked = current.current
    if (asked === null) return
    // Reads are counted: an answer that is not the latest read's is an older read ending late, and
    // it changes nothing, whether it lists rows or fails.
    reads.current += 1
    const mine = reads.current
    const keep = (view: MachinesView): void => {
      if (asked !== current.current || mine !== reads.current) return
      if (view.state === 'listed' && view.generation !== asked) return
      setKept({ generation: asked, view })
    }
    port
      .accountMachines()
      .then(keep)
      .catch(() => {
        keep({ state: 'could_not_read' })
      })
  }, [port])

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
    async (reference: string): Promise<boolean> => {
      mark(reference, 'removing')
      let answer: RemovalView
      try {
        answer = await port.accountMachineRemove(reference)
      } catch {
        mark(reference, 'failed')
        return false
      }
      if (answer.state === 'failed') {
        mark(reference, 'failed')
        return false
      }
      mark(reference, null)
      if (answer.state === 'removed') {
        // The service has taken it: the row goes now, and the read that follows says what stands.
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
      }
      // Whatever else it came to, the list this page holds may be stale: it is read again.
      read()
      return answer.state === 'removed'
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
