/**
 * What the two places read besides their own lists: the computers this phone is paired with, and a
 * clock that moves a computer's "offline for" words on.
 */

import { useEffect, useState } from 'react'

import { useApp } from '../../app/state'
import type { HostRow } from '../../host/port'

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
 * The computers this phone is paired with: null before they are read, and `unavailable` when the
 * pairing records cannot be read or their list could not be, where the pairing flow says why.
 */
export function usePairedComputers(): readonly HostRow[] | 'unavailable' | null {
  const { port } = useApp()
  const [hosts, setHosts] = useState<readonly HostRow[] | 'unavailable' | null>(null)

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
        setHosts('unavailable' in next || !next.hosts_known ? 'unavailable' : next.hosts)
      })
      .then(async (unlisten) => {
        if (!watching) {
          unlisten()
          return
        }
        stop = unlisten
        const current = await port.pairingView()
        if (watching && !heard) setHosts(current.hosts_known ? current.hosts : 'unavailable')
      })
      .catch(() => {
        if (watching && !heard) setHosts('unavailable')
      })
    return () => {
      watching = false
      stop?.()
    }
  }, [port])

  return hosts
}
