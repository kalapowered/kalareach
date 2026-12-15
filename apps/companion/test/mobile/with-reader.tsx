/**
 * The places that read what waits for the person, under the one reader that the shell holds above
 * them, for a case that draws a place by itself.
 */

import { useEffect, useRef, useState, type ComponentProps, type ReactNode } from 'react'

import { useApp } from '../../src/app/state'
import { NeedsYouReader } from '../../src/mobile/model/needs-you-reader'
import type { StartList } from '../../src/mobile/places/new-session'
import { Inbox as InboxPlace } from '../../src/mobile/views/Inbox'
import { MobileHosts as HostsPlace, MobileSessions as SessionsPlace } from '../../src/mobile/views/Places'

/** The place 'Needs you'. */
export function Inbox(props: ComponentProps<typeof InboxPlace>): ReactNode {
  return (
    <NeedsYouReader>
      <InboxPlace {...props} />
    </NeedsYouReader>
  )
}

/** The place 'Sessions'. */
export function MobileSessions(props: Omit<ComponentProps<typeof SessionsPlace>, 'currentList'>): ReactNode {
  const currentList = useRef<StartList | null>(null)
  return (
    <NeedsYouReader>
      <SessionsPlace {...props} currentList={currentList} />
    </NeedsYouReader>
  )
}

/**
 * The place 'Sessions' as the shell hands it the connection: whether a host is reached and which
 * environment it is, taken from the port's own feed as each state says it, and null before the first.
 * A case that drives the stand-in by what native code gives in one revision draws the place this way,
 * not with a `connected` prop that the stand-in's state would contradict.
 */
export function MobileSessionsOnPort(
  props: Omit<ComponentProps<typeof SessionsPlace>, 'connected' | 'environmentId' | 'currentList'>
): ReactNode {
  const { port } = useApp()
  const [held, setHeld] = useState<{ readonly connected: boolean; readonly environmentId: string | null } | null>(null)
  useEffect(
    () =>
      port.watchConnection(
        (state) => {
          setHeld({ connected: state.connected, environmentId: state.environment_id })
        },
        () => undefined
      ),
    [port]
  )
  return (
    // The attribute says what the place was handed, so a case can wait for the first state to be taken in.
    <div data-connection={String(held?.connected ?? null)}>
      <MobileSessions {...props} connected={held?.connected ?? null} environmentId={held?.environmentId ?? null} />
    </div>
  )
}

/** The place 'Computers'. */
export function MobileHosts(props: ComponentProps<typeof HostsPlace>): ReactNode {
  return (
    <NeedsYouReader>
      <HostsPlace {...props} />
    </NeedsYouReader>
  )
}
