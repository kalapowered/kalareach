/**
 * A session's retained output, as the host keeps it, read a page at a time.
 *
 * `history.page` answers with raw bytes from a cursor, bounded by a size the reader names. The
 * bytes are what the session wrote: UTF-8 text broken wherever a page ends, with the escape
 * sequences a terminal acts on between the words. This window holds a bounded run of consecutive
 * pages, moves towards older output or newer output a page at a time, and lets pages go from the
 * far end so it never holds more than its bound. It decodes the pages in order, so a character or
 * an escape sequence that a page boundary cuts in two is read whole, and it shows what the session
 * printed rather than what it asked a terminal to do: colours, titles, cursor moves and clipboard
 * writes are left out, a carriage return that is not part of a line end starts a new line, and a run
 * of them, with nothing printed between, starts one, and nothing is ever acted on.
 *
 * Where the host no longer keeps output, the page says so and the window keeps what it said.
 */

import type { HistoryGap } from '@kalareach/protocol'

/** How many bytes one read asks for. */
export const OUTPUT_PAGE_BYTES = 64 * 1024

/** The most bytes the window holds at once. */
export const OUTPUT_WINDOW_BYTES = 512 * 1024

/** A cursor past any a host can reach: a read from it answers where the output ends now. */
export const PAST_THE_END = '18446744073709551615'

/**
 * The most requests the reads that fill a short view make in all since the view opened. An answer
 * holds no more bytes than the request names, so this also bounds what they fetch.
 */
export const FILL_REQUESTS = 8

/** One page of retained output. */
export interface OutputPage {
  /** The cursor its first byte is at. */
  readonly from: string
  /** The cursor after its last byte. */
  readonly next: string
  readonly bytes: Uint8Array
}

/** A bounded run of consecutive pages, and what the host said about the output around it. */
export interface OutputWindow {
  /** Consecutive pages, oldest first. */
  readonly pages: readonly OutputPage[]
  /** The oldest cursor the host still kept when it last answered. */
  readonly oldest: string | null
  /** Where the output ended when the host last answered. */
  readonly end: string | null
  /** What the host said it no longer keeps, when a read asked for it. */
  readonly gap: HistoryGap | null
  /** Whether the reader is at the live end, where new output is read as it comes. */
  readonly following: boolean
  /** The page the reader is looking at and how far its top is from the top of the view. */
  readonly anchor: { readonly from: string; readonly offset: number } | null
}

/** A window that has read nothing yet. */
export function emptyOutput(): OutputWindow {
  return { pages: [], oldest: null, end: null, gap: null, following: true, anchor: null }
}

/** How many bytes the window holds. */
function held(pages: readonly OutputPage[]): number {
  return pages.reduce((total, page) => total + page.bytes.length, 0)
}

/**
 * Whether the window reaches where the output ended when the host last answered. A window that
 * holds nothing, once the host has said where its output ends, is at that end.
 */
export function atEnd(window: OutputWindow): boolean {
  const last = window.pages.at(-1)
  if (last === undefined) return window.end !== null
  return window.end !== null && BigInt(last.next) >= BigInt(window.end)
}

/** Records what one answer said about the output as a whole. */
function heard(
  window: OutputWindow,
  answer: { readonly oldest: string; readonly end: string | null; readonly gap: HistoryGap | null }
): OutputWindow {
  const end =
    answer.end === null
      ? window.end
      : window.end === null || BigInt(answer.end) > BigInt(window.end)
        ? answer.end
        : window.end
  return { ...window, oldest: answer.oldest, end, gap: answer.gap ?? window.gap }
}

/**
 * The window after a page older than its first. A page that does not end where the first begins
 * is not the next one along, and changes nothing. Pages go from the newest end while the window
 * holds more than `bound` bytes, so the reader there is no longer at the live end.
 */
export function withOlder(
  window: OutputWindow,
  page: OutputPage,
  answer: { readonly oldest: string; readonly gap: HistoryGap | null },
  bound: number = OUTPUT_WINDOW_BYTES
): OutputWindow {
  const first = window.pages[0]
  if (first !== undefined && page.next !== first.from) return window
  if (page.bytes.length === 0) return heard(window, { ...answer, end: null })
  let pages = [page, ...window.pages]
  let dropped = false
  while (pages.length > 1 && held(pages) > bound) {
    pages = pages.slice(0, -1)
    dropped = true
  }
  return {
    ...heard(window, { ...answer, end: null }),
    pages,
    following: dropped ? false : window.following
  }
}

/**
 * Whether the window can take an older page of `size` bytes without a page going from its newest
 * end, which is the live end while the reader is there.
 */
export function roomForOlder(window: OutputWindow, size: number, bound: number = OUTPUT_WINDOW_BYTES): boolean {
  return held(window.pages) + size <= bound
}

/**
 * The window after a page newer than its last, or its first page. A page that does not begin where
 * the last ends is not the next one along, and changes nothing, unless the host said why: it no
 * longer keeps what came after the window's last page, and answered from where its output now
 * begins. Everything the window holds is older than that, and the host keeps none of it, so the
 * window starts again at the page, with what the host said it let go. Pages go from the oldest end
 * while the window holds more than `bound` bytes.
 */
export function withNewer(
  window: OutputWindow,
  page: OutputPage,
  answer: { readonly oldest: string; readonly end: string; readonly gap: HistoryGap | null },
  bound: number = OUTPUT_WINDOW_BYTES
): OutputWindow {
  const last = window.pages.at(-1)
  if (last !== undefined && page.from !== last.next) {
    if (answer.gap === null || BigInt(page.from) <= BigInt(last.next)) return window
    const again = heard({ ...window, pages: [], anchor: null }, answer)
    // With nothing left to read back to, the reader is at the live end, where new output is read
    // as it comes.
    return page.bytes.length === 0 ? { ...again, following: true } : { ...again, pages: [page] }
  }
  if (page.bytes.length === 0) return heard(window, answer)
  let pages = [...window.pages, page]
  while (pages.length > 1 && held(pages) > bound) pages = pages.slice(1)
  return { ...heard(window, answer), pages }
}

/** Records where the reader is, and whether they are at the live end. */
export function placed(
  window: OutputWindow,
  following: boolean,
  anchor: OutputWindow['anchor']
): OutputWindow {
  return { ...window, following, anchor: following ? null : anchor }
}

/** Where the reader is in an escape sequence. */
type Escape = 'none' | 'escape' | 'csi' | 'string' | 'string-escape' | 'charset'

/**
 * All that a page's text depends on besides its bytes: where an escape sequence stands, whether a
 * carriage return is waiting for what follows it, and the start of a UTF-8 sequence that the page
 * before ended in the middle of.
 */
export interface ReaderState {
  readonly escape: Escape
  readonly returned: boolean
  readonly tail: Uint8Array
}

/** The state of a reader that has read nothing. */
const NEUTRAL: ReaderState = { escape: 'none', returned: false, tail: new Uint8Array(0) }

/**
 * Decodes the bytes it is given as they stand: what a page ends in the middle of is held by the
 * reader. `ignoreBOM` is on because each page is decoded by itself, so the default would take a real
 * U+FEFF away at the start of every page, not only at the start of the output.
 */
const DECODER = new TextDecoder('utf-8', { fatal: false, ignoreBOM: true })

/** `tail` and `bytes`, one after the other. */
function joined(tail: Uint8Array, bytes: Uint8Array): Uint8Array {
  const whole = new Uint8Array(tail.length + bytes.length)
  whole.set(tail)
  whole.set(bytes, tail.length)
  return whole
}

/** How many bytes the sequence that `first` begins has, or 0 where no valid sequence begins with it. */
function sequenceLength(first: number): number {
  if (first >= 0xc2 && first <= 0xdf) return 2
  if (first >= 0xe0 && first <= 0xef) return 3
  if (first >= 0xf0 && first <= 0xf4) return 4
  return 0
}

/** Whether `byte` can be the second byte of a sequence that `first` begins, where the first limits it. */
function secondByteFits(first: number, byte: number): boolean {
  switch (first) {
    case 0xe0:
      return byte >= 0xa0 && byte <= 0xbf
    case 0xed:
      return byte >= 0x80 && byte <= 0x9f
    case 0xf0:
      return byte >= 0x90 && byte <= 0xbf
    case 0xf4:
      return byte >= 0x80 && byte <= 0x8f
    default:
      return byte >= 0x80 && byte <= 0xbf
  }
}

/**
 * Where the last UTF-8 sequence of `bytes` begins if it is a valid start that is cut short, or the
 * length of `bytes`: the bytes from there on are held back for the page after, which finishes them.
 * A byte that begins no sequence, and a start that its own second byte makes invalid, are not held:
 * they decode at once, as the replacement character.
 */
function completeEnd(bytes: Uint8Array): number {
  const length = bytes.length
  for (let back = 1; back <= 3 && back <= length; back += 1) {
    const byte = bytes[length - back] ?? 0
    // The first byte of this sequence comes before this continuation byte.
    if ((byte & 0xc0) === 0x80) continue
    const needs = sequenceLength(byte)
    if (needs === 0 || needs <= back) return length
    if (back > 1 && !secondByteFits(byte, bytes[length - back + 1] ?? 0)) return length
    return length - back
  }
  return length
}

/**
 * The kept text of what the session wrote, with the terminal's moves left out: a line that the
 * session wrote over reads as each version that it wrote.
 *
 * It keeps its place between pages: a UTF-8 sequence, an escape sequence or a carriage return that
 * ends in the next page is finished there. Printable text, tabs and line ends are kept. It leaves
 * out these escape forms and no others: ESC and the one character after it, ESC `[` and what follows
 * to its final byte, ESC `]`, `P`, `X`, `^` or `_` and the string after it to BEL or ESC `\` (a BEL
 * right after an ESC inside the string is not an end: only a BEL on its own, or ESC `\`, ends it), and one
 * of `( ) * + - . / # %` after ESC with the character that follows it. It leaves out the controls
 * that print nothing: those below the space but tab and line feed, DEL and the C1 controls.
 * Anything else shows as the text it is. A carriage return that is not part of a line end starts a
 * new line, and a run of them, with nothing printed between, starts one.
 */
export class OutputReader {
  #escape: Escape
  #returned: boolean
  #tail: Uint8Array

  /** A reader that begins in `state`, which a reader that has read the pages before has. */
  constructor(state: ReaderState = NEUTRAL) {
    this.#escape = state.escape
    this.#returned = state.returned
    this.#tail = state.tail
  }

  /** What a page's text depends on besides its bytes, as this reader holds it now. */
  get state(): ReaderState {
    return { escape: this.#escape, returned: this.#returned, tail: this.#tail }
  }

  /** The text in `bytes`, continuing from whatever the previous call left unfinished. */
  read(
    bytes: Uint8Array,
    observe?: (character: string, escape: Escape, returned: boolean, offset: number) => void
  ): string {
    // A UTF-8 sequence that this page ends in the middle of is held back and finished by the next.
    const whole = this.#tail.length === 0 ? bytes : joined(this.#tail, bytes)
    const end = completeEnd(whole)
    this.#tail = whole.slice(end)
    const decoded = DECODER.decode(whole.subarray(0, end))
    let out = ''
    for (const character of decoded) {
      const code = character.codePointAt(0) ?? 0
      observe?.(character, this.#escape, this.#returned, out.length)
      switch (this.#escape) {
        case 'escape':
          if (character === '[') this.#escape = 'csi'
          else if (character === ']' || character === 'P' || character === 'X' || character === '^' || character === '_') {
            this.#escape = 'string'
          } else if ('()*+-./#%'.includes(character)) this.#escape = 'charset'
          else this.#escape = 'none'
          continue
        case 'csi':
          // Parameters and intermediates until the final byte.
          if (code >= 0x40 && code <= 0x7e) this.#escape = 'none'
          continue
        case 'string':
          // An operating-system command or a device control string runs to BEL or ST.
          if (code === 0x07) this.#escape = 'none'
          else if (code === 0x1b) this.#escape = 'string-escape'
          continue
        case 'string-escape':
          this.#escape = character === '\\' ? 'none' : 'string'
          continue
        case 'charset':
          this.#escape = 'none'
          continue
        case 'none':
          break
      }
      if (code === 0x1b) {
        this.#escape = 'escape'
        continue
      }
      // A return that follows a return starts no line: the pending one stands for both.
      if (character === '\r') {
        this.#returned = true
        continue
      }
      // A control that prints nothing is left out before it can end a pending return, so a run of
      // returns with only such controls and escape sequences between them is one line end. The NUL
      // that the host puts in place of a string it withholds is one of them.
      const control = code < 0x20 || code === 0x7f || (code >= 0x80 && code <= 0x9f)
      if (control && character !== '\n' && character !== '\t') continue
      if (this.#returned) {
        this.#returned = false
        // A carriage return and a line feed are one line end; a lone return starts another line.
        out += '\n'
        if (character === '\n') continue
      }
      out += character
    }
    return out
  }
}

/** A page's text as it was read, with the state it was read from and the state it left. */
interface Decoded {
  readonly start: ReaderState
  /** How many bytes at the start of the page were left out: a character the window does not hold. */
  readonly skipped: number
  readonly text: string
  readonly end: ReaderState
}

/**
 * What each page was read as. A page does not change, so it is read once, with the state that the
 * pages before it left; it is read again only where that state, or what is left out of its start,
 * is not what it was read with.
 */
const decoded = new WeakMap<OutputPage, Decoded>()

/** How many bytes at the start of the first page belong to a character the window does not hold. */
function cutAtStart(bytes: Uint8Array): number {
  let start = 0
  while (start < bytes.length && start < 3 && ((bytes[start] ?? 0) & 0xc0) === 0x80) start += 1
  return start
}

/** Whether two states of a reader are the same. */
function sameState(a: ReaderState, b: ReaderState): boolean {
  return (
    a.escape === b.escape &&
    a.returned === b.returned &&
    a.tail.length === b.tail.length &&
    a.tail.every((byte, at) => byte === b.tail[at])
  )
}

/**
 * Each page's text, read in order from the first page of the window. `begins` says whether the window
 * begins where the host's output does, at the first byte or at the end of what the host no longer keeps.
 *
 * The first page may begin partway through a character or an escape sequence the window no longer
 * holds; the bytes of a character cut there are left out rather than shown as another. Where the
 * window does not begin where the output does, its text begins after the first line end of the
 * window's text, which may lie in a later page than the first, so that the tail of a cut sequence
 * or half a line is not the first row. The one exception: a window whose text holds no line end at
 * all is shown whole, because it is all one line and the start of that line is not held.
 *
 * A page is read once and kept with the state it began in, so a page that comes in after the last,
 * or before the first, is the only one read again, unless the state it leaves is not the one the
 * page after it was read in, or what is left out of its start is not what it was read with, as it
 * is where a page becomes the first of the window or stops being the first. A new first page is
 * read from the reader's neutral state.
 */
export function textOfPages(pages: readonly OutputPage[], begins: boolean): readonly string[] {
  let state: ReaderState = NEUTRAL
  const texts = pages.map((page, index) => {
    const skipped = index === 0 ? cutAtStart(page.bytes) : 0
    const kept = decoded.get(page)
    if (kept !== undefined && kept.skipped === skipped && sameState(kept.start, state)) {
      state = kept.end
      return kept.text
    }
    const reader = new OutputReader(state)
    const text = reader.read(page.bytes.subarray(skipped))
    decoded.set(page, { start: state, skipped, text, end: reader.state })
    state = reader.state
    return text
  })
  if (begins) return texts
  const first = texts.findIndex((text) => text.includes('\n'))
  if (first < 0) return texts
  return texts.map((text, index) => (index < first ? '' : index === first ? text.slice(text.indexOf('\n') + 1) : text))
}

/** UTF-16 offsets in the joined page text. The last version occupies [last, end). */
export interface OutputRepaint {
  /** Absolute byte cursor of the first return between versions. */
  readonly key: string
  /** Absolute byte cursor of the return before the last printed version. */
  readonly lastKey: string
  readonly start: number
  readonly last: number
  readonly end: number
  readonly count: number
}

const ZLE_RESET = '\r\r\u001b[0m\u001b[27m\u001b[24m\u001b[J'
const NONBLANK = /[\p{L}\p{N}\p{P}\p{S}]/u

/**
 * Zsh's line editor can redraw a prompt without a line feed. Match the reset and
 * the entire frame, never the words. An edit ends the group with its last frame
 * still visible. A later redraw starts afresh, even on the same line.
 */
function zleRepaints(add: (run: OutputRepaint) => void) {
  let matched = 0
  let afterReturn = false
  let page = ''
  let byte = 0
  let phase: 'idle' | 'left' | 'erased' | 'right' | 'balanced' | 'paste' = 'idle'
  let parameters = ''
  let printable = false
  let start = 0
  let end = 0
  let forward = 0
  let width = 0
  let group: OutputRepaint | undefined
  let groupForward = 0
  let groupWidth = 0

  function finish() {
    if (group && group.count >= 3) add(group)
    group = undefined
    phase = 'idle'
    matched = 0
  }

  // EL can end a frame or introduce a right prompt. Wait for the next token
  // before counting it. Only the next complete frame can hide this one.
  function closeFrame() {
    if (phase !== 'erased' && phase !== 'balanced' && phase !== 'paste') {
      finish()
      return
    }
    if (groupForward !== forward || groupWidth !== width) finish()
    if (group) {
      const lastKey = String(BigInt(page) + BigInt(byte))
      group = { key: group.count === 1 ? lastKey : group.key, lastKey,
        start: group.start, last: start, end, count: group.count + 1 }
    } else {
      groupForward = forward
      groupWidth = width
      group = { key: '', lastKey: '', start, last: start, end, count: 1 }
    }
    phase = 'idle'
  }

  function interrupt() {
    closeFrame()
    finish()
  }

  function observe(character: string, escape: Escape, at: number, from: string, cr: number) {
    const firstReturn = cr >= 0 && !afterReturn && escape === 'none'
    afterReturn = cr >= 0
    if (firstReturn) {
      closeFrame()
      matched = 1
      page = from
      byte = cr
      return
    }
    if (matched) {
      if (character !== ZLE_RESET[matched]) return finish()
      matched += 1
      if (matched === ZLE_RESET.length) {
        matched = 0
        phase = 'left'
        start = at + 1 // The reader emits one pending newline before the first character.
        printable = false
        forward = width = 0
      }
      return
    }
    if (phase === 'idle') return
    if (escape === 'escape' && character === '[') {
      parameters = ''
      return
    }
    if (escape === 'csi') {
      if (/[0-9;?]/.test(character) && parameters.length < 64) {
        parameters += character
        return
      }
      if (phase === 'left' && character === 'm' && /^[0-9;]*$/.test(parameters)) return
      if (phase === 'left' && printable && character === 'K' && parameters === '') {
        phase = 'erased'
        end = at
        return
      }
      if (phase === 'erased' && character === 'C') {
        if (!/^[1-9][0-9]{0,3}$/.test(parameters) || Number(parameters) > 2048) return finish()
        forward = Number(parameters)
        phase = 'right'
        printable = false
        return
      }
      // Check the syntax of the two moves, without estimating a cursor position.
      if (phase === 'right' && printable && character === 'D' && parameters === String(forward + width)) {
        phase = 'balanced'
        end = at
        return
      }
      if (character === 'h' && parameters === '?2004') {
        if (group || (phase !== 'erased' && phase !== 'balanced')) return finish()
        phase = 'paste'
        return
      }
      return interrupt()
    }
    if (escape !== 'none') return interrupt()
    if (character === '\u001b') return
    if (phase !== 'left' && phase !== 'right') return interrupt()
    const code = character.codePointAt(0) ?? 0
    if (code < 32 || (code >= 127 && code <= 159) || code === 0xfffd) return finish()
    if (phase === 'right') {
      width += 1
      if (code > 126 || forward + width > 2048) return finish()
    }
    if (!printable && NONBLANK.test(character)) printable = true
  }

  return { observe, end: interrupt }
}

/**
 * Only group complete, nonblank versions separated by a return and an explicit line erase.
 * The reader still emits every version. An uncertain line stays visible in full.
 * Return null if the number of groups would exceed the display limit.
 */
export function compactRuns(pages: readonly OutputPage[], begins: boolean): readonly OutputRepaint[] | null {
  const reader = new OutputReader()
  const runs: OutputRepaint[] = []
  let overflow = false
  let length = 0
  let cut = begins ? 0 : -1
  let start = 0
  let last = 0
  let keyPage = ''
  let keyByte = 0
  let lastPage = ''
  let lastByte = 0
  let pendingPage = ''
  let pendingByte = 0
  let count = 1
  let printable = false
  let erased = false
  let invalid = false
  let parameters = ''
  let previous: string | undefined
  // The first byte available to this device may be halfway through a printed version.
  const incomplete = !begins || (pages[0] !== undefined && (pages[0].from !== '0' || cutAtStart(pages[0].bytes) > 0))

  function add(run: OutputRepaint) {
    if (runs.length === 2048) {
      overflow = true
      return
    }
    runs.push({ ...run, start: run.start - cut, last: run.last - cut, end: run.end - cut })
  }

  // A double return invalidates the generic rule for the whole line. The two
  // observers therefore never emit overlapping ranges.
  const zle = zleRepaints(add)

  function finish(end: number) {
    if (invalid || !printable || count < 3) return
    const key = String(BigInt(keyPage) + BigInt(keyByte))
    const lastKey = String(BigInt(lastPage) + BigInt(lastByte))
    add({ key, lastKey, start, last, end, count })
  }

  function reset(offset: number) {
    start = last = offset
    count = 1
    printable = erased = invalid = false
  }

  for (const [index, page] of pages.entries()) {
    if (previous !== undefined && page.from !== previous) return []
    previous = page.next
    const skipped = index === 0 ? cutAtStart(page.bytes) : 0
    let nextByte = skipped
    const text = reader.read(page.bytes.subarray(skipped), (character, escape, returned, offset) => {
      // CR is one byte in UTF-8. Its cursor remains exact even after malformed input.
      const cr = character === '\r' ? page.bytes.indexOf(13, nextByte) : -1
      if (cr >= 0) nextByte = cr + 1
      zle.observe(character, escape, length + offset, page.from, cr)
      const code = character.codePointAt(0) ?? 0
      if (escape === 'escape' && character === '[') {
        parameters = ''
        return
      }
      if (escape === 'csi') {
        if (character === 'm') return
        if (character === 'K' && returned && ['', '0', '2'].includes(parameters)) {
          erased = true
          return
        }
        if (((code >= 48 && code <= 57) || character === ';') && parameters.length < 64) {
          parameters += character
          return
        }
      }
      if (escape !== 'none') {
        invalid = true
        return
      }
      if (code === 0x1b) return
      if (character === '\r') {
        if (returned) invalid = true
        pendingPage = page.from
        pendingByte = cr
        return
      }
      const at = length + offset
      if (character === '\n') {
        if (cut < 0) cut = at + 1
        if (!erased) finish(at)
        reset(at + 1)
        return
      }
      if (code < 32 || (code >= 127 && code <= 159) || code === 0xfffd) {
        invalid = true
        if (character !== '\t' && code !== 0xfffd) return
      }
      if (returned) {
        if (cut < 0) cut = at + 1
        if ((at === start || (start === 0 && incomplete)) && erased && !invalid) {
          reset(at + 1)
        } else {
          if (!erased || !printable) invalid = true
          // A trailing CRLF ends a line. Only a printed version commits a transition.
          if (count === 1) {
            keyPage = pendingPage
            keyByte = pendingByte
          }
          lastPage = pendingPage
          lastByte = pendingByte
          count += 1
          last = at + 1
          printable = erased = false
        }
      }
      if (!printable && NONBLANK.test(character)) printable = true
    })
    length += text.length
    if (overflow) return null
  }
  const state = reader.state
  zle.end()
  if (state.escape === 'none' && state.tail.length === 0 && !state.returned) finish(length)
  return overflow ? null : runs
}
