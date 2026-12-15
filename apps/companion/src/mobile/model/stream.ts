/**
 * The conversation as rows: what the host's log holds, and what this device sent from here.
 *
 * Everything in this file is a pure rule. The log's entries become rows by their kind and by nothing
 * else; the words of an entry never decide what a row is. This device's own sends sit among them by
 * one rule, and a send's outcome is read from the host's receipts and never rounded up: only an
 * applied send reads as done. The window of rows that is drawn, and the place the reader keeps while
 * rows arrive and change height, are here too, so that each can be proved without a screen.
 */

import type { ConversationItem } from '../../model/conversation'
import { UNKNOWN_ENTRY_LABEL, entryLabel } from '../../model/entry-label'
import type { Submission } from '../../model/receipts'

/** How many of the host's rows one page of the window holds. */
export const PAGE = 80

/** How many pages the window grows to: 400 rows, and the rest of the log stays on the computer. */
export const MOST_PAGES = 5

/** How many lines of text a row shows before it offers the rest. */
export const SHOWN_LINES = 12

/** How many lines a row shows when the person has opened it, before the sheet holds the rest. */
export const OPENED_LINES = 40

/* ---- The host's rows ----------------------------------------------------------------------------- */

/** What every row of the host's log carries. */
interface Host {
  readonly id: string
  /** The entry's kind, which is data on the row and never a word on the screen. */
  readonly entryKind: string
  /** How many bytes of the entry's text the host did not carry. */
  readonly omitted: number
}

/** The agent's words. */
export interface MessageRow extends Host {
  readonly kind: 'message'
  readonly text: string
}

/** The end of a turn. */
export interface DoneRow extends Host {
  readonly kind: 'done'
}

/** A tool's outcome: it opens in place to the entry's text. */
export interface ToolRow extends Host {
  readonly kind: 'tool'
  readonly failed: boolean
  readonly label: string
  readonly text: string
}

/** Any other entry: one quiet line under a neutral label of its kind. */
export interface QuietRow extends Host {
  readonly kind: 'quiet'
  readonly label: string
  readonly text: string
}

export type HostRow = MessageRow | DoneRow | ToolRow | QuietRow

/**
 * The entries that are the host's own marks of a turn. They are neither an agent's words nor
 * anything a person acts on, so the conversation draws no row for them. A kind that is not in this
 * list and not known to the rule below keeps a quiet row: that is what a newer host's kind gets.
 */
const TURN_MARKS: ReadonlySet<string> = new Set(['turn.started', 'turn.dropped'])

/** The row an entry of the host's log is, by its kind. A document node and a turn's mark are no row. */
export function hostRowOf(item: ConversationItem): HostRow | null {
  if (item.source !== 'entry') return null
  const { entry } = item
  if (TURN_MARKS.has(entry.kind)) return null
  const host: Host = {
    id: item.id,
    entryKind: entry.kind,
    omitted: Math.max(0, Number(entry.omitted_text_bytes) || 0)
  }
  switch (entry.kind) {
    case 'message':
      return { ...host, kind: 'message', text: entry.text }
    case 'turn.ended':
      return { ...host, kind: 'done' }
    case 'tool.finished':
    case 'tool.failed':
      return {
        ...host,
        kind: 'tool',
        failed: entry.kind === 'tool.failed',
        label: entryLabel(entry.kind),
        text: entry.text
      }
    default: {
      const label = entryLabel(entry.kind)
      return { ...host, kind: 'quiet', label: label === UNKNOWN_ENTRY_LABEL ? 'Update' : label, text: entry.text }
    }
  }
}

/** The last row of the host's log, or null where it holds none. A turn's mark is no row. */
export function lastRowOf(items: readonly ConversationItem[]): string | null {
  for (let index = items.length - 1; index >= 0; index -= 1) {
    const item = items[index]
    if (item !== undefined && hostRowOf(item) !== null) return item.id
  }
  return null
}

/** The last message that the agent wrote in the host's log, or null where it holds none. */
export function lastReplyOf(items: readonly ConversationItem[]): string | null {
  for (let index = items.length - 1; index >= 0; index -= 1) {
    const item = items[index]
    if (item === undefined) continue
    const row = hostRowOf(item)
    if (row?.kind === 'message') return row.id
  }
  return null
}

/* ---- This device's own sends --------------------------------------------------------------------- */

/** Where an own send stands: what the phone has been told of it, and nothing more. */
export type Phase =
  /** Not on the host yet. */
  | 'pending'
  /** The host holds it (received, accepted or dispatching) and has not said it is done. */
  | 'held'
  /** The host did it. */
  | 'applied'
  /** The host took it into its queue behind a turn that is running. */
  | 'queued'
  /** The host refused or rejected it, or did not take it. */
  | 'refused'
  /** Nobody can say whether it happened. */
  | 'unknown'

/** The display data a send's record keeps for its row: identifiers and flags, never words. */
export type Shown = NonNullable<Submission['shown']>

/** What a send's record gives the stream. */
export type OwnSend = Pick<Submission, 'localId' | 'text' | 'state' | 'error' | 'sentTo' | 'shown' | 'createdAtMs'>

/** The phase a send's state is in. */
export function phaseOf(send: Pick<OwnSend, 'state' | 'shown'>): Phase {
  switch (send.state) {
    case 'queued':
      return 'pending'
    case 'sent':
      return 'held'
    case 'applied':
      return send.shown?.queued === true ? 'queued' : 'applied'
    case 'refused':
    case 'rejected':
    case 'not_taken':
      return 'refused'
    case 'unknown':
      return 'unknown'
  }
}

/** Whether a phase is the host having done the send. Only an applied one is. */
export function readsAsDone(phase: Phase): boolean {
  return phase === 'applied'
}

/** Whether the host has taken the send in for good, so that nothing more is owed about it. */
export function isSettled(phase: Phase): boolean {
  return phase === 'applied' || phase === 'queued'
}

/** What a row says of its send's phase, or null where it says nothing. */
export function phaseWords(phase: Phase): string | null {
  switch (phase) {
    case 'pending':
      return 'Sending…'
    case 'held':
      return 'Received by the host'
    case 'applied':
      return null
    case 'queued':
      // The phone knows that the person chose to queue the send and that the host took it. It cannot know whether the
      // agent has taken it from the queue since, so the words say what was done and not where the message stands now.
      return 'Sent to the agent’s queue.'
    case 'refused':
      return 'Not sent.'
    case 'unknown':
      return 'Not sure it was sent.'
  }
}

/** What the person sent from here. */
export interface OwnRow {
  readonly kind: 'own'
  readonly id: string
  readonly text: string
  readonly files: boolean
  readonly phase: Phase
  /** The host's reason, where it refused. */
  readonly reason: string | null
  /** Whether it was sent to an earlier conversation than the one the session is in now. */
  readonly earlier: boolean
}

export type Row = HostRow | OwnRow

/** The conversation a send is made to, or the one a session is in. */
export interface Aim {
  readonly applicationInstanceId: string | null
  readonly agentBindingRevision: string | null
}

/**
 * Whether a send went to another conversation than the one the session is in now. The phone holds a conversation as the
 * application instance and the binding's revision, and the revision changes when the execution's owner does as well as
 * when the conversation does: a revision alone does not say that the conversation changed, so only another instance does.
 */
export function wentEarlier(sentTo: Aim | undefined, now: Aim | null): boolean {
  if (sentTo === undefined || now === null) return false
  if (sentTo.applicationInstanceId === null || now.applicationInstanceId === null) return false
  return sentTo.applicationInstanceId !== now.applicationInstanceId
}

/* ---- The window ---------------------------------------------------------------------------------- */

/**
 * How much of the host's log is drawn.
 *
 * The window is the last `pages` pages of host rows while the reader is at the end. While they read
 * above it, it is pinned at the first row they had when they left the end, so no row above them
 * leaves and no row that arrives moves them. A pinned window draws at most `MOST_PAGES` pages from
 * its first row: rows that arrive after that stand behind 'New messages'. Own rows count toward
 * neither number.
 */
export interface View {
  readonly pages: number
  /** The first drawn row of a window that does not follow, or null while it follows. */
  readonly pinned: string | null
}

export const FIRST_VIEW: View = { pages: 1, pinned: null }

/** The index in the log of the first row drawn. */
export function startOf(ids: readonly string[], view: View): number {
  const following = Math.max(0, ids.length - view.pages * PAGE)
  if (view.pinned === null) return following
  const at = ids.indexOf(view.pinned)
  return at === -1 ? following : at
}

/** The index in the log after the last row drawn: the end of the log, or for a pinned window the most it draws. */
export function endOf(ids: readonly string[], view: View): number {
  if (view.pinned === null) return ids.length
  return Math.min(ids.length, startOf(ids, view) + MOST_PAGES * PAGE)
}

/** The window of a reader who has left the end: it keeps the first row it draws now. */
export function pin(ids: readonly string[], view: View): View {
  if (view.pinned !== null) return view
  return { pages: view.pages, pinned: ids[startOf(ids, view)] ?? null }
}

/** The window of a reader who is at the end again. */
export function unpin(view: View): View {
  return view.pinned === null ? view : { pages: view.pages, pinned: null }
}

/** One more page of earlier rows, up to the most the phone draws. */
export function showEarlier(ids: readonly string[], view: View): View {
  const start = startOf(ids, view)
  if (start === 0 || view.pages >= MOST_PAGES) return view
  const pages = view.pages + 1
  return {
    pages,
    pinned: view.pinned === null ? null : (ids[Math.max(0, start - PAGE)] ?? null)
  }
}

/** Whether there is more above the window: more the person may ask for, a limit, or nothing. */
export function earlierOf(ids: readonly string[], view: View): 'none' | 'more' | 'limit' {
  if (startOf(ids, view) === 0) return 'none'
  return view.pages >= MOST_PAGES ? 'limit' : 'more'
}

/* ---- The stream ---------------------------------------------------------------------------------- */

/** What the screen draws. */
export interface Stream {
  readonly rows: readonly Row[]
  /** The identity of every host row of the log, drawn or not, oldest first. */
  readonly ids: readonly string[]
  /** The identity of each of those rows that is a message of the agent: the rows that the control for new messages counts. */
  readonly messages: ReadonlySet<string>
  readonly earlier: 'none' | 'more' | 'limit'
  /** The host's rows in the window, own rows not counted. */
  readonly shown: number
}

/**
 * The rows of the conversation: the window of the host's rows, with this device's sends among them.
 *
 * ONE rule places a send. A send whose record names the row it followed sits right after that row;
 * a send made before the log held any row stands at the stream's start, and stays there. Where the
 * row it followed is not in the window, a send that is settled is not drawn until the row is, and
 * one that is not settled (pending, held, refused, unknown) is drawn at the end, so that what the
 * person must still know about is never hidden. A record with no display data (one an earlier
 * version wrote) has no row to follow: at the end while it is not settled, not drawn when it is.
 * An interrupt is no row. A send that an earlier run left (its time is 0, the restore's mark) is drawn only while it is
 * not settled, as the line above the stream says. Nothing is matched by text.
 */
export function buildStream(
  items: readonly ConversationItem[],
  sends: readonly OwnSend[],
  view: View,
  now: Aim | null
): Stream {
  const hosts = items.flatMap((item) => {
    const row = hostRowOf(item)
    return row === null ? [] : [row]
  })
  const ids = hosts.map((row) => row.id)
  const start = startOf(ids, view)
  const end = endOf(ids, view)
  const inWindow = new Set(ids.slice(start, end))

  const atStart: OwnRow[] = []
  const atEnd: OwnRow[] = []
  const after = new Map<string, OwnRow[]>()
  for (const send of sends) {
    const row = ownRowOf(send, now)
    if (row === null) continue
    const settled = isSettled(row.phase)
    if (settled && send.createdAtMs === 0) continue
    const anchor = send.shown?.after
    if (send.shown !== undefined && anchor === null) {
      // Sent before the log held a row: at the start of the whole log, which is the start of what is drawn only
      // where the window reaches it. Elsewhere it is a send whose row is out of the window.
      if (start === 0) atStart.push(row)
      else if (!settled) atEnd.push(row)
    } else if (anchor !== undefined && anchor !== null && inWindow.has(anchor)) {
      const list = after.get(anchor)
      if (list === undefined) after.set(anchor, [row])
      else list.push(row)
    } else if (!settled) {
      atEnd.push(row)
    }
  }

  const rows: Row[] = [...atStart]
  for (const host of hosts.slice(start, end)) {
    rows.push(host)
    const own = after.get(host.id)
    if (own !== undefined) rows.push(...own)
  }
  rows.push(...atEnd)
  const messages = new Set(hosts.flatMap((host) => (host.kind === 'message' ? [host.id] : [])))
  return { rows, ids, messages, earlier: earlierOf(ids, view), shown: end - start }
}

/**
 * How many messages of the agent stand after the first `known` host rows: what 'New messages' counts. A turn's end and a
 * tool's row arrive with the messages and are not told of, since the reader is told of what was said to them.
 */
export function freshOf(ids: readonly string[], messages: ReadonlySet<string>, known: number): number {
  return ids.slice(known).filter((id) => messages.has(id)).length
}

/** The row a send is, or null where it is none: an interrupt, which carries no text and no display data. */
export function ownRowOf(send: OwnSend, now: Aim | null): OwnRow | null {
  const files = send.shown?.files === true
  if (send.text === '' && !files) return null
  const phase = phaseOf(send)
  return {
    kind: 'own',
    id: send.localId,
    text: send.text,
    files,
    phase,
    reason: phase === 'refused' ? (send.error?.message ?? null) : null,
    earlier: wentEarlier(send.sentTo, now)
  }
}

/* ---- The reader's place -------------------------------------------------------------------------- */

/** How near the end, in pixels, a reader still follows it. */
export const FOLLOWS_WITHIN = 8

/** Whether the reader is at the end of what is drawn. */
export function atEnd(scrollTop: number, clientHeight: number, scrollHeight: number): boolean {
  return scrollHeight - (scrollTop + clientHeight) <= FOLLOWS_WITHIN
}

/** How many rows of the log stand behind the window: they have arrived and are not drawn until the reader asks. */
export function rowsBehind(ids: readonly string[], view: View): number {
  return ids.length - endOf(ids, view)
}

/**
 * Whether the reader is at the end of the log: at the bottom of what is drawn, with no row behind the window. The bottom
 * of a pinned window that stands at its cap is not the end, so a reader who reads down is never moved past rows they
 * have not seen.
 */
export function atLogEnd(ids: readonly string[], view: View, scrollTop: number, clientHeight: number, scrollHeight: number): boolean {
  return rowsBehind(ids, view) === 0 && atEnd(scrollTop, clientHeight, scrollHeight)
}

/** A row the reader holds in place: its identity and how far its top lies from the pane's top. */
export interface Anchor {
  readonly id: string
  readonly offset: number
}

/** Where a row lies, in pixels from the top of the page. */
export interface Placed {
  readonly id: string
  readonly top: number
  readonly bottom: number
}

/** The first row that reaches into the pane, with where its top lies from the pane's top. */
export function anchorOf(rows: readonly Placed[], paneTop: number): Anchor | null {
  for (const row of rows) {
    if (row.bottom > paneTop) return { id: row.id, offset: row.top - paneTop }
  }
  return null
}

/**
 * How far the pane must scroll to put the anchor's row back where it was, or null where the row is
 * no longer drawn. Positive scrolls down: a row above grew, and everything under it moved down.
 */
export function scrollFor(anchor: Anchor, rows: readonly Placed[], paneTop: number): number | null {
  const row = rows.find((each) => each.id === anchor.id)
  if (row === undefined) return null
  // If reflow makes the row too short for the saved offset, show it from the top.
  const height = row.bottom - row.top
  const offset = anchor.offset <= -height ? 0 : anchor.offset
  return row.top - paneTop - offset
}
