/**
 * The root of the phone: a first launch, then the application.
 *
 * With no host paired the phone shows only pairing, then the value to compare, then one question
 * about notifications, and then the application. No tab, no session and no inbox shows before a host
 * is paired, and none shows between the host's confirmation and the person's answer to the
 * question. A phone that forgets its last host starts again from pairing.
 *
 * The list of paired hosts is read from native code as the pairing flow reads it, and nothing here
 * pairs: the attempt, its checks and its calls stay in `PairingFlow`. The screen of the account's
 * computers also calls native code, to read the account's list and to sign in and out, and it
 * never pairs either.
 */

import { useCallback, useEffect, useState, type ReactNode } from 'react'

import { useApp } from '../../app/state'
import { Toast } from '../../components/ui'
import type { HostRow } from '../../host/port'
import { PairingFlow } from '../../pairing/PairingFlow'
import type { MobilePlatform } from '../platform'
import { NotifyScreen, PairScreens } from './screens'
import './first-run.css'

/** The hosts this phone is paired with, or null until native code has answered once. */
function usePairedHosts(): readonly HostRow[] | null {
  const { port } = useApp()
  const [hosts, setHosts] = useState<readonly HostRow[] | null>(null)
  useEffect(() => {
    let watching = true
    let stop: (() => void) | null = null
    // The list is read once the listener is registered, so no change can fall between the two. An
    // event heard before the read answers is at least as new, so the read is let go then.
    let heard = false
    port
      .onPairing((next) => {
        heard = true
        // Records that cannot be opened say nothing of the hosts: what was known stays, and a phone
        // that knew nothing starts from pairing, which says why it cannot pair.
        if (watching) setHosts((held) => ('unavailable' in next ? (held ?? []) : next.hosts))
      })
      .then(async (unlisten) => {
        if (!watching) {
          unlisten()
          return
        }
        stop = unlisten
        const current = await port.pairingView()
        if (watching && !heard) setHosts(current.hosts)
      })
      .catch(() => {
        if (watching && !heard) setHosts((held) => held ?? [])
      })
    return () => {
      watching = false
      stop?.()
    }
  }, [port])
  return hosts
}

/** Which part of the first launch is under way, once it has begun. */
type Walk = 'idle' | 'pair' | 'notify'

/**
 * The first launch, or `children` (the application) once a host is paired and the walk is over.
 * `surface` is the phone's platform, which sets the sizes of the controls from the first screen on.
 */
export function FirstRun({
  surface,
  children
}: {
  readonly surface: MobilePlatform
  readonly children: ReactNode
}): ReactNode {
  const { toast, dismissToast } = useApp()
  const hosts = usePairedHosts()
  const [walk, setWalk] = useState<Walk>('idle')
  const unpaired = hosts !== null && hosts.length === 0
  // The walk starts the moment no host is paired, and goes on after the host confirms: the host
  // that has just been paired must not bring the application in before the question is answered. A
  // phone that forgets its host while the question is open starts the walk over.
  if (unpaired && walk !== 'pair') setWalk('pair')
  const paired = useCallback(() => {
    setWalk('notify')
  }, [])
  const answered = useCallback(() => {
    setWalk('idle')
  }, [])

  const host = hosts?.find((each) => each.in_use) ?? hosts?.[0]
  const asking = walk === 'notify' && host !== undefined
  const pairing = !asking && (walk === 'pair' || unpaired)
  const showsApplication = hosts !== null && !asking && !pairing
  // The application sets the surface for its own sake and takes it away as it goes; the first launch
  // sets it again whenever the application is not the one on screen.
  useEffect(() => {
    document.documentElement.dataset.surface = surface
    return () => {
      delete document.documentElement.dataset.surface
    }
  }, [surface, showsApplication])

  if (hosts === null) return <div className="first-run-page" aria-busy="true" />
  if (showsApplication) return children
  // The first launch draws the notices that the application draws elsewhere: a stop's words, a
  // failure of a read or a scan.
  return (
    <div className="first-run-frame">
      {asking ? (
        <NotifyScreen host={host} onDone={answered} />
      ) : (
        <PairingFlow device="phone" drawn={<PairScreens surface={surface} onPaired={paired} />} />
      )}
      <Toast message={toast} onDismiss={dismissToast} />
    </div>
  )
}
