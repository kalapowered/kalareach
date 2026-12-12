/**
 * The root of the phone: a first launch, then the application.
 *
 * With no host paired the phone shows only pairing, then the value to compare, then one question
 * about notifications, and then the application. No tab, no session and no inbox shows before a host
 * is paired, and none shows between the host's confirmation and the person's answer to the
 * question. A phone that forgets its last host starts again from pairing. A phone whose list of hosts
 * has not been read yet is not a phone with none: it says that the list could not be read and waits
 * for a read, and a walk that has begun is not stopped by a later read that fails.
 *
 * The list of paired hosts is read from native code as the pairing flow reads it, and nothing here
 * pairs: the attempt, its checks and its calls stay in `PairingFlow`. The screen of the account's
 * computers also calls native code, to read the account's list and to sign in and out, and it
 * never pairs either.
 */

import { useCallback, useEffect, useState, type ReactNode } from 'react'

import { useApp } from '../../app/state'
import { Toast } from '../../components/ui'
import type { HostRow, PairingUnavailable, PairingView } from '../../host/port'
import { PairingFlow } from '../../pairing/PairingFlow'
import { listUnreadWords } from '../../pairing/words'
import type { MobilePlatform } from '../platform'
import { NotifyScreen, PairScreens } from './screens'
import './first-run.css'

/**
 * What the first launch has read of the hosts this phone is paired with: null until native code has
 * answered once, `unread` while the only answers said that the list could not be read, and the list
 * once one was read.
 */
type Hosts = readonly HostRow[] | 'unread' | null

/**
 * What `held` becomes when native code answers with `next`. A list that was read stays where a later
 * answer cannot read it. An answer that says the records cannot be opened, or that the list could
 * not be read, says nothing of the hosts: where none was read before, the phone is not a phone with
 * no host, and the first launch says so and waits for a read.
 */
function afterAnswer(held: Hosts, next: PairingView | PairingUnavailable): Hosts {
  if ('unavailable' in next) return held ?? 'unread'
  if (next.hosts_known) return next.hosts
  return held ?? 'unread'
}

/** The hosts this phone is paired with, as the first launch has read them. */
function usePairedHosts(): Hosts {
  const { port } = useApp()
  const [hosts, setHosts] = useState<Hosts>(null)
  useEffect(() => {
    let watching = true
    let stop: (() => void) | null = null
    // The list is read once the listener is registered, so no change can fall between the two. The
    // events heard are counted, and the count is taken when the read begins: an event heard after
    // that is newer than the read's answer, so the answer is let go then. An event heard before the
    // read began is older, and the answer stands over it.
    let events = 0
    let began = 0
    port
      .onPairing((next) => {
        events += 1
        if (watching) setHosts((held) => afterAnswer(held, next))
      })
      .then(async (unlisten) => {
        if (!watching) {
          unlisten()
          return
        }
        stop = unlisten
        began = events
        const current = await port.pairingView()
        if (watching && events === began) setHosts((held) => afterAnswer(held, current))
      })
      .catch(() => {
        if (watching && events === began) setHosts((held) => held ?? 'unread')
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
  const read = usePairedHosts()
  // A list that was not read yet holds no host, and says that none is paired no more than the
  // hosts that it does not hold.
  const hosts = read === 'unread' ? null : read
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

  if (read === null) return <div className="first-run-page" aria-busy="true" />
  // The pairing walk has not started: no read showed that no host is paired. The view is read again
  // by itself, and the walk goes on as it does once a read succeeds.
  if (read === 'unread') {
    return (
      <main className="first-run-page">
        <div className="first-run-body">
          <p className="first-run-note" role="status" data-testid="hosts-unread">
            {listUnreadWords('phone')}
          </p>
        </div>
      </main>
    )
  }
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
