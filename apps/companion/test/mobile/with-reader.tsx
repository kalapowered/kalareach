/**
 * The places that read what waits for the person, under the one reader that the shell holds above
 * them, for a case that draws a place by itself.
 */

import { useRef, type ComponentProps, type ReactNode } from 'react'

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

/** The place 'Computers'. */
export function MobileHosts(props: ComponentProps<typeof HostsPlace>): ReactNode {
  return (
    <NeedsYouReader>
      <HostsPlace {...props} />
    </NeedsYouReader>
  )
}
