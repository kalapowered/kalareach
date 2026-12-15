/**
 * The hosts the inbox reads beside the one in use.
 *
 * The inbox is one across hosts. The host in use is read with the page's own reads; every other host
 * this phone is paired with is visited by native code over a connection of its own. How contact with
 * each stands, that it answered and refused or that this phone is out of contact with it and since
 * when, is the connection's state, which the owner changes as each visit ends, and every row of
 * contact is drawn from that state alone. What native code holds of each host's inbox arrives from the
 * visits' pass, on one cadence that the shell's reader of what waits runs (`NeedsYouReader`) while the
 * application is shown. The places that list the other hosts take what that reader holds and start no
 * pass of their own.
 *
 * What a pass answers is kept as a cache for each host: the inbox, the epoch it was read under and the
 * order it was read in among every read of every host. A cache is replaced by a read of another epoch
 * whatever its order, because a new pairing's first read is read after the old one and is still below
 * it only when the owner's counter is per host; by a read of the same epoch only with a higher order,
 * so a late answer of an earlier pass changes nothing; and it is shown only while the host's epoch in
 * the connection's state is the one it was read under. A cache of a host the state names neither as
 * the host in use nor among the others is dropped, and a host paired again starts with none.
 */

import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState } from 'react'

import { readOnCadence } from '../../app/cadence'
import { useApp } from '../../app/state'
import { watch, type ConnectionState, type HostInbox, type OtherHost } from '../../host/port'
import { ATTENTION_READ_CADENCE_MS } from '../../model/attention'

type Cache = ReadonlyMap<string, HostInbox>

/** The other hosts as the connection's state says, with what each pass last read of them. */
export interface OtherHosts {
  /**
   * The latest state of the connection the page has taken in, or null before it has one. Every row
   * of contact, for the host in use and for the others, is drawn from it.
   */
  readonly latest: ConnectionState | null
  /**
   * What native code holds of each host that is not in use, from the cache of each, while the host
   * is one of the others and its epoch is the one the cache was read under; null before the first
   * answer of a pass.
   */
  readonly hosts: readonly HostInbox[] | null
  /** How contact with each host that is not in use stands; a host that holds no outcome is not listed. */
  readonly contacts: readonly OtherHost[]
  /** Looks again now, as after a change of the host in use. */
  readonly again: () => void
}

/** Only a newer read can confirm zero. A retained read can lose that confirmation. */
function updated(caches: Cache, state: ConnectionState | null, rows: readonly HostInbox[]): Cache {
  if (!caches.size && !rows.length) return caches
  const next = new Map(caches)
  for (const row of rows) {
    const held = next.get(row.reference)
    const serial = row.read_serial
    const previous = held?.inbox_epoch === row.inbox_epoch ? held.read_serial : null
    if (row.result !== null && serial !== null && (previous === null || serial > previous)) {
      next.set(row.reference, row)
    } else if (held?.session_list_empty && previous !== null && !row.session_list_empty &&
               (serial === null || serial === previous)) {
      next.set(row.reference, { ...held, session_list_empty: false })
    }
  }
  if (state === null || next.size === 0) return next
  const others = new Map(state.others.map((host) => [host.reference, host]))
  const current = state.host?.kind === 'paired' ? state.host.reference : null
  for (const [reference, held] of next) {
    const other = others.get(reference)
    if (!other && reference !== current) {
      next.delete(reference)
    } else if (held.session_list_empty &&
      (other?.contact.state !== 'in_contact' || other.inbox_epoch !== held.inbox_epoch)) {
      next.set(reference, { ...held, session_list_empty: false })
    }
  }
  return next
}

/** The other hosts as the shell's reader holds them, for every place under it. */
export const OtherHostsContext = createContext<OtherHosts | null>(null)

/** The other hosts that the reader above this place follows: one pass for the whole application. */
export function useOtherHosts(): OtherHosts {
  const held = useContext(OtherHostsContext)
  if (held === null) throw new Error('the other hosts are read above this screen: a NeedsYouReader is missing')
  return held
}

/** Follows the other paired hosts' inboxes, on one cadence. Only the shell's reader calls it. */
export function useReadOtherHosts(): OtherHosts {
  const { port } = useApp()
  const [latest, setLatest] = useState<ConnectionState | null>(null)
  const [caches, setCaches] = useState<Cache>(new Map())
  const [answered, setAnswered] = useState(false)
  const nudge = useRef<() => void>(() => undefined)

  useEffect(() => {
    let live = true
    const visiting = readOnCadence(() => {
      return port.inboxHosts().then(
        (answer) => {
          if (!live) return
          // A cache is dropped by the state the page holds when the answer arrives, which is newer
          // than the pass that was asked, so a host forgotten since is not put back by its answer.
          const state = port.connectionLatest()
          setCaches((held) => updated(held, state, answer.hosts))
          setAnswered(true)
        },
        () => undefined
      )
    }, ATTENTION_READ_CADENCE_MS)
    // The pass starts when the registration completes, so the connection it finds is the one it is
    // made for, and again for each change of what a read depends on.
    const connection = watch([port.onConnection(visiting.now)], visiting.now)
    const following = port.watchConnection(
      (state) => {
        if (!live) return
        setCaches((held) => updated(held, state, []))
        setLatest(state)
      },
      () => undefined
    )
    nudge.current = visiting.now
    return () => {
      live = false
      visiting.stop()
      connection.stop()
      following()
      nudge.current = () => undefined
    }
  }, [port])

  const again = useCallback(() => {
    nudge.current()
  }, [])

  const hosts = useMemo<readonly HostInbox[] | null>(() => {
    if (!answered || latest === null) return null
    const shown: HostInbox[] = []
    for (const other of latest.others) {
      if (latest.host?.kind === 'paired' && latest.host.reference === other.reference) continue
      const held = caches.get(other.reference)
      if (held !== undefined && held.inbox_epoch === other.inbox_epoch) shown.push(held)
    }
    return shown
  }, [answered, latest, caches])

  const contacts = useMemo(
    () =>
      latest === null
        ? []
        : latest.others.filter(
            (each) => !(latest.host?.kind === 'paired' && latest.host.reference === each.reference)
          ),
    [latest]
  )
  return { latest, hosts, contacts, again }
}
