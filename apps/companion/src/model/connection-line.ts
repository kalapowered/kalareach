/**
 * What the line that says why there is no connection says, for the desktop's top bar and the phone's.
 *
 * Both lines show the connection's reason in the words native code gave it. While a try to reach the
 * host has run long, native code marks the state instead, and the line says the application is still
 * trying, which is true of the whole try; the reason it held before describes a try that is over.
 * One function holds both sentences, so the two lines can never say different things.
 */

import type { ConnectionState, StillReaching, VersionFit } from '../host/port'
import { nameWords } from './sharing'

/** What the line says when nothing says why there is no connection. */
const NO_REASON = 'Offline'

/** The sentence for a slow try, by the host it is for. */
export function stillReachingWords(host: StillReaching): string {
  switch (host) {
    case 'paired':
      return 'Still trying to reach your computer'
    case 'local':
      return 'Still trying to reach this computer'
    default: {
      // A third kind of host is a compile error here, not a line that says nothing.
      const unknown: never = host
      return unknown
    }
  }
}

/**
 * The title of the line for a computer that answered and whose answer this application could not
 * read. Every place that says it, the lists and the two bars, builds it from this one sentence; the
 * bars put the computer's name through the page's rule for a name first. Where the two releases
 * explain it the title names the one fit; where they do not, it says
 * that the computer answered and could not be read. It names the computer and says no more.
 */
export function unreadTitle(name: string, fit: VersionFit | null): string {
  switch (fit) {
    case 'older':
      return `${name} needs a KalaReach update.`
    case 'newer':
      return `${name} has a newer KalaReach than this app.`
    case null:
      return `Could not read ${name}'s answer.`
    default: {
      // A third fit is a compile error here, not a title that says nothing.
      const unknown: never = fit
      return unknown
    }
  }
}

/**
 * The host in use when it answered and this application could not read the answer, as the two bars
 * name it. It is no loss and no connection: the bar says the title of the line of the lists and never
 * says the lost line. The desktop bar says it in the form it has for a computer that is there; the
 * phone bar, which draws nothing for such a computer, says it as plain words with no dot.
 */
export interface UnreadAnswer {
  readonly name: string
  readonly fit: VersionFit | null
}

/**
 * Whether the host in use answered and could not be read, from the connection's latest state: only
 * where no connection is held, since a held connection says what it has, and only for the contact
 * `unread`. The host's name is another machine's text in a sentence about which machine this is, so
 * it goes through the page's rule for a name; a host that has none reads as the bar's own words.
 */
export function unreadAnswerOf(state: Pick<ConnectionState, 'connected' | 'contact' | 'host'>): UnreadAnswer | null {
  if (state.connected || state.contact.state !== 'unread') return null
  const named = state.host?.kind === 'paired' ? nameWords(state.host.name).trim() : ''
  const name = state.host?.kind === 'local' ? 'This machine' : named === '' ? 'Your host' : named
  return { name, fit: state.contact.version_fit ?? null }
}

/** What a bar says of a host that answered and whose answer could not be read: the one title. */
export function unreadLine(unread: UnreadAnswer): string {
  return unreadTitle(unread.name, unread.fit)
}

/** The part of a connection state that decides what the line says when there is no connection. */
export interface LostConnection {
  readonly reason: string | null
  readonly reaching: StillReaching | null
}

/**
 * The line for a connection that is not live: the words, and whether they are the slow try's. A line
 * that shows the slow try's words has no title, since the title would say them twice; every other line
 * keeps the reason whole there.
 */
export function lostLine(connection: LostConnection): { readonly words: string; readonly marked: boolean } {
  if (connection.reaching !== null) {
    return { words: stillReachingWords(connection.reaching), marked: true }
  }
  return { words: connection.reason ?? NO_REASON, marked: false }
}
