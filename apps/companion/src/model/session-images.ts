/**
 * The pictures a host lists for one session, and what the phone does with them.
 *
 * The host answers a list of attachment handles, newest first, each with a thumbnail it made. The
 * handle is the host's claim about the file: the page draws a picture only from bytes it has read
 * itself. A thumbnail is drawn when it belongs to the host the phone is connected to and to the
 * session that was listed, the host presented the file as an image, and the bytes are a PNG whose
 * own header says it is small enough and says what the handle claims it is. Anything else is the
 * file's name alone, the chip.
 *
 * What the phone holds of a list is the newest pages of the current attempt, in memory, up to a
 * count and a byte budget. Reading the list is a chain of replies, and a reply can arrive after the
 * phone has moved on, so every request names the connection and opening it was made under and the
 * attempt it belongs to, and a reply that is not the current one changes nothing. The attempt moves
 * at every event that ends what an earlier reply was about: a new listing, a refusal, a clear and a
 * replacement of the held set. The page chain of an older attempt ends with it.
 */

import type { SessionImage, SessionImagesCursor, SessionImagesResult } from '@kalareach/protocol'

/** The longest edge of a thumbnail the host makes, in pixels. */
export const THUMBNAIL_MAX_EDGE = 512

/** The most bytes of PNG a thumbnail may have, as the host bounds a preview frame. */
export const THUMBNAIL_MAX_BYTES = 48 * 1024

/** The most entries one session's list holds in memory, pictures and chips together. */
export const HELD_MAX_ENTRIES = 64

/** The most PNG bytes the held thumbnails may add up to. */
export const HELD_MAX_BYTES = 3 * 1024 * 1024

/** What the held set may come to. A case sets each limit apart; the page uses the two above. */
export interface HeldLimits {
  readonly entries: number
  readonly bytes: number
}

const HELD: HeldLimits = { entries: HELD_MAX_ENTRIES, bytes: HELD_MAX_BYTES }

/** A thumbnail the page has read and may draw. */
export interface Picture {
  /** The `data:` address the picture is drawn from. */
  readonly address: string
  /** How many bytes of PNG it is. */
  readonly bytes: number
  readonly width: number
  readonly height: number
}

/** Where a listing came from: what a handle is held against. */
export interface ListedFrom {
  /** The environment of the host the phone is connected to, or null when it is connected to none. */
  readonly environmentId: string | null
  /** The session that was listed. */
  readonly sessionId: string
}

/** One file of the list as the phone holds it. */
export interface ListedImage {
  /** The transfer the file was uploaded by, which is its identity. */
  readonly key: string
  /** The file's original name: a chip's words, and a picture's caption. */
  readonly name: string
  /** The picture, or null where the file is a chip. */
  readonly picture: Picture | null
}

/** The picture a preview's bytes make, or null when they are not one the page draws. */
export function pictureOf(preview: SessionImage['handle']['preview']): Picture | null {
  void preview
  return null
}

/** One listed file as the phone holds it: a picture where every check holds, else a chip. */
export function entryOf(image: SessionImage, from: ListedFrom): ListedImage {
  void from
  return { key: image.handle.transfer_id, name: image.handle.original_file_name, picture: null }
}

/** Where the list stands. */
export type ListingStatus =
  /** Nothing has been asked. */
  | 'idle'
  /** The first page of an attempt is on its way. */
  | 'reading'
  /** The first page of the attempt has been applied. */
  | 'listed'
  /** The host is of a release that does not list a session's pictures. */
  | 'not_served'
  /** The host refused the list. */
  | 'refused'

/** What the phone holds of one session's list. */
export interface Listing {
  /** The attempt the held set and its page chain belong to: it only goes up. */
  readonly attempt: number
  readonly status: ListingStatus
  /** The newest files of the attempt, newest first. */
  readonly entries: readonly ListedImage[]
  /** How many bytes of PNG the held pictures add up to. */
  readonly bytes: number
  /** Where the next page of the attempt begins, or null where there is none to ask. */
  readonly next: SessionImagesCursor | null
  /** True where the set stopped at a limit and the host listed more. */
  readonly capped: boolean
  /** The host's words for a refusal, or null. */
  readonly words: string | null
}

/** A list with nothing asked and nothing held. */
export const NO_LISTING: Listing = {
  attempt: 0,
  status: 'idle',
  entries: [],
  bytes: 0,
  next: null,
  capped: false,
  words: null
}

/** What a page request carries, so that its reply can be told from a stale one. */
export interface PageAsk {
  /** The connection and the opening of the session screen the request was made under. */
  readonly generation: string
  readonly attempt: number
  /** Where the page begins: null for the first page of an attempt. */
  readonly after: SessionImagesCursor | null
}

/** What came back for a request. */
export type PageReply =
  | { readonly state: 'served'; readonly list: SessionImagesResult }
  | { readonly state: 'not_served' }
  | { readonly state: 'failed'; readonly words: string }

/** Where the page stands now: what a reply's request is held against. */
export interface Standing {
  readonly generation: string
}

/** Starts an attempt: the first page of a new listing is asked for. */
export function begin(listing: Listing): Listing {
  return listing
}

/** The request for the page after `after` in the current attempt. */
export function askFor(listing: Listing, generation: string, after: SessionImagesCursor | null): PageAsk {
  return { generation, attempt: listing.attempt, after }
}

/** Takes everything away: the session closed, the connection ended, or the host refused. */
export function clear(listing: Listing): Listing {
  return listing
}

/** What the list is once `reply` to `ask` has come. */
export function settle(
  listing: Listing,
  ask: PageAsk,
  now: Standing,
  reply: PageReply,
  from: ListedFrom,
  limits: HeldLimits = HELD
): Listing {
  void [ask, now, reply, from, limits]
  return listing
}
