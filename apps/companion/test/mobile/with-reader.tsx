/**
 * The places that read what waits for the person, under the one reader that the shell holds above
 * them, for a case that draws a place by itself.
 */

import type { ComponentProps, ReactNode } from 'react'

import { NeedsYouReader } from '../../src/mobile/model/needs-you-reader'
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
export function MobileSessions(props: ComponentProps<typeof SessionsPlace>): ReactNode {
  return (
    <NeedsYouReader>
      <SessionsPlace {...props} />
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
