/**
 * What the two places read besides their own lists: the computers this phone is paired with, and a
 * clock that moves a computer's "offline for" words on.
 */

import { useEffect, useState } from 'react'

import { useApp } from '../../app/state'
import type { HostRow, PairingView } from '../../host/port'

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

  useEffect(() => {
    let watching = true
    let stop: (() => void) | null = null
    // The state is read once the listener is registered, so no change can fall between the two.
    // An event heard before the read answers is at least as new, so the read is let go then.
    let heard = false
    port
      .onPairing((next) => {
        heard = true
        if (!watching) return
        setComputers('unavailable' in next ? UNAVAILABLE : computersOf(next))
      })
      .then(async (unlisten) => {
        if (!watching) {
          unlisten()
          return
        }
        stop = unlisten
        const current = await port.pairingView()
        if (watching && !heard) setComputers(computersOf(current))
      })
      .catch(() => {
        if (watching && !heard) setComputers(UNAVAILABLE)
      })
    return () => {
      watching = false
      stop?.()
    }
  }, [port])

  return computers
}
