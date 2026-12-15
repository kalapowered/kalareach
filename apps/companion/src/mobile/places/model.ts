/**
 * What the sessions place and the computers place say, as words and kinds, decided apart from how
 * they are drawn.
 *
 * A status is one or two words and a kind that the look gives its colour. A computer that is out of
 * contact is `offline`, which is a calm state of its own: nothing here turns it into a failure, and
 * nothing says that what ran there has stopped.
 */

import type { SessionListResult } from '@kalareach/protocol'

import { failureMessage, type HostContact, type HostRow, type VersionFit } from '../../host/port'
import { describeElapsed } from '../../model/attention'
import { unreadTitle } from '../../model/connection-line'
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
  | 'refused'
  | 'offline'

/**
 * One status: its kind, which the look gives its colour, and its words. A state that is the usual
 * one has no words and draws no pill.
 */
export interface Status {
  readonly kind: StatusKind
  readonly words: string | null
}

/**
 * The status of a session of the computer in use.
 *
 * A pill says one plain state or nothing. A live session says more only where the host says what its
 * foreground is doing: an agent that is busy is Working, and one that waits for an approval or for
 * input is Needs you. A session that is merely open, one that is starting and one that is closing
 * have no pill, and a session that is not live never claims either state.
 */
export function sessionStatus(session: Pick<Summary, 'state' | 'application_state'>): Status {
  switch (session.state) {
    case 'creating':
      return { kind: 'starting', words: null }
    case 'closing':
      return { kind: 'closing', words: null }
    case 'closed':
      return { kind: 'closed', words: 'Ended' }
    case 'live':
      switch (session.application_state) {
        case 'agent_busy':
          return { kind: 'working', words: 'Working' }
        case 'awaiting_input':
        case 'awaiting_approval':
          return { kind: 'needs', words: 'Needs you' }
        default:
          return { kind: 'live', words: null }
      }
  }
}

/** How many screens a session is open on, as a row says it; a session open on none says nothing of it. */
export function viewsAttached(attachments: string): string | null {
  if (attachments === '0') return null
  return `Open on ${attachments} ${attachments === '1' ? 'screen' : 'screens'}`
}

/** The words of a computer that is not reached: for how long when this phone knows, and no more. */
export function offlineWords(contact: HostContact | null | undefined, nowMs: number): string {
  return contact?.state === 'out_of_contact'
    ? `Offline for ${describeElapsed(nowMs - contact.since_ms)}`
    : 'Offline'
}

/**
 * How a computer stands, from what this phone holds of it.
 *
 * `live` says that the connection is to this very computer, and only then are the connection's
 * facts its own: a connection to another computer says nothing of it. Offline is said only where a
 * loss of contact is known, never for a connection that is still being made; a computer that
 * answered and refused is Refused, never Connected; and a computer that nothing has been heard of
 * has no state, so no word is drawn for it.
 */
export function computerState(input: {
  readonly live: boolean
  readonly connected: boolean | null | undefined
  readonly contact: HostContact | null | undefined
  readonly row: Pick<HostRow, 'in_contact' | 'refusal'> | null
  readonly nowMs: number
}): Status | null {
  const { contact, row } = input
  if (contact?.state === 'out_of_contact') {
    return { kind: 'offline', words: offlineWords(contact, input.nowMs) }
  }
  if (contact?.state === 'refused') return { kind: 'refused', words: 'Refused' }
  // A computer that answered and whose answer could not be read is neither lost nor connected, and
  // nothing the pairing list holds of it changes that: it has no state of its own to draw.
  if (contact?.state === 'unread') return null
  if (input.live) {
    return contact?.state === 'in_contact' || input.connected === true
      ? { kind: 'connected', words: null }
      : null
  }
  // A computer the connection is not to: the pairing list says what native code last saw of it.
  if (row?.refusal !== undefined) return { kind: 'refused', words: 'Refused' }
  if (row?.in_contact === false) return { kind: 'offline', words: 'Offline' }
  if (row?.in_contact === true) return { kind: 'connected', words: null }
  return null
}

/** The host's own words for a refusal, where one is held of a computer; null when it said none. */
export function refusalLine(
  contact: HostContact | null | undefined,
  row: Pick<HostRow, 'refusal'> | null
): string | null {
  if (contact?.state === 'refused') return failureMessage(contact.refusal)
  return row?.refusal ?? null
}

/**
 * The line for a computer that answered and whose answer this application could not read, which names
 * the computer. Where the two releases explain it, it names the one act that cures it. Where they do
 * not, the computer answered and that is all that is known, so the line says that and asks nothing.
 *
 * The computer's KalaReach is older than this app needs: its owner updates that computer, and anyone
 * else asks the owner. Ownership is known only from a row that was read: the title shows at once, and
 * where the list holds this computer's row the line names that row's act. While the paired list is
 * still being read, and where it is unavailable or holds no row for this computer, the line is its
 * title alone. The owner's command says by itself when no release is out, so that act says
 * nothing of it. The computer's is newer: this app is updated, whoever holds it, so that line never
 * waits for the list. A store says nothing of an update that is not out yet, so this act says it.
 */
export function unreadWords(
  name: string,
  fit: VersionFit | null,
  reference: string | null,
  computers: readonly HostRow[] | 'unavailable' | null
): { readonly title: string; readonly detail: string | null } {
  const title = unreadTitle(name, fit)
  if (fit === null) return { title, detail: null }
  if (fit === 'newer') return { title, detail: 'Update this app when its update is out.' }
  const row =
    computers === null || computers === 'unavailable' || reference === null
      ? undefined
      : computers.find((each) => each.reference === reference)
  if (row === undefined) return { title, detail: null }
  return { title, detail: row.owner ? 'Run kr host update there.' : 'Ask its owner.' }
}

/**
 * Whether this phone is still reaching a computer: the connection is to it, no session is up, and
 * nothing has ended the try. That is no loss and no refusal, and no pill says either.
 */
export function stillReaching(
  live: boolean,
  connected: boolean | null | undefined,
  contact: HostContact | null | undefined
): boolean {
  return live && connected !== true && (contact === null || contact === undefined || contact.state === 'unknown')
}

/** Show the shortest whole groups that distinguish computers with the same name. */
export function markNote(
  host: Pick<HostRow, 'name' | 'mark'>,
  paired: readonly Pick<HostRow, 'name' | 'mark'>[]
): string | null {
  const name = host.name.trim().toLowerCase()
  const same = paired.filter((each) => each.name.trim().toLowerCase() === name)
  if (same.length < 2) return null
  const groups = host.mark.split('-')
  for (let count = 1; count < groups.length; count += 1) {
    const prefix = groups.slice(0, count).join('-')
    if (same.filter((row) => row.mark.startsWith(prefix)).length === 1) return prefix
  }
  return host.mark
}

/** When the list was read, in the one quiet line that says so. */
export function listReadWords(ageMs: number): string {
  return `The list was read ${describeElapsed(ageMs)} ago.`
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
