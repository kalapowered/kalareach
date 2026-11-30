/**
 * The pictures a host lists for one session, and what the phone does with them.
 *
 * The host answers a list of attachment handles, newest first, each with a thumbnail it made. The
 * handle is the host's claim about the file: the page draws a picture only from bytes it has read
 * itself. A thumbnail is drawn when it belongs to the host the phone is connected to and to the
 * session that was listed, the host presented the file as an image, and the bytes are a whole PNG
 * file whose own header says it is small enough and says what the handle claims it is. Anything else
 * is the file's name alone, the chip, with the reason the page has for it. A picture the platform
 * then cannot decode becomes a chip as well, and stays one while the host lists that file with the
 * same thumbnail.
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

/** The first eight bytes of every PNG file. */
const PNG_SIGNATURE = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]

/**
 * The most characters of thumbnail text the page decodes at all, which bounds the work of a host
 * that sends more. The size a picture may have is judged on the bytes.
 */
const THUMBNAIL_MAX_TEXT = THUMBNAIL_MAX_BYTES * 2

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

/** Why a file is shown as its name alone. */
export type ChipReason =
  /** The handle belongs to another host or another session than the one listed. */
  | 'another-session'
  /** The host did not present the file as an image. */
  | 'not-an-image'
  /** The host made no preview of it. */
  | 'no-preview'
  /** The thumbnail is not a PNG file: its text, its signature or its header is not one. */
  | 'not-a-png'
  /** The thumbnail is over the bytes or the edge a thumbnail may have. */
  | 'too-large'
  /** The header says another size than the preview claims. */
  | 'size-differs'
  /** The file is cut or changed, or the platform could not decode it. */
  | 'not-shown'

/** What a thumbnail comes to: the picture the page draws, or the reason it does not. */
export type Checked =
  | { readonly picture: Picture; readonly reason: null }
  | { readonly picture: null; readonly reason: ChipReason }

/** One file of the list as the phone holds it: its name, and a picture or the reason for a chip. */
export type ListedImage = {
  /** The transfer the file was uploaded by, which is its identity. */
  readonly key: string
  /** The file's original name: a chip's words, and a picture's caption. */
  readonly name: string
} & Checked

const refused = (reason: ChipReason): Checked => ({ picture: null, reason })

/** Unpadded base64url as the padded base64 an address and `atob` take. */
function padded(text: string): string {
  const standard = text.replaceAll('-', '+').replaceAll('_', '/')
  return standard + '='.repeat((4 - (standard.length % 4)) % 4)
}

/** The bytes of unpadded base64url text, or null when the text is not that. */
function bytesOf(text: string): Uint8Array | null {
  if (text.length === 0 || !/^[A-Za-z0-9_-]+$/.test(text)) return null
  if (text.length % 4 === 1) return null
  try {
    return Uint8Array.from(atob(padded(text)), (character) => character.charCodeAt(0))
  } catch {
    return null
  }
}

/** The unsigned 32-bit number written big-endian at `at`. */
function word(bytes: Uint8Array, at: number): number {
  return new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength).getUint32(at)
}

const CRC_TABLE = Array.from({ length: 256 }, (_, n) => {
  let c = n
  for (let k = 0; k < 8; k += 1) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1
  return c >>> 0
})

/** The CRC-32 a PNG chunk is written with. */
function crc32(bytes: Uint8Array): number {
  let c = 0xffffffff
  for (const byte of bytes) c = (CRC_TABLE[(c ^ byte) & 0xff] ?? 0) ^ (c >>> 8)
  return (c ^ 0xffffffff) >>> 0
}

/**
 * Whether `bytes` is a PNG file as the host wrote it: every chunk after the signature is complete
 * and its checksum holds, there is image data, and the end chunk closes the file with nothing after
 * it. The platform draws what it can of a file that is cut or changed and says nothing of the rest,
 * so a file the host did not write whole is not left to it.
 */
function whole(bytes: Uint8Array): boolean {
  let at = PNG_SIGNATURE.length
  let data = false
  while (at + 12 <= bytes.length) {
    const length = word(bytes, at)
    const end = at + 12 + length
    if (end > bytes.length) return false
    if (crc32(bytes.subarray(at + 4, at + 8 + length)) !== word(bytes, at + 8 + length)) return false
    const name = String.fromCharCode(...bytes.subarray(at + 4, at + 8))
    if (name === 'IDAT') data = true
    if (name === 'IEND') return data && length === 0 && end === bytes.length
    at = end
  }
  return false
}

/**
 * What a preview's thumbnail comes to: the picture it makes, or why the page does not draw it.
 *
 * The preview's own fields are the host's claims. The width and height the page draws by are read
 * from the PNG's header, must be between 1 and the longest edge, and must be the numbers the
 * preview says. The text must be unpadded base64url, and the file it holds must be whole.
 */
export function checkThumbnail(preview: SessionImage['handle']['preview']): Checked {
  if (preview === null) return refused('no-preview')
  if (preview.thumbnail.length > THUMBNAIL_MAX_TEXT) return refused('too-large')
  const bytes = bytesOf(preview.thumbnail)
  if (bytes === null) return refused('not-a-png')
  if (bytes.length > THUMBNAIL_MAX_BYTES) return refused('too-large')
  // Eight bytes of signature, the header chunk's length and name, its 13 bytes and its checksum.
  if (bytes.length < 33) return refused('not-a-png')
  if (!PNG_SIGNATURE.every((expected, index) => bytes[index] === expected)) return refused('not-a-png')
  if (word(bytes, 8) !== 13) return refused('not-a-png')
  if (String.fromCharCode(...bytes.subarray(12, 16)) !== 'IHDR') return refused('not-a-png')
  const width = word(bytes, 16)
  const height = word(bytes, 20)
  if (width < 1 || height < 1) return refused('not-a-png')
  if (width > THUMBNAIL_MAX_EDGE || height > THUMBNAIL_MAX_EDGE) return refused('too-large')
  if (preview.width !== String(width) || preview.height !== String(height)) {
    return refused('size-differs')
  }
  if (!whole(bytes)) return refused('not-shown')
  return {
    picture: {
      address: `data:image/png;base64,${padded(preview.thumbnail)}`,
      bytes: bytes.length,
      width,
      height
    },
    reason: null
  }
}

/** One listed file as the phone holds it: a picture where every check holds, else a chip. */
export function entryOf(image: SessionImage, from: ListedFrom): ListedImage {
  const handle = image.handle
  const key = handle.transfer_id
  const name = handle.original_file_name
  if (from.environmentId === null || handle.environment_id !== from.environmentId) {
    return { key, name, ...refused('another-session') }
  }
  if (handle.session_id !== from.sessionId) return { key, name, ...refused('another-session') }
  if (!handle.presented_as_image) return { key, name, ...refused('not-an-image') }
  return { key, name, ...checkThumbnail(handle.preview) }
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
  /**
   * The address each file's picture was drawn from when the platform could not decode it, by the
   * file's key. A page that gives the same address is the same picture and shows the name alone; one
   * that gives another address draws it. It goes with the set it belongs to: a clear forgets it.
   */
  readonly undecoded: ReadonlyMap<string, string>
}

/** A list with nothing asked and nothing held. */
export const NO_LISTING: Listing = {
  attempt: 0,
  status: 'idle',
  entries: [],
  bytes: 0,
  next: null,
  capped: false,
  words: null,
  undecoded: new Map()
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

/**
 * Starts an attempt: the first page of a new listing is asked for. The set held stays until that
 * page replaces it or a refusal clears it, and every request of an earlier attempt is stale from
 * here on.
 */
export function begin(listing: Listing): Listing {
  return {
    ...listing,
    attempt: listing.attempt + 1,
    status: 'reading',
    next: null,
    capped: false,
    words: null
  }
}

/** The request for the page after `after` in the current attempt. */
export function askFor(
  listing: Listing,
  generation: string,
  after: SessionImagesCursor | null
): PageAsk {
  return { generation, attempt: listing.attempt, after }
}

/** Takes everything away: the session closed, the connection ended, or the host refused. */
export function clear(listing: Listing): Listing {
  return { ...NO_LISTING, attempt: listing.attempt + 1 }
}

/** Where a picture was drawn: what a decoding failure is held against. */
export interface Drawn {
  readonly generation: string
  /** The address the picture was drawn from. */
  readonly address: string
}

/**
 * The platform could not decode the picture of `key`: it is its name alone from here on, and the
 * bytes it held are free. The failure comes after the picture was drawn, so it is held to what it
 * names: a picture drawn under another connection or opening, or from an address the set no longer
 * holds for the key, says nothing of what is held now. The address is remembered, so that a page that
 * gives the same one, whatever attempt it is of, does not draw the picture again.
 */
export function undraw(listing: Listing, drawn: Drawn, now: Standing, key: string): Listing {
  if (drawn.generation !== now.generation) return listing
  const at = listing.entries.findIndex((entry) => entry.key === key)
  const entry = listing.entries[at]
  if (entry === undefined || entry.picture === null || entry.picture.address !== drawn.address) {
    return listing
  }
  const entries = listing.entries.slice()
  entries[at] = { key: entry.key, name: entry.name, ...refused('not-shown') }
  return {
    ...listing,
    entries,
    bytes: listing.bytes - entry.picture.bytes,
    undecoded: new Map(listing.undecoded).set(key, drawn.address)
  }
}

/** A picture that the platform could not decode from this address stays the file's name. */
function unlessUndecoded(entry: ListedImage, undecoded: ReadonlyMap<string, string>): ListedImage {
  if (entry.picture === null || undecoded.get(entry.key) !== entry.picture.address) return entry
  return { key: entry.key, name: entry.name, ...refused('not-shown') }
}

/** Puts a refusal in the place of the set. */
function refuse(listing: Listing, words: string): Listing {
  return { ...clear(listing), status: 'refused', words }
}

/** Adds `images` to the held set up to the limits, and says whether a limit stopped it. */
function add(
  held: readonly ListedImage[],
  bytes: number,
  images: readonly SessionImage[],
  from: ListedFrom,
  limits: HeldLimits,
  undecoded: ReadonlyMap<string, string>
): { entries: ListedImage[]; bytes: number; stopped: boolean } {
  const entries = [...held]
  let total = bytes
  for (const image of images) {
    const entry = unlessUndecoded(entryOf(image, from), undecoded)
    const size = entry.picture?.bytes ?? 0
    if (entries.length >= limits.entries || total + size > limits.bytes) {
      return { entries, bytes: total, stopped: true }
    }
    entries.push(entry)
    total += size
  }
  return { entries, bytes: total, stopped: false }
}

/**
 * What the list is once `reply` to `ask` has come, or the list as it was when the reply is not the
 * current one: asked under another connection or opening, or of an attempt that has ended. A
 * failure is held to the same test as a page, before it clears anything or moves the attempt.
 */
export function settle(
  listing: Listing,
  ask: PageAsk,
  now: Standing,
  reply: PageReply,
  from: ListedFrom,
  limits: HeldLimits = HELD
): Listing {
  if (ask.generation !== now.generation) return listing
  if (ask.attempt !== listing.attempt) return listing
  if (reply.state === 'failed') return refuse(listing, reply.words)
  if (reply.state === 'not_served') return { ...clear(listing), status: 'not_served' }
  const first = ask.after === null
  const added = add(
    first ? [] : listing.entries,
    first ? 0 : listing.bytes,
    reply.list.images,
    from,
    limits,
    listing.undecoded
  )
  const full = added.entries.length >= limits.entries
  const more = reply.list.next
  const stopped = added.stopped || (full && more !== null)
  return {
    // The first page replaces the set and so ends the attempt it was asked in: the next page is
    // asked under the one after it.
    attempt: first ? listing.attempt + 1 : listing.attempt,
    status: 'listed',
    entries: added.entries,
    bytes: added.bytes,
    next: stopped ? null : more,
    capped: stopped,
    words: null,
    // A first page replaces the set: a failure of a file it does not hold is forgotten with it.
    undecoded: first
      ? new Map(
          [...listing.undecoded].filter(([key]) => added.entries.some((entry) => entry.key === key))
        )
      : listing.undecoded
  }
}
