/**
 * The terminal view's one status line. Several facts can have something to say about the view; the
 * line says the first that holds, in a fixed order, so a person reads the most important one and the
 * rest wait in the tray. While the program's field has the focus, input that did not reach the
 * program stands above how the view is presented: the person who types needs to know that first.
 * What a person is composing is not a fact of this line: it stands beside it and changes nothing in it.
 */

/** What each fact says, in words, or null where it does not hold now. */
export interface StatusFacts {
  /** The host is out of contact, with when this phone first saw it (see `lostWords`). */
  readonly lost: string | null
  /** The session's connection limit, in its own words. */
  readonly limit: string | null
  /** This session does not let this device type. */
  readonly cannotType: string | null
  /** Why this device's control last ended: a reason, never a holder. */
  readonly ended: string | null
  /** How the view is presented, while it is not shown directly. */
  readonly presentation: string | null
  /** Why an input did not reach the program. */
  readonly unsent: string | null
  /** A message that is held, or whose outcome nobody knows, which stands in the conversation. */
  readonly waiting: string | null
  /** Whether the program's field has the focus. */
  readonly typing: boolean
}

export type StatusTier = 'lost' | 'limit' | 'cannot-type' | 'ended' | 'unsent' | 'presentation' | 'waiting'

export interface StatusLine {
  readonly tier: StatusTier
  readonly words: string
}

/**
 * The tiers in the order they are read, and the order while the program's field has the focus. A held
 * message comes before how the view is presented, which only advises: a person who types to the
 * program needs to know where an earlier message stands first.
 */
const ORDER: readonly StatusTier[] = ['lost', 'limit', 'cannot-type', 'ended', 'waiting', 'presentation', 'unsent']
const TYPING_ORDER: readonly StatusTier[] = ['lost', 'limit', 'cannot-type', 'ended', 'unsent', 'waiting', 'presentation']

function wordsOf(facts: StatusFacts, tier: StatusTier): string | null {
  switch (tier) {
    case 'lost':
      return facts.lost
    case 'limit':
      return facts.limit
    case 'cannot-type':
      return facts.cannotType
    case 'ended':
      return facts.ended
    case 'presentation':
      return facts.presentation
    case 'unsent':
      return facts.unsent
    case 'waiting':
      return facts.waiting
  }
}

/** The line that the facts give: the first tier that holds, or null where nothing needs saying. */
export function statusLineOf(facts: StatusFacts): StatusLine | null {
  for (const tier of facts.typing ? TYPING_ORDER : ORDER) {
    const words = wordsOf(facts, tier)
    if (words !== null && words !== '') return { tier, words }
  }
  return null
}

/**
 * When this phone first saw the host out of contact: the time of the first answer that said so, kept through
 * the answers that say the same, and forgotten once the host is in contact again.
 */
export function lostSinceOf(
  was: { readonly connected: boolean; readonly lostSince: number | null } | null,
  connected: boolean,
  now: number
): number | null {
  if (connected) return null
  return was !== null && !was.connected && was.lostSince !== null ? was.lostSince : now
}

/** The time of day as a person reads it on this phone: hours and minutes. */
export function hourAndMinute(at: number): string {
  return new Date(at).toLocaleTimeString(undefined, { hour: '2-digit', minute: '2-digit' })
}

/**
 * What the line says while the host is out of contact: that this phone is trying to reach it, since the time of its
 * own clock when it first saw the loss. The time is not when the loss began (the app may have opened out of contact),
 * and the phone itself may be the side with no network, so the words claim neither. Where nothing has recorded that
 * time, none is said.
 */
export function lostWords(since: number | null, format: (at: number) => string = hourAndMinute): string {
  if (since === null) return 'Your computer is out of contact.'
  return `Trying to reach your computer since ${format(since)}.`
}
