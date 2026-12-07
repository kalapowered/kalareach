/**
 * What the sessions place and the computers place say, as words and kinds, decided apart from how
 * they are drawn.
 *
 * A status is one or two words and a kind that the look gives its colour. A computer that is out of
 * contact is `offline`, which is a calm state of its own: nothing here turns it into a failure, and
 * nothing says that what ran there has stopped.
 */

import type { SessionListResult } from '@kalareach/protocol'

import type { HostContact, HostRow } from '../../host/port'
import { describeElapsed } from '../../model/attention'
import { clockTime } from '../../pairing/words'

type Summary = SessionListResult['sessions'][number]

/** The kinds of status a row or a card is drawn with. */
export type StatusKind =
  | 'needs'
  | 'working'
  | 'live'
  | 'starting'
  | 'closing'
  | 'closed'
  | 'connected'
  | 'offline'

/** One status: its words and its kind. */
export interface Status {
  readonly kind: StatusKind
  readonly words: string
}

/**
 * The status of a session of the computer in use.
 *
 * The lifecycle state gives the words a list has always had. A live session says more only where
 * the host says what its foreground is doing: an agent that is busy is Working, and one that waits
 * for an approval or for input is Needs you. A host that says nothing, or that says a shell is at
 * its prompt, leaves the session at Live, and a session that is not live never claims either.
 */
export function sessionStatus(session: Pick<Summary, 'state' | 'application_state'>): Status {
  switch (session.state) {
    case 'creating':
      return { kind: 'starting', words: 'Starting' }
    case 'closing':
      return { kind: 'closing', words: 'Closing' }
    case 'closed':
      return { kind: 'closed', words: 'Closed' }
    case 'live':
      switch (session.application_state) {
        case 'agent_busy':
          return { kind: 'working', words: 'Working' }
        case 'awaiting_input':
        case 'awaiting_approval':
          return { kind: 'needs', words: 'Needs you' }
        default:
          return { kind: 'live', words: 'Live' }
      }
  }
}

/** How many views are attached, as a row says it. */
export function viewsAttached(attachments: string): string {
  return `${attachments} ${attachments === '1' ? 'view' : 'views'} attached`
}

/** The words of a computer that is not reached: for how long when this phone knows, and no more. */
export function offlineWords(contact: HostContact | null | undefined, nowMs: number): string {
  return contact?.state === 'out_of_contact'
    ? `Offline for ${describeElapsed(nowMs - contact.since_ms)}`
    : 'Offline'
}

/**
 * How a computer stands, from what this phone holds: the connection's contact with it, whether the
 * paired-host list says it is in contact, and whether the connection to the computer in use is up.
 * A computer that nothing has been heard of has no state, and no word is drawn for it.
 */
export function computerState(input: {
  readonly inUse: boolean
  readonly connected: boolean | null | undefined
  readonly inContact: boolean | null
  readonly contact: HostContact | null | undefined
  readonly nowMs: number
}): Status | null {
  if (input.contact?.state === 'out_of_contact') {
    return { kind: 'offline', words: offlineWords(input.contact, input.nowMs) }
  }
  if (input.inUse && input.connected === true) return { kind: 'connected', words: 'Connected' }
  if (input.inUse && input.connected === false) return { kind: 'offline', words: 'Offline' }
  if (input.inContact === true) return { kind: 'connected', words: 'Connected' }
  if (input.inContact === false) return { kind: 'offline', words: 'Offline' }
  return null
}

/** What a computer's operating system is called, as a person says it. */
export function systemName(os: string): string {
  switch (os.toLowerCase()) {
    case 'macos':
    case 'darwin':
      return 'macOS'
    case 'linux':
      return 'Linux'
    case 'windows':
      return 'Windows'
    default:
      return os
  }
}

/** How many sessions, as a card says it. */
export function sessionCount(count: number | string): string {
  const text = String(count)
  return `${text} ${text === '1' ? 'session' : 'sessions'}`
}

/** What this phone may do on a computer, in the words of its details. */
export function accessWords(host: Pick<HostRow, 'owner' | 'authority' | 'grant_expires_at_ms'>): string {
  if (host.owner) return 'Owner'
  const until = host.grant_expires_at_ms === null ? '' : ` until ${clockTime(host.grant_expires_at_ms)}`
  return `Can ${host.authority}${until}`
}
