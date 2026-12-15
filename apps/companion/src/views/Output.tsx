/**
 * A session's retained output: what it wrote, as the host keeps it, read a page at a time.
 *
 * The view opens at the live end and keeps up with new output while the reader stays there. A
 * reader who scrolls up reads older pages, and scrolling back down reads newer ones; the window
 * holds a bounded run of pages and lets pages go from the far end, and the page the reader is
 * looking at stays where it is on the screen as pages come and go. A change of view and back
 * returns the reader to the same place. While the text does not fill the view, the view reads the
 * next older page by itself, until the text fills the view, the window has no room for another page
 * or it has made eight requests. Only a scroll or a press of Older can displace the live end.
 * On desktop, a pane that cannot scroll reads newer pages until it can scroll or reaches the
 * live end. On the phone the reader can ask for Older, Newer or Latest even when Compact
 * fits many pages on one screen. Where the host no longer
 * keeps output, the view says so in the host's terms rather than showing a shorter history as if it
 * were all there was.
 *
 * A live session's output is read from its own worker and an ended one's from the host's archive,
 * by native code, with the same method and the same answer. Over a host this device is paired with,
 * the host serves the output the device's grant reaches, from the first of it: what comes before is
 * not for the device to see, and the view says it is not available to the device rather than that
 * the host kept nothing, which it may well still hold.
 */

import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from 'react'

import type { HistoryGapCause, HistoryPageResult } from '@kalareach/protocol'
import { base64UrlToBytes } from '@kalareach/protocol'

import { matchVersions, type outputVersions, type Versions, VersionText } from './OutputVersions'
import { Banner, Button, CloseGlyph, IconButton } from '../components/ui'
import { readOnCadence } from '../app/cadence'
import { AGENT_READ_CADENCE_MS, type OpeningGate } from '../app/agent'
import { useHeldConnection } from '../app/rights'
import { useApp, useSession } from '../app/state'
import { failureMessage } from '../host/port'
import { ask } from '../mobile/model/call'
import {
  atEnd,
  compactRuns,
  emptyOutput,
  FILL_REQUESTS,
  OUTPUT_PAGE_BYTES,
  OUTPUT_WINDOW_BYTES,
  PAST_THE_END,
  placed,
  roomForOlder,
  textOfPages,
  withNewer,
  withOlder,
  type OutputPage,
  type OutputWindow
} from '../model/output'

/** How close to an edge of the window a scroll must come before the next page is read. */
const NEAR_EDGE_PX = 120

/** Why the host no longer keeps output, in words. */
const GAP_WORDS: Readonly<Record<HistoryGapCause, string>> = {
  retention: 'it was older than the host keeps output for',
  host_capacity: 'the host reached the most output it keeps for all its sessions',
  session_capacity: 'this session reached the most output the host keeps for one session',
  spool_unavailable: 'the host could not write it to disk, so it kept only the most recent output',
  archive_incomplete: 'the host holds no record of it'
}

/** A page as the window holds it. */
function pageOf(result: HistoryPageResult): OutputPage {
  return {
    from: result.from_cursor,
    next: result.next_cursor,
    bytes: base64UrlToBytes(result.bytes)
  }
}

/** The larger of two cursors. */
const max = (a: bigint, b: bigint) => (a > b ? a : b)

/**
 * The most answers one span is read in. A host answers short where its memory begins or a segment
 * ends, a few times in one page at most; a host that went on answering short for ever still ends
 * the read.
 */
const MAX_SPAN_ANSWERS = 16

/**
 * What the reads that fill a short view have used since the view opened. They are over for good
 * once `over` is set: a stop that nothing undoes was met.
 */
interface Fill {
  /** The requests they have made. */
  requests: number
  over: boolean
  /** Whether a request of theirs failed: the one stop that `Try again` undoes, by making that read again. */
  failed: boolean
  /** Whether the first of them is due, which is when the opening they run under is taken. */
  begun: boolean
  /** The opening they run under: the one that stood when the first of them was due. */
  under: string | undefined
}

/**
 * Whether the reads that fill a short view have made all the requests they may. This is the one bound
 * beside the room: an answer holds no more bytes than were asked, so the requests bound the bytes.
 */
const spent = (fill: Fill): boolean => fill.requests >= FILL_REQUESTS

/**
 * Who asks for an older page: the reads that fill a short view, with what they have used, or a
 * person who scrolled or pressed Older. Only the person can displace the live end.
 */
type OlderBy = Fill | 'person' | 'button'

/** A read as it was made, so that the one that failed is made again as it was: `Try again` runs it. */
type Again =
  | { readonly read: 'opening'; readonly replace: boolean }
  | { readonly read: 'newer'; readonly toEnd: boolean }
  | { readonly read: 'older'; readonly by: OlderBy }

interface Reading {
  readonly under: string | undefined
  readonly live: boolean
  done: Promise<void>
  afterLive?: () => void
}

/** How close to the foot of the text the view must stand to be at it. */
const FOOT_PX = 4

/** How far the foot of the text is under the foot of the view. */
const underFoot = (element: HTMLElement): number => element.scrollHeight - element.scrollTop - element.clientHeight

/** Whether the text is taller than the view. */
const overflows = (element: HTMLElement): boolean => element.scrollHeight > element.clientHeight

/**
 * The most bytes the page older than the window's first can bring: a page, or what is left up to
 * the oldest byte this device may reach, which can be less than a page.
 */
function olderBytes(window: OutputWindow, pageBytes: number): number {
  const first = window.pages[0]
  if (first === undefined) return 0
  const upTo = BigInt(first.from)
  const reach = max(max(0n, upTo - BigInt(pageBytes)), window.oldest === null ? 0n : BigInt(window.oldest))
  return upTo > reach ? Number(upTo - reach) : 0
}

/** A run of output read in one or more answers, and what the host said about the output. */
interface Span {
  readonly page: OutputPage
  readonly oldest: string
  readonly gap: HistoryGapResult
}

type HistoryGapResult = HistoryPageResult['gap']

/** On narrow screens each paging control has room for an arrow and a full touch target. */
function PageButton({ label, disabled, onClick }: {
  readonly label: 'Older' | 'Newer' | 'Latest'
  readonly disabled: boolean
  readonly onClick: () => void
}): ReactNode {
  const path = {
    Older: 'M12 20V4m-7 7 7-7 7 7',
    Newer: 'M12 4v16m-7-7 7 7 7-7',
    Latest: 'M12 3v13m-7-7 7 7 7-7M4 21h16'
  }[label]
  return (
    <Button aria-label={label} title={label} disabled={disabled} onClick={onClick}>
      <span>{label}</span>
      <svg viewBox="0 0 24 24" width="24" height="24" aria-hidden="true" focusable="false">
        <path d={path} fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" />
      </svg>
    </Button>
  )
}

/** One session's retained output. */
export function RetainedOutput({
  sessionId,
  pageBytes = OUTPUT_PAGE_BYTES,
  windowBytes = OUTPUT_WINDOW_BYTES,
  cadenceMs = AGENT_READ_CADENCE_MS,
  gate,
  phone,
  onClose
}: {
  readonly phone?: ReturnType<typeof outputVersions>
  readonly onClose?: () => void
  readonly sessionId: string
  /** How many bytes one read asks for. */
  readonly pageBytes?: number
  /** The most bytes the window holds. */
  readonly windowBytes?: number
  /** How long after one read at the live end the next starts. */
  readonly cadenceMs?: number
  /**
   * The opening the output is read under, on a screen that has one. Every read carries its token,
   * and reading goes on only while the host says the opening is open, so the output is the grant's
   * and a read made under an opening that was replaced shows nothing.
   */
  readonly gate?: OpeningGate
}): ReactNode {
  const { port, sessions, openings } = useApp()
  const { paired } = useHeldConnection()
  const { state, update } = useSession(sessionId)
  const token = gate === undefined ? undefined : (gate.token ?? undefined)
  const waiting = gate !== undefined && (gate.token === null || !gate.running)
  // Whether `token` is still the session's newest opening, which the window's own store says: a
  // read made under an opening that was replaced, even by a screen that has since gone, is not
  // shown under the one that replaced it. A view with no opening reads under none.
  const current = useCallback(
    () => token === undefined || openings.isCurrent(sessionId, token),
    [openings, sessionId, token]
  )
  const output = state.output
  // The text each page draws, which a window that does not begin at the start of the output cuts at
  // its first line end. A first page that begins at the oldest byte the host keeps is a start too,
  // though the host has said nothing yet about a gap before it.
  const firstPage = output.pages[0]
  const begins =
    reachedStart(output) ||
    (firstPage !== undefined && output.oldest !== null && BigInt(firstPage.from) === BigInt(output.oldest))
  const texts = useMemo(() => textOfPages(output.pages, begins), [output.pages, begins])
  const mobile = phone !== undefined
  const runs = useMemo(() => mobile ? compactRuns(output.pages, begins) : [], [mobile, output.pages, begins])
  const [savedChoice, setChoice] = useState<Versions>(() => phone?.read() ?? { all: true, expanded: [] })
  const choice = useMemo(() => {
    const lastOpen = savedChoice.expanded.at(-1)
    const newest = runs?.at(-1)
    // A read can stop inside the next erase. Remember the unfinished line's return
    // range for the next read. Only complete groups get a disclosure button.
    if (runs && lastOpen && (!newest || BigInt(newest.lastKey) < BigInt(lastOpen.key)) &&
        onLastLine(output.pages, BigInt(lastOpen.lastKey))) {
      return matchVersions(savedChoice, [...runs, lastOpen])
    }
    return matchVersions(savedChoice, runs)
  }, [savedChoice, runs, output.pages])
  if (choice !== savedChoice) setChoice(choice)
  useLayoutEffect(() => { phone?.save(choice) }, [phone, choice])
  const expanded = useMemo(() => new Set(choice.expanded.map(({ key }) => key)), [choice.expanded])
  const all = choice.all || runs === null
  const redraw = useRef<{ mark: Mark | null; button?: HTMLButtonElement; top?: number } | null>(null)
  const scroller = useRef<HTMLDivElement | null>(null)
  const [failure, setFailure] = useState<string | null>(null)
  // The window as the reads below see it, which is the store's own: a read that answers after
  // another changed it builds on what is there now.
  const now = useCallback(() => sessions.get(sessionId).output, [sessions, sessionId])
  // The place the reader was at before an answer came in, with the window it was taken from, put back
  // once the answer's text has been laid out. It is used once.
  const keep = useRef<Kept | null>(null)
  // One read at a time under an opening: the opening that made it, while one is on its way, and the
  // promise that ends when it has.
  const reading = useRef<Reading | null>(null)
  // What the reads that fill a short view have used, and whether they are over.
  const filling = useRef<Fill>(phone?.fill ?? {
    requests: 0,
    over: false,
    failed: false,
    begun: false,
    under: undefined
  })
  // Whether a read that brings a pane that cannot scroll back to the live end failed: the one stop of
  // those reads, which `Try again` undoes by making that read again.
  const catchUp = useRef({ failed: false })
  // The read that failed last, as it was made, for `Try again`.
  const lastFailed = useRef<Again>({ read: 'opening', replace: false })
  // The opening and its state as the view has them now, for a read that began under an older render.
  const latest = useRef({ token, waiting })
  // Where the view put the scroller itself, read back after the write: a scroll event that finds the
  // scroller there is the view's own, not the reader's.
  const own = useRef<number | null>(null)
  // WebKit can deliver the scroll from a resize after the text has reflowed again,
  // before ResizeObserver runs. Remember the scroll range at the last live placement.
  const liveRange = useRef<number | null>(null)
  const follow = useCallback((element: HTMLElement) => {
    own.current = placeAt(element, element.scrollHeight)
    if (mobile && element.clientHeight > 0) liveRange.current = element.scrollHeight - element.clientHeight
  }, [mobile])
  // Where the reader is now, kept as they scroll and recorded as they leave.
  const position = useRef<OutputWindow['anchor']>(null)
  const [initial] = useState(() => output)

  const change = useCallback(
    (next: (window: OutputWindow) => OutputWindow) => {
      // What an opening that has been replaced read is not shown under the one that replaced it.
      if (!current()) return
      update((session) => {
        const window = next(session.output)
        return window === session.output ? session : { ...session, output: window }
      })
    },
    [update, current]
  )

  const page = useCallback(
    (from: string, bytes: bigint) =>
      ask(() =>
        port.historyPage(
          {
            session_id: sessionId,
            from_cursor: from,
            max_bytes: String(bytes < 1n ? 1n : bytes)
          },
          token
        )
      ),
    [port, sessionId, token]
  )

  /**
   * Whether a read that fills a short view must ask for nothing more: the reader scrolled, a request
   * failed, the view closed, the opening it runs under changed, was replaced or is not open, or a
   * budget is spent. It reads the opening as the commit before set it, so a read that is due in the
   * commit in which the opening began to run asks for nothing then, and the next change of the pages or
   * of the pane's size asks again.
   */
  const stopped = useCallback(
    (fill: Fill): boolean =>
      fill.over ||
      fill.failed ||
      spent(fill) ||
      scroller.current === null ||
      fill.under !== latest.current.token ||
      latest.current.waiting ||
      !current(),
    [current]
  )

  /**
   * Reads the output from `from` up to `upTo`. A host stops an answer short where its memory
   * begins, so the read goes on from where each answer ended until it reaches `upTo`, the host has
   * nothing more, or the host answers from somewhere else. The first answer may begin later than
   * asked, where the host's output now begins, with what it let go; it then carries as many bytes
   * as were asked for from there, which can run past `upTo`, and what runs past is not kept. A read
   * that fills a short view is counted in its `fill`, request by request. It is looked at before
   * each request: it asks for none after a first answer with nothing in it, whatever its cursors
   * say, or once a stop of the fill is met.
   */
  const span = useCallback(
    async (from: bigint, upTo: bigint, fill?: Fill): Promise<Span> => {
      /** An answer's bytes, cut at `upTo`, and the cursor after them. */
      const within = (answer: HistoryPageResult): { bytes: Uint8Array; next: bigint } => {
        const bytes = base64UrlToBytes(answer.bytes)
        if (!mobile && fill !== undefined) fill.requests += 1
        const start = BigInt(answer.from_cursor)
        const room = upTo > start ? Number(upTo - start) : 0
        return bytes.length > room
          ? { bytes: bytes.subarray(0, room), next: start + BigInt(room) }
          : { bytes, next: BigInt(answer.next_cursor) }
      }
      // Charge before the request so a pane reopened during a read sees the same budget.
      if (mobile && fill !== undefined) fill.requests += 1
      const first = await page(String(from), upTo - from)
      const opening = within(first)
      const parts = [opening.bytes]
      let at = opening.next
      let last = first
      for (
        let answers = 1;
        at < upTo &&
        answers < MAX_SPAN_ANSWERS &&
        (!mobile || (current() && !latest.current.waiting && scroller.current !== null)) &&
        (fill === undefined || (opening.bytes.length > 0 && !stopped(fill)));
        answers += 1
      ) {
        if (mobile && fill !== undefined) fill.requests += 1
        const more = await page(String(at), upTo - at)
        const next = within(more)
        if (BigInt(more.from_cursor) !== at || next.bytes.length === 0) break
        parts.push(next.bytes)
        at = next.next
        last = more
      }
      const joined = new Uint8Array(parts.reduce((total, each) => total + each.length, 0))
      let offset = 0
      for (const each of parts) {
        joined.set(each, offset)
        offset += each.length
      }
      return {
        page: { from: first.from_cursor, next: String(at), bytes: joined },
        oldest: last.oldest_retained_cursor,
        gap: first.gap ?? last.gap
      }
    },
    [page, stopped, mobile, current]
  )

  /**
   * Runs one read, unless one is on its way, and says what the host refused. `again` says how the
   * read was made, so that `Try again` after its failure makes that read and no other. There is one
   * banner: any read that succeeds clears it, so a failed read that a later read outlived is not
   * offered again, and the reads of the fill or of a pane that cannot scroll stay stopped.
   */
  const run = useCallback(
    (read: () => Promise<void>, again: Again): Promise<void> => {
      // An opening that is not open reads nothing; reading starts when it is. A read still on its
      // way under an opening that has been replaced does not hold up the one that replaced it.
      if (waiting || (reading.current !== null && reading.current.under === token)) {
        return Promise.resolve()
      }
      const mine: Reading = {
        under: token,
        live: again.read === 'newer' && !again.toEnd && now().following,
        done: Promise.resolve()
      }
      reading.current = mine
      mine.done = read()
        .then(() => {
          if (current()) setFailure(null)
          if (reading.current === mine && mine.afterLive) {
            reading.current = null
            mine.afterLive()
          }
        })
        .catch((error: unknown) => {
          if (!current()) return
          lastFailed.current = again
          setFailure(failureMessage(error))
        })
        .finally(() => {
          if (reading.current === mine) reading.current = null
        })
      return mine.done
    },
    [waiting, token, current, now]
  )

  /** Finds where the output ends now, and reads the page before it. */
  const openAtEnd = useCallback(
    (replace = false) =>
      run(async () => {
        const probe = await page(PAST_THE_END, 1n)
        if (mobile && (!current() || latest.current.waiting || scroller.current === null)) return
        const end = BigInt(probe.from_cursor)
        const oldest = BigInt(probe.oldest_retained_cursor)
        const from = max(oldest, end - BigInt(pageBytes))
        const last = await span(from, end)
        if (mobile && (latest.current.waiting || scroller.current === null)) return
        change((window) =>
          !replace && window.pages.length > 0
            ? window
            : withNewer(
                { ...emptyOutput(), end: String(end) },
                last.page,
                { oldest: last.oldest, end: last.page.next, gap: last.gap },
                windowBytes
              )
        )
      }, { read: 'opening', replace }),
    [mobile, current, run, page, span, change, pageBytes, windowBytes]
  )

  /**
   * Reads the page before the window's first, for `by`. This is the one place that reads an older
   * page, and it keeps the live end: a page the window has no room for would drop the window's
   * newest page, and only a person who scrolled up or pressed Older may make that read.
   * Every other caller reads with room for the page or not at all: the reads that fill a short
   * view, the read that `Try again` repeats, and any event that is not a person's scroll.
   *
   * A read that fills a short view is counted in its `fill`, and ends the reads that fill the view
   * where it meets a stop: an answer that is empty or does not join the window, a page the window
   * has no room for, a first page of the window that is not the one it began at, an opening that was
   * replaced, or a request that failed.
   */
  const readOlder = useCallback(
    (by: OlderBy) =>
      run(async () => {
        const window = now()
        const first = window.pages[0]
        if (first === undefined || reachedStart(window)) return
        const fill = typeof by === 'string' ? undefined : by
        const pane = scroller.current
        // A person who scrolled a text that overflows the pane has scrolled something; an event at the
        // foot of a window that follows is nobody's act, and a text that fits has nothing to scroll.
        const mayDrop =
          by === 'button' ||
          (by === 'person' && pane !== null && overflows(pane) && !(window.following && underFoot(pane) < FOOT_PX))
        // The stop state is read as it is now, before the first request: a check that waited for a read
        // on its way holds the opening and the budget of the render that made it.
        if (fill !== undefined && stopped(fill)) return
        if (!mayDrop && !roomForOlder(window, olderBytes(window, pageBytes), windowBytes)) {
          if (fill !== undefined) fill.over = true
          return
        }
        const upTo = BigInt(first.from)
        // Asked from before what the host keeps, the host answers from where its output now
        // begins and says what it let go and why; the span reads on from there to the window.
        const from = max(0n, upTo - BigInt(pageBytes))
        let answer: Span
        try {
          answer = await span(from, upTo, fill)
        } catch (error) {
          if (fill !== undefined) fill.failed = true
          throw error
        }
        if (!current()) {
          if (fill !== undefined) fill.over = true
          return
        }
        const joins = BigInt(answer.page.next) === upTo
        // The newest page goes only where the reader is still away from it: the window does not follow
        // and the text still overflows the pane. A reader who came back to the foot while the read was
        // out leaves the page where it is, and the answer is added with room or not at all, as a fill's.
        const away = scroller.current !== null && overflows(scroller.current) && !now().following
        const requested = by === 'button' && scroller.current !== null
        const fits = requested || (mayDrop && away) || roomForOlder(now(), answer.page.bytes.length, windowBytes)
        // The reader keeps their place as the answer comes in: the character they were at is put back
        // once the text it changes has been laid out. At the live end they stay there as older pages
        // are read to fill the view.
        const before = now()
        keep.current = fill !== undefined && before.following ? null : keepPlace(scroller.current, before)
        if (
          fill !== undefined &&
          (!joins ||
            !fits ||
            answer.page.bytes.length === 0 ||
            now().pages[0]?.from !== first.from)
        ) {
          fill.over = true
        }
        change((held) =>
          joins && fits
            ? withOlder(
                requested ? placed(held, false, null) : held,
                answer.page,
                { oldest: answer.oldest, gap: answer.gap },
                windowBytes
              )
            : { ...held, oldest: answer.oldest, gap: answer.gap ?? held.gap }
        )
        // An answer that changes nothing leaves no place to put back.
        if (now() === before) keep.current = null
      }, { read: 'older', by }),
    [run, span, stopped, change, now, current, pageBytes, windowBytes]
  )

  /**
   * Reads the page after the window's last, or from where the output ended when it holds none. The
   * view reads it `toEnd` for a pane that cannot scroll: the window follows again where it reaches
   * the end, as a reader who scrolled down to it would, unless the text has come to overflow the pane
   * and the reader has scrolled up in it by the time the answer comes.
   */
  const readNewer = useCallback(
    (toEnd = false) =>
      run(async () => {
        const window = now()
        const from = window.pages.at(-1)?.next ?? window.end
        if (from === null) return
        let answer: HistoryPageResult
        try {
          answer = await page(from, BigInt(pageBytes))
        } catch (error) {
          if (toEnd) catchUp.current.failed = true
          throw error
        }
        if (!current()) return
        const before = now()
        // Where the answer reaches the end, the pane follows only if the reader is not away from it: one
        // who scrolled up in a text that still overflows the pane keeps their place, and the page is
        // added as any newer page is.
        const away = scroller.current !== null && overflows(scroller.current) && !before.following
        keep.current = before.following ? null : keepPlace(scroller.current, before)
        change((held) => {
          const next = withNewer(
            held,
            pageOf(answer),
            {
              oldest: answer.oldest_retained_cursor,
              end: answer.next_cursor,
              gap: answer.gap
            },
            windowBytes
          )
          return toEnd && (mobile || !away) && atEnd(next) ? placed(next, true, null) : next
        })
        // An answer that changes nothing leaves no place to put back.
        if (now() === before) keep.current = null
      }, { read: 'newer', toEnd }),
    [run, page, change, now, current, pageBytes, windowBytes, mobile]
  )

  /**
   * Whether the pane is away from the live end with a text that does not overflow it, so that nothing
   * can be scrolled and no scroll event can bring the reader back: the window does not follow, and the
   * pane has a height. It holds the stops of the reads that fill a short view that apply to it: a
   * closed view, and an opening that changed, was replaced or is not open. It judges the opening by
   * the render it runs under, which is the newest where it runs in the commit that made it. A check
   * that `waited` for a read on its way may run under a render that has been replaced since, so it
   * also asks for the opening as the newest render has it.
   */
  const stranded = useCallback((waited: boolean): boolean => {
    const element = scroller.current
    if (waiting || element === null || element.clientHeight === 0 || overflows(element)) return false
    const window = now()
    if (window.following || window.pages.length === 0) return false
    const fill = filling.current
    if (!fill.begun) {
      fill.begun = true
      fill.under = token
    }
    return (
      fill.under === token && current() && (!waited || (token === latest.current.token && !latest.current.waiting))
    )
  }, [waiting, token, current, now])

  /**
   * Whether a read that fills a short view should start now: the view has a height and its text
   * does not overflow it, there is an older page to read that the window has room for, and no stop
   * has been met. A view with no height is not on show, and nothing is read for it.
   */
  const wantsOlder = useCallback((): boolean => {
    const fill = filling.current
    const element = scroller.current
    if (waiting || fill.over || fill.failed || element === null) return false
    if (element.clientHeight === 0 || overflows(element)) return false
    const window = now()
    const first = window.pages[0]
    if (first === undefined || reachedStart(window)) return false
    // A read is due. The first one takes the opening it runs under; a read after the opening has
    // changed or been replaced is a stop, as is a spent budget, and so is a window with no room:
    // the live end is never dropped to fill a short view.
    if (!fill.begun) {
      fill.begun = true
      fill.under = token
    }
    if (fill.under !== token || !current()) {
      fill.over = true
      return false
    }
    // The room asked for is what is left up to the oldest byte this device may reach, which can be
    // less than a page, so that the fill does not stop a short page before the start.
    if (spent(fill) || !roomForOlder(window, olderBytes(window, pageBytes), windowBytes)) {
      fill.over = true
      return false
    }
    return true
  }, [waiting, token, current, now, pageBytes, windowBytes])

  /**
   * Reads the next older page when the view has room for text above what it holds. Where the pane
   * cannot scroll and its window is away from the live end, it reads the next newer page instead, as
   * the view's own read, one read at a time; where the window is at its end already, it follows.
   */
  const fillShortView = useCallback(async () => {
    // A read on its way may be the one that fills the view: it is waited for, and then the view is looked at.
    let waited = false
    while (reading.current !== null && reading.current.under === token) {
      waited = true
      await reading.current.done
    }
    if (wantsOlder()) await readOlder(filling.current)
    else if (!mobile && stranded(waited)) {
      if (atEnd(now())) change((window) => placed(window, true, null))
      else if (!catchUp.current.failed) await readNewer(true)
    }
  }, [mobile, token, wantsOlder, stranded, readOlder, readNewer, change, now])
  // The fill check as the latest render has it, for the observer of the view's size.
  const refill = useRef(fillShortView)

  // Opening: at the live end the first time, and where the reader left it on a return.
  useEffect(() => {
    if (now().pages.length === 0) void openAtEnd()
  }, [openAtEnd, now])

  // At the live end, new output is read as it comes, a session that has written nothing yet
  // included.
  useEffect(() => {
    const cadence = readOnCadence(async () => {
      const window = now()
      if (window.end === null || !window.following) return
      await readNewer()
    }, cadenceMs)
    cadence.now()
    return cadence.stop
  }, [readNewer, now, cadenceMs])

  // A return puts the reader back where they were; the live end keeps up with what arrives.
  useLayoutEffect(() => {
    const element = scroller.current
    position.current = initial.anchor
    if (element === null || initial.following || initial.anchor === null) return
    const block = element.querySelector<HTMLElement>(`[data-from="${initial.anchor.from}"]`)
    if (block !== null) own.current = placeAt(element, block.offsetTop - initial.anchor.offset)
  }, [initial])

  // After the first layout that follows a read, the place that the read took is put back, once: it is
  // used by the change of the window that the read made, whatever it changed in the drawn text (a
  // page, the line cut from the head of the first page, the line that says what the host keeps), and
  // it is not kept for a later change. Where the character is now, against where it was: the text has
  // been laid out again, so a line that a page edge joins may have wrapped anew, and only the
  // character itself says; where it is not in the text, the page's top is kept where it was.
  useLayoutEffect(() => {
    const element = scroller.current
    const held = keep.current
    if (element === null || held === null || held.window === output) return
    keep.current = null
    const place = placeOfMark(element, held.mark)
    if (place !== null) own.current = placeAt(element, element.scrollTop + place - held.mark.top)
    else {
      const top = placeOfPage(element, held.mark)
      if (top !== null) own.current = placeAt(element, element.scrollTop + top - held.mark.pageTop)
    }
    // A close after the restore keeps the place after it.
    if (!output.following) position.current = anchorOf(element)
  })

  // Keep the disclosure under the finger. A mode switch instead anchors the first visible
  // character, or the live end if the reader was following.
  useLayoutEffect(() => {
    const element = scroller.current
    const saved = redraw.current
    if (element === null || saved === null) return
    redraw.current = null
    if (saved.button?.isConnected && saved.top !== undefined) {
      own.current = placeAt(element, element.scrollTop + saved.button.getBoundingClientRect().top - saved.top)
    } else if (output.following) {
      follow(element)
    } else if (saved.mark !== null) {
      const place = placeOfMark(element, saved.mark)
      if (place !== null) own.current = placeAt(element, element.scrollTop + place - saved.mark.top)
    }
    position.current = anchorOf(element)
    const following = atEnd(output) && underFoot(element) < FOOT_PX
    if (following !== output.following) {
      if (!following) filling.current.over = true
      change((held) => placed(held, following, position.current))
    }
  }, [choice, change, output, follow])

  // The live end keeps up with what arrives: the pane stands at the foot of the text it draws.
  useLayoutEffect(() => {
    const element = scroller.current
    if (element === null || !output.following) return
    follow(element)
  }, [output.pages, output.following, texts, follow])

  // After a layout, while the text does not fill the view, the next older page is read.
  useLayoutEffect(() => {
    void fillShortView()
  }, [output.pages, fillShortView])

  // The opening and the fill check as this render has them, for what a read or an observer does later.
  useLayoutEffect(() => {
    latest.current = { token, waiting }
    refill.current = fillShortView
  })

  // A change of the view's size asks the same question again: a view that had no height when its text
  // came is filled once it has one. The counts and the stops of the reads stay as they are. A pane
  // that gets shorter while the window follows would leave the newest rows under its foot, so the
  // view writes the foot again, as one of its own moves: the scroll event it raises is not the reader's.
  const hasBody = mobile && output.pages.length > 0
  useEffect(() => {
    const element = scroller.current
    if (element === null || typeof ResizeObserver === 'undefined') return
    const watching = new ResizeObserver(() => {
      if (now().following) follow(element)
      void refill.current()
    })
    watching.observe(element)
    // A font change can resize just the text without changing the pane.
    const body = hasBody ? element.querySelector('.output-body') : null
    if (body !== null) watching.observe(body)
    return () => {
      watching.disconnect()
    }
  }, [now, hasBody, follow])

  // Leaving records where the reader was, in the session's own store.
  useEffect(
    () => () => {
      const anchor = position.current
      change((window) => placed(window, window.following, anchor))
    },
    [change]
  )

  const onScroll = () => {
    const element = scroller.current
    if (element === null) return
    // The view's own moves of the scroller raise this event too: one that finds the scroller where
    // the view put it is not the reader's, and neither ends the fill nor reads a page.
    const window = now()
    if (mobile && window.following && liveRange.current !== null &&
        liveRange.current !== element.scrollHeight - element.clientHeight) {
      follow(element)
      return
    }
    const mine = own.current === element.scrollTop
    own.current = null
    if (mine) return
    const bottom = underFoot(element)
    // A text that fits the pane has nothing to scroll, and a window that follows is at its foot:
    // the browser raises such an event where a change of size leaves the scroller past its new end.
    // It is not the reader's, and neither ends the fill nor reads a page. One event of that kind is
    // taken as the reader's: where a window that does not follow keeps a text that still overflows
    // and the change of size leaves the scroller within the top 120 px, it reads an older page.
    if (!overflows(element) || (window.following && bottom < FOOT_PX)) return
    // A reader who scrolls has taken the view over: it is no longer filled for them.
    filling.current.over = true
    const following = bottom < FOOT_PX && atEnd(window)
    position.current = following ? null : anchorOf(element)
    if (following !== window.following) change((held) => placed(held, following, position.current))
    if (element.scrollTop < NEAR_EDGE_PX) {
      const pending = reading.current
      if (!pending?.live || pending.under !== token) {
        void readOlder('person')
      } else {
        // A live poll can own the only read when the reader scrolls up. Keep one request
        // and check the reader's position again when the poll succeeds.
        pending.afterLive = () => {
          if (scroller.current !== element || element.clientHeight === 0 || !overflows(element)) return
          if (latest.current.token !== token || latest.current.waiting || !current()) return
          if (!now().following && element.scrollTop < NEAR_EDGE_PX && underFoot(element) >= FOOT_PX) {
            void readOlder('person')
          }
        }
      }
    } else if (bottom < NEAR_EDGE_PX && !atEnd(window)) void readNewer()
  }

  /**
   * Makes the read that failed again, as it was made: at the opening, at the live end, or older, by
   * the reads that fill a short view with the room check and the count that they have, or by a
   * person. A fill that a person's scroll ended while its read was out has left the read to the person.
   */
  const tryAgain = () => {
    const read = lastFailed.current
    if (read.read === 'opening') void openAtEnd(read.replace)
    else if (read.read === 'newer') {
      catchUp.current.failed = false
      void readNewer(read.toEnd)
    }
    else if (read.by === 'button') void readOlder('button')
    else if (read.by === 'person' || read.by.over) void readOlder('person')
    else {
      read.by.failed = false
      void readOlder(read.by)
    }
  }

  const choose = (next: Versions, button?: HTMLButtonElement) => {
    const element = scroller.current
    if (!phone || !element || !current()) return
    redraw.current = {
      mark: output.following || button ? null : markOf(element),
      button,
      top: button?.getBoundingClientRect().top
    }
    setChoice(next)
  }

  const compact = (keys: ReadonlySet<string>, button?: HTMLButtonElement) => {
    if (runs === null) return
    const next = runs.filter((run) => keys.has(run.key)).map(({ key, lastKey }) => ({ key, lastKey }))
    choose({ all: false, expanded: next }, button)
  }

  const showCompact = () => {
    // Keep the original text nodes and any selected earlier versions when changing modes.
    const keys = new Set(expanded)
    const selection = window.getSelection()
    const element = scroller.current
    if (all && selection && !selection.isCollapsed && element) {
      for (const part of element.querySelectorAll<HTMLElement>('[data-version]')) {
        if (part.dataset.version && selection.containsNode(part, true)) keys.add(part.dataset.version)
      }
    }
    compact(keys)
  }

  const toggle = (key: string, button: HTMLButtonElement) => {
    const keys = new Set(expanded)
    if (keys.has(key)) keys.delete(key)
    else keys.add(key)
    compact(keys, button)
  }

  const canReadOlder = mobile && olderBytes(output, pageBytes) > 0 && !reachedStart(output)
  const browse = (direction: 'older' | 'newer' | 'latest') => {
    if (waiting || !current()) return
    const resume = direction === 'latest' && atEnd(now())
    // A live poll already reads from the loaded end. Latest can follow it without a second read.
    const pending = reading.current
    if (pending && !(resume && pending.live && pending.under === token)) return
    filling.current.over = true
    if (direction === 'older') void readOlder('button')
    else if (direction === 'newer') void readNewer(true)
    else if (resume) change((held) => placed(held, true, null))
    else void openAtEnd(true)
  }

  const loaded = output.pages.length > 0 || output.end !== null
  const empty = loaded && output.pages.length === 0
  const lost = output.gap !== null && (empty || reachedStart(output))
  const cause = output.gap?.cause ?? null
  const gapLine = lost ? (
    <p className="small faint output-edge" data-testid="output-gap">
      {cause !== null
        ? `Output before this is not kept: ${GAP_WORDS[cause]}.`
        : paired
          ? 'Output before this is not available to this device.'
          : 'Output before this is not kept.'}
    </p>
  ) : null

  return (
    <div className="retained-output" data-testid="retained-output">
      {mobile ? (
        <div className="ms-output-tools">
          <div className="segmented" role="group" aria-label="Output versions">
            <button
              type="button"
              aria-pressed={!all}
              aria-label="Compact"
              disabled={runs === null}
              onClick={showCompact}
            >
              <span className="output-full">Compact</span>
              <span className="output-short">Last</span>
            </button>
            <button
              type="button"
              aria-pressed={all}
              aria-label="All versions"
              onClick={() => { choose({ ...choice, all: true }) }}
            >
              <span>All<span className="output-qualifier"> versions</span></span>
            </button>
          </div>
          <IconButton data-testid="close-output" label="Close the output" onClick={onClose}>
            <CloseGlyph />
          </IconButton>
          {runs === null ? <p role="status">Too many updates for Compact. All versions appear below.</p> : null}
          {loaded && (canReadOlder || !output.following) ? (
            <div className="output-pages">
              <PageButton label="Older" disabled={waiting || !canReadOlder} onClick={() => { browse('older') }} />
              <PageButton label="Newer" disabled={waiting || atEnd(output)} onClick={() => { browse('newer') }} />
              <PageButton label="Latest" disabled={waiting || output.following} onClick={() => { browse('latest') }} />
            </div>
          ) : null}
        </div>
      ) : null}
      {failure !== null ? (
        <Banner
          tone="warning"
          title="This session's output could not be read"
          detail={failure}
          action={<Button onClick={tryAgain}>Try again</Button>}
        />
      ) : null}
      <div
        className="output-scroll"
        ref={scroller}
        onScroll={onScroll}
        data-testid="output-scroll"
        data-following={output.following ? 'true' : 'false'}
        tabIndex={0}
        aria-label="What this session wrote"
      >
        {output.pages.length === 0 ? gapLine : null}
        {!loaded ? <p className="small faint output-edge">Reading this session’s output…</p> : null}
        {empty ? (
          <p className="small faint output-edge" data-testid="output-empty">
            {paired
              ? 'This session has written nothing this device may see yet.'
              : 'The host keeps nothing this session wrote.'}
          </p>
        ) : null}
        {output.pages.length > 0 ? (
          // The text and the line that says what comes before it stand together: at the foot of a pane
          // that is taller than they are, so that older pages come in above them.
          <div className="output-body">
            {gapLine}
            {/* One run of text, so the edge of a page breaks no line where the bytes hold no line feed. */}
            <pre className="output-text">
              {mobile && runs !== null && runs.length > 0 ? (
                <VersionText pages={output.pages} texts={texts} runs={runs} expanded={expanded} all={all} toggle={toggle} />
              ) : (
                output.pages.map((each, index) => (
                  <span key={each.from} data-from={each.from}>
                    {texts[index]}
                  </span>
                ))
              )}
            </pre>
          </div>
        ) : null}
      </div>
    </div>
  )
}

/**
 * Whether the window begins where the host's output does: at the first byte the session wrote, or
 * at the end of what the host said it no longer keeps.
 */
function reachedStart(window: OutputWindow): boolean {
  const first = window.pages[0]
  if (first === undefined) return true
  if (BigInt(first.from) === 0n) return true
  return window.gap !== null && BigInt(first.from) <= BigInt(window.gap.to_cursor)
}

/** The return must still be in the window, with no line feed after it. */
function onLastLine(pages: readonly OutputPage[], cursor: bigint): boolean {
  for (let i = pages.length - 1; i >= 0; i -= 1) {
    const page = pages[i]
    if (cursor >= BigInt(page.next)) return false
    const from = BigInt(page.from)
    const newline = page.bytes.lastIndexOf(10)
    if (newline >= 0 && from + BigInt(newline) > cursor) return false
    if (cursor >= from) return true
  }
  return false
}

/**
 * A character of the text that the reader sees, found again after pages come or go: by its page and
 * its distance from the end of that page's text, which a page above it does not change.
 */
interface Mark {
  readonly from: string
  readonly back: number
  readonly character: string
  /** How far its top was from the top of the view. */
  readonly top: number
  /** How far the top of its page was from the top of the view: where the page stands if it is not in the text. */
  readonly pageTop: number
}

/** A mark with the window that was held when it was taken: the one change after that window uses it. */
interface Kept {
  readonly mark: Mark
  readonly window: OutputWindow
}

/** The place the reader is at in `element`, kept against `window`, or null where there is none to keep. */
function keepPlace(element: HTMLElement | null, window: OutputWindow): Kept | null {
  const mark = element === null ? null : markOf(element)
  return mark === null ? null : { mark, window }
}

/** Where the text that is scrolled under the view ends: the top of what the reader sees. */
const viewTop = (element: HTMLElement): number => element.getBoundingClientRect().top + element.clientTop

/** The box of the character at `index` of `node`, or null where it has none, as a line end may not. */
function boxOf(node: Text, range: Range, index: number): DOMRect | null {
  range.setStart(node, index)
  range.setEnd(node, index + 1)
  const box = range.getClientRects().item(0)
  return box === null || (box.width === 0 && box.height === 0) ? null : box
}

/** The first character at or under the top of the view, with the place it is at. */
function markOf(element: HTMLElement): Mark | null {
  const range = document.createRange()
  const top = viewTop(element)
  for (const block of element.querySelectorAll<HTMLElement>('[data-from], [data-after]')) {
    const node = block.firstChild
    const from = block.closest<HTMLElement>('[data-from]')?.dataset.from
    if (!(node instanceof Text) || from === undefined || block.getBoundingClientRect().bottom <= top) continue
    // The characters go down the view in order, so the first one whose foot is under its top is found
    // by halving; one that has no box is passed over for the next that has.
    let found: { readonly index: number; readonly box: DOMRect } | null = null
    let low = 0
    let high = node.length
    while (low < high) {
      const middle = Math.floor((low + high) / 2)
      let index = middle
      let box = boxOf(node, range, index)
      while (box === null && index + 1 < high) {
        index += 1
        box = boxOf(node, range, index)
      }
      if (box === null) high = middle
      else if (box.bottom > top) {
        found = { index, box }
        high = index
      } else low = index + 1
    }
    if (found !== null) {
      return {
        from,
        back: node.length - found.index + Number(block.dataset.after ?? 0),
        character: node.data.charAt(found.index),
        top: found.box.top - top,
        pageTop: block.getBoundingClientRect().top - top
      }
    }
  }
  return null
}

/** How far from the top of the view the marked character is now, or null where it is not to be found. */
function placeOfMark(element: HTMLElement, mark: Mark): number | null {
  const page = element.querySelector<HTMLElement>(`[data-from="${mark.from}"]`)
  if (page === null) return null
  const parts = page.firstChild instanceof Text ? [page] : page.querySelectorAll<HTMLElement>('[data-after]')
  for (const part of parts) {
    const back = mark.back - Number(part.dataset.after ?? 0)
    if (back <= 0) continue
    if (back <= Number(part.dataset.hidden ?? 0)) return part.getBoundingClientRect().top - viewTop(element)
    const node = part.firstChild
    if (!(node instanceof Text)) continue
    const index = node.length - back
    if (index < 0 || node.data.charAt(index) !== mark.character) continue
    const box = boxOf(node, document.createRange(), index)
    return box === null ? null : box.top - viewTop(element)
  }
  return null
}

/** How far from the top of the view the marked page's top is now, or null where the page is gone. */
function placeOfPage(element: HTMLElement, mark: Mark): number | null {
  const block = element.querySelector<HTMLElement>(`[data-from="${mark.from}"]`)
  return block === null ? null : block.getBoundingClientRect().top - viewTop(element)
}

/** Moves the scroller to `top` and says where it stands, which is not `top` where the browser clamped it. */
function placeAt(element: HTMLElement, top: number): number {
  element.scrollTop = top
  return element.scrollTop
}

/** The page the reader is looking at, and how far its top is from the top of the view. */
function anchorOf(element: HTMLElement): { readonly from: string; readonly offset: number } | null {
  for (const block of element.querySelectorAll<HTMLElement>('[data-from]')) {
    if (block.offsetTop + block.offsetHeight > element.scrollTop) {
      const from = block.dataset.from
      if (from !== undefined) return { from, offset: block.offsetTop - element.scrollTop }
    }
  }
  return null
}
