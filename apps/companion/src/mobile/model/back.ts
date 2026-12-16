/**
 * Where the phone is, and where a way back from it leads.
 *
 * A place is a destination and, inside it, a session, the voice screen or the kept drafts. A place
 * that was opened from another remembers it, so the bar's back control, a screen's own way back and
 * the system's back all lead to where the person came from and not to one fixed list.
 */

import type { ReadKey } from '../../host/port'
import type { Where } from './where'

/**
 * The places. The first three are on the tab bar, under the names a person reads: Needs you,
 * Sessions and Computers. Their addresses stay as links and notifications know them. The account
 * page is not on the bar: the settings lead to it.
 */
export type Tab = 'attention' | 'sessions' | 'hosts' | 'account'

/** A session and its optional share. The title and computer key are for display only. */
export interface SessionVisit {
  readonly sessionId: string
  readonly grantId?: string
  readonly where?: Where
  /** Null uses the connection feed. A switch supplies a paired reference, THIS_COMPUTER or undefined if unknown. */
  readonly visitComputerKey: string | null | undefined
}

/**
 * Where the shell is: a destination, and the session open inside it when there is one, and whether
 * the settings are open over it.
 */
export type Place = {
  readonly tab: Tab
  /** Where this place was opened from, which its way back returns to. */
  readonly from?: Place
  /** The pane the session opens on, where the way into it names one. */
  readonly pane?: 'terminal'
  readonly settings?: boolean
  /** The voice screen, over the sessions list: opened from it, and left the way a session is. */
  readonly voice?: boolean
  /** The list of kept drafts, over the sessions list, and left the way the voice screen is. */
  readonly drafts?: boolean
} & (
  | { readonly sessionId?: never; readonly grantId?: never; readonly where?: never; readonly started?: never }
  | (SessionVisit & {
      /** Only this visit on the original computer can show the creation reply. */
      readonly started?: {
        readonly number: string
        readonly environmentId: string
        readonly key: ReadKey
        readonly differentFolder: string | null
      }
    })
)

/** The place a way back leads to where the place was not opened from another: the sessions list. */
const SESSIONS: Place = { tab: 'sessions' }

/** Where the way back from `place` leads. */
export function backTarget(place: Place): Place {
  return place.from ?? SESSIONS
}

/** The name of the control that leads to `target`, with how many things wait for the person. */
export function backName(target: Place, waiting: number | null): string {
  const where =
    target.tab === 'attention'
      ? 'Needs you'
      : target.tab === 'hosts'
        ? 'computers'
        : target.tab === 'account'
          ? 'account'
          : 'sessions'
  return waiting !== null && waiting > 0
    ? `Back to ${where}, ${String(waiting)} waiting for you`
    : `Back to ${where}`
}
