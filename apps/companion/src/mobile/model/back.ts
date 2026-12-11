/**
 * Where the phone is, and where a way back from it leads.
 *
 * A place is a destination and, inside it, a session, the voice screen or the kept drafts. A place
 * that was opened from another remembers it, so the bar's back control, a screen's own way back and
 * the system's back all lead to where the person came from and not to one fixed list.
 */

import type { Where } from './where'

/**
 * The places. The first three are on the tab bar, under the names a person reads: Needs you,
 * Sessions and Computers. Their addresses stay as links and notifications know them. The account
 * page is not on the bar: the settings lead to it.
 */
export type Tab = 'attention' | 'sessions' | 'hosts' | 'account'

/**
 * Where the shell is: a destination, and the session open inside it when there is one, and whether
 * the settings are open over it.
 */
export interface Place {
  readonly tab: Tab
  /** Where this place was opened from, which its way back returns to. */
  readonly from?: Place
  readonly sessionId?: string
  /** The share the session is opened under, for a session that is shared with this phone. */
  readonly grantId?: string
  /** What the list that opened the session knew of it. */
  readonly where?: Where
  /** The pane the session opens on, where the way into it names one. */
  readonly pane?: 'terminal'
  /**
   * Set on the one opening that follows this phone's own applied start of a session with no window
   * of the computer's own. The session screen takes control once for it, and tells the shell when it
   * has spent the mark; the shell then takes it out of this place and out of every place it keeps.
   * It lives in memory with the place: no other way into a session sets it.
   */
  readonly startedHere?: boolean
  readonly settings?: boolean
  /** The voice screen, over the sessions list: opened from it, and left the way a session is. */
  readonly voice?: boolean
  /** The list of kept drafts, over the sessions list, and left the way the voice screen is. */
  readonly drafts?: boolean
}

/** The place a way back leads to where the place was not opened from another: the sessions list. */
const SESSIONS: Place = { tab: 'sessions' }

/** Where the way back from `place` leads. */
export function backTarget(place: Place): Place {
  return place.from ?? SESSIONS
}

/** The name of the control that leads to `target`, with how many things wait for the person. */
export function backName(target: Place, waiting: number): string {
  const where =
    target.tab === 'attention'
      ? 'Needs you'
      : target.tab === 'hosts'
        ? 'computers'
        : target.tab === 'account'
          ? 'account'
          : 'sessions'
  return waiting > 0 ? `Back to ${where}, ${String(waiting)} waiting for you` : `Back to ${where}`
}
