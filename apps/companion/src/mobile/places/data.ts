/**
 * What the two places read besides their own lists: the computers this phone is paired with, and a
 * clock that moves a computer's "offline for" words on.
 */

import { useEffect, useState } from 'react'

import { useApp } from '../../app/state'
import type { HostPort, HostRow, PairingView } from '../../host/port'

/** How often the "offline for" words are worked out again, in milliseconds. */
const CLOCK_MS = 30_000

/** The time now, by this device's clock, moved on while the place is shown. */
export function useNow(periodMs: number = CLOCK_MS): number {
  const [now, setNow] = useState(() => Date.now())
  useEffect(() => {
    const timer = setInterval(() => {
      setNow(Date.now())
    }, periodMs)
    return () => {
      clearInterval(timer)
    }
  }, [periodMs])
  return now
}

/**
 * What a read showed of the computer in use. `known`: a read told which one is in use, or that none
 * is. `unread`: a read ran and could not tell. `waiting`: no read has answered the page yet, so
 * nothing is said either way.
 */
export type Choice = 'known' | 'unread' | 'waiting'

/** The computers this phone is paired with, and what a read showed of the one in use. */
export interface PairedComputers {
  /**
   * The computers: null before they are read, and `unavailable` when the pairing records cannot be
   * read or their list could not be, where the pairing flow says why.
   */
  readonly hosts: readonly HostRow[] | 'unavailable' | null
  readonly choice: Choice
}

const WAITING: PairedComputers = { hosts: null, choice: 'waiting' }
const UNAVAILABLE: PairedComputers = { hosts: 'unavailable', choice: 'waiting' }

/** What a view says of the computers and of the one in use. */
function computersOf(view: PairingView): PairedComputers {
  const choice: Choice = !view.in_use_settled ? 'waiting' : view.in_use_known ? 'known' : 'unread'
  return { hosts: view.hosts_known ? view.hosts : 'unavailable', choice }
}

/** The computers this phone is paired with, and what a read showed of the one in use. */
export function usePairedComputers(): PairedComputers {
  const { port } = useApp()
  const [computers, setComputers] = useState<PairedComputers>(WAITING)

  useEffect(() => watchPairedComputers(port, setComputers), [port])

  return computers
}

/** Read the pairing list and follow newer views until the caller leaves. */
export function watchPairedComputers(port: HostPort, receive: (view: PairedComputers) => void): () => void {
  let watching = true
  let stop: (() => void) | null = null
  // The state is read once the listener is registered, so no change can fall between the two. The
  // events heard are counted, and the count is taken when the read begins: an event heard after
  // that is newer than the read's answer, so the answer is let go then. An event heard before the
  // read began is older, and the answer stands over it.
  let events = 0
  let began = 0
  port
    .onPairing((next) => {
      events += 1
      if (!watching) return
      receive('unavailable' in next ? UNAVAILABLE : computersOf(next))
    })
    .then(async (unlisten) => {
      if (!watching) {
        unlisten()
        return
      }
      stop = unlisten
      began = events
      const current = await port.pairingView()
      if (watching && events === began) receive(computersOf(current))
    })
    .catch(() => {
      if (watching && events === began) receive(UNAVAILABLE)
    })
  return () => {
    watching = false
    stop?.()
  }
}
