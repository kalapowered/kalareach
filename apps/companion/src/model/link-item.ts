/**
 * What the page says of a quiet item that asks this phone to open a link, and how it draws the facts
 * that native code gives for it.
 *
 * The page never holds the address. It draws the host, with the registrable domain marked from the span
 * the facts give (it never works out a domain itself), the port when there is one, and the path's
 * shortened form. A refusal carries its kind alone, so the page says one sentence for the item and,
 * where it helps, one for the kind. Nothing here reads an address from a refusal.
 */

import type { LinkFacts, LinkRefusalKind } from '../host/port'

/** What the sheet says of an item that was opened or ended: the item has left. */
export const OPENED = 'Opened.'
export const DISMISSED = 'Dismissed.'
export const NO_LONGER_WAITING = 'This request is no longer waiting.'

/** The one sentence for an address that this phone does not open. */
export const CANNOT_OPEN = 'This address cannot be opened here.'

/** What stands under an item that was opened while the computer's end of it is not confirmed. */
export const OPENED_NOT_ENDED = 'Opened. The computer may still list it.'

/** The sentence under a link that changed on the computer: it is read again. */
export const CHANGED = 'This link changed. Check it again.'

/** The refusals of the address itself. The item is drawn with no control that opens it. */
const ADDRESS_KINDS = [
  'not_https',
  'bytes_outside_the_set',
  'unparsable',
  'credentials',
  'bad_label',
  'trailing_dot',
  'ip_address',
  'punycode',
  'unknown_suffix',
  'no_registrable_domain',
  'own_callback'
] as const

type AddressKind = (typeof ADDRESS_KINDS)[number]

/** The second sentence for the kinds where it helps a person, in plain words. */
const REASON: Partial<Record<AddressKind, string>> = {
  not_https: 'It is not secure.',
  bytes_outside_the_set: 'It is not a web address.',
  unparsable: 'It is not a web address.',
  ip_address: 'It names no known site.',
  unknown_suffix: 'It names no known site.',
  no_registrable_domain: 'It names no known site.'
}

/** Words for the refusals that are about the item's state or an open that did not happen. */
const OTHER_WORDS: Record<Exclude<LinkRefusalKind, AddressKind>, string> = {
  no_address: NO_LONGER_WAITING,
  ended: NO_LONGER_WAITING,
  not_an_item: NO_LONGER_WAITING,
  changed: CHANGED,
  mismatch: CHANGED,
  unreachable: 'The computer cannot be reached.',
  busy: 'This is already opening.',
  no_browser: 'This phone has no default browser.',
  hand_off_failed: 'This phone could not open it.',
  not_built: 'This phone cannot open links yet.'
}

/** Whether a refusal is of the address itself: the item stays, as plain words, with Dismiss. */
export function isAddressRefusal(kind: LinkRefusalKind): kind is AddressKind {
  return (ADDRESS_KINDS as readonly string[]).includes(kind)
}

/** What the sheet says for a refusal: one sentence, and a second where the kind helps. */
export function refusalWords(kind: LinkRefusalKind): string {
  if (!isAddressRefusal(kind)) return OTHER_WORDS[kind]
  const reason = REASON[kind]
  return reason === undefined ? CANNOT_OPEN : `${CANNOT_OPEN} ${reason}`
}

/** What follows a refusal: the item has gone, the facts are read again, or the item stays as it is. */
export function afterRefusal(kind: LinkRefusalKind): 'gone' | 'again' | 'stays' {
  if (kind === 'ended' || kind === 'no_address' || kind === 'not_an_item') return 'gone'
  if (kind === 'changed' || kind === 'mismatch') return 'again'
  return 'stays'
}

/** The host split at the registrable domain that the facts mark. */
export interface HostParts {
  readonly before: string
  readonly domain: string
  readonly after: string
}

/** The line as the page composes it from the parts it draws: the host, the port when there is one, the path. */
function composed(facts: LinkFacts): string {
  return `${facts.host}${facts.port === null ? '' : `:${String(facts.port)}`}${facts.path}`
}

/**
 * The host split at the span the facts mark, or null where the facts cannot be drawn whole: a span that
 * is not inside the host, or a line that is not the one the page draws from the parts. The page opens
 * only what it draws, so a fact that disagrees with itself offers no Open.
 */
export function hostParts(facts: LinkFacts): HostParts | null {
  const { host, domain_start: start, domain_end: end } = facts
  if (!Number.isInteger(start) || !Number.isInteger(end) || start < 0 || end <= start || end > host.length) return null
  if (facts.drawn !== composed(facts)) return null
  return { before: host.slice(0, start), domain: host.slice(start, end), after: host.slice(end) }
}
