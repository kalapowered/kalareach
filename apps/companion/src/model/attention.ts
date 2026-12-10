/**
 * The attention inbox, as the host keeps it and as a person reads it.
 *
 * Section 13 names four things the inbox must tell apart: a decision waiting on the person, an
 * action that failed, finished work that wants review, and a host nobody can reach. Section 25's
 * rules raise the items, one rule each, and one more kind stands beside the four: a notice an
 * application printed, which any program writing to a terminal can produce, so it is never a
 * decision and never shown as the host's.
 *
 * The fourth of the four is the one with a trap in it. Losing contact with a host says nothing about
 * what its processes are doing, so nothing here turns silence into a claim. Elapsed time is reported
 * as elapsed time and never as a failure, a lost host is never counted among the failures, and the
 * words for it are about contact.
 */

import type { AttentionItem, AttentionReadResult } from '@kalareach/protocol'

import {
  failureCode,
  failureMessage,
  type HostError,
  type Keyed,
  type RefusedRequest,
  sameKey,
  supersededRead
} from '../host/port'

/**
 * How long after one read of the inbox the next starts while it is shown.
 *
 * The host announces no change to the inbox: a view reads the current scoped state again, so this
 * is how soon an item raised or resolved elsewhere reaches a screen that is open.
 */
export const ATTENTION_READ_CADENCE_MS = 5_000

/** The most pages of the inbox one read follows. Sixteen pages hold every item a host retains. */
export const MAX_INBOX_PAGES = 16

/**
 * The whole inbox, page by page, from the oldest item on.
 *
 * `read` asks for the page after one key, or the first page for null. Each page continues after
 * the last item of the one before, until the host says there is no more or the bound is reached,
 * and the answer's `more` then says whether the host holds more than was read. An item can go
 * between two pages, and the host refuses a page that continues after an item it no longer holds:
 * the inbox is then read again from its start, once.
 */
export async function readWholeInbox(
  read: (after: string | null) => Promise<Keyed<AttentionReadResult>>
): Promise<Keyed<AttentionReadResult>> {
  try {
    return await followPages(read)
  } catch (failure: unknown) {
    if (failureCode(failure) !== 'DRAFT_CONFLICT') throw failure
    return await followPages(read)
  }
}

async function followPages(
  read: (after: string | null) => Promise<Keyed<AttentionReadResult>>
): Promise<Keyed<AttentionReadResult>> {
  const first = await read(null)
  let page = first.value
  const items = [...page.items]
  for (let pages = 1; page.more && pages < MAX_INBOX_PAGES; pages += 1) {
    const last = page.items.at(-1)
    if (last === undefined) break
    const next = await read(last.key)
    // A page read under another authority is not a page of this inbox.
    // eslint-disable-next-line @typescript-eslint/only-throw-error -- a superseded read fails as data, as a command's failure does
    if (!sameKey(next.key, first.key)) throw supersededRead()
    page = next.value
    items.push(...page.items)
  }
  return { key: first.key, value: { ...page, items } }
}

/** What the desktop calls the host on this computer, in a row's title. */
export const THIS_COMPUTER = 'This computer'

/** What an item is asking for, as the inbox tells them apart. */
export type AttentionKind =
  | 'pending_decision'
  | 'agent_waiting'
  | 'failed_action'
  | 'unknown_result'
  | 'results_not_read'
  | 'awaiting_review'
  | 'disconnected'
  | 'automation_notice'
  | 'notice'

/** The kind each of section 25's rules raises. */
export function kindOf(item: AttentionItem): AttentionKind {
  switch (item.rule) {
    case 'attention.pending_approval':
    case 'attention.pending_input':
    case 'attention.input_idle_reminder':
      return 'pending_decision'
    case 'attention.agent_waiting':
      return 'agent_waiting'
    case 'attention.command_failed':
    case 'attention.adapter_failed':
    case 'attention.automation_paused':
    case 'attention.authority_feed_removed':
      return 'failed_action'
    case 'attention.receipt_uncertain':
      return 'unknown_result'
    case 'attention.receipts_gap':
      return 'results_not_read'
    case 'attention.review_ready':
      return 'awaiting_review'
    case 'attention.host_contact_lost':
      return 'disconnected'
    case 'attention.automation_notice':
      return 'automation_notice'
    case 'attention.application_notice':
    case 'attention.quiet_item':
      return 'notice'
  }
}

/** What each rule is about, in words: an item's title when the host withheld its own line. */
const RULE_WORDS: Readonly<Record<AttentionItem['rule'], string>> = {
  'attention.pending_approval': 'An approval is waiting for you',
  'attention.pending_input': 'A question is waiting for an answer',
  'attention.input_idle_reminder': 'A question has been waiting for five minutes',
  'attention.agent_waiting': 'An agent is waiting for you',
  'attention.command_failed': 'A command ended with a failure',
  'attention.adapter_failed': 'An integration stopped working',
  'attention.review_ready': 'Finished work is ready to review',
  'attention.host_contact_lost': 'This host is out of contact',
  'attention.application_notice': 'An application asked for your attention',
  'attention.quiet_item': 'A link is waiting',
  'attention.automation_paused': 'An automation was paused',
  'attention.authority_feed_removed': 'This host no longer learns revocations from its feed',
  'attention.receipt_uncertain': 'An action’s result is unknown',
  'attention.receipts_gap': 'Some action results cannot be read',
  'attention.automation_notice': 'An automation raised a notice'
}

/** The word each kind shows, which is the row's own label rather than a colour alone. */
export const KIND_LABEL: Readonly<Record<AttentionKind, string>> = {
  pending_decision: 'Waiting for you',
  agent_waiting: 'Needs you',
  failed_action: 'Did not finish',
  unknown_result: 'Result unknown',
  results_not_read: 'Results not read',
  awaiting_review: 'Ready to review',
  disconnected: 'Out of contact',
  automation_notice: 'Automation notice',
  notice: 'Application notice'
}

/** How each kind is coloured. */
export const KIND_TONE: Readonly<Record<AttentionKind, 'warning' | 'danger' | 'success' | 'muted'>> =
  {
    pending_decision: 'warning',
    agent_waiting: 'warning',
    failed_action: 'danger',
    unknown_result: 'warning',
    results_not_read: 'warning',
    awaiting_review: 'success',
    disconnected: 'muted',
    automation_notice: 'muted',
    notice: 'muted'
  }

/** The order the kinds are shown in: what is waiting on a person first. */
const KIND_ORDER: Readonly<Record<AttentionKind, number>> = {
  pending_decision: 0,
  agent_waiting: 1,
  failed_action: 2,
  unknown_result: 3,
  results_not_read: 4,
  awaiting_review: 5,
  disconnected: 6,
  automation_notice: 7,
  notice: 8
}

/**
 * How long, in words: plain elapsed time and nothing more. "For 40 minutes" is a fact; "stuck for
 * 40 minutes" is a claim about a process this device has not heard from and cannot make.
 */
export function describeElapsed(ms: number): string {
  const seconds = Math.max(0, Math.floor(ms / 1000))
  if (seconds < 60) return `${seconds} second${seconds === 1 ? '' : 's'}`
  const minutes = Math.floor(seconds / 60)
  if (minutes < 60) return `${minutes} minute${minutes === 1 ? '' : 's'}`
  const hours = Math.floor(minutes / 60)
  if (hours < 24) return `${hours} hour${hours === 1 ? '' : 's'}`
  const days = Math.floor(hours / 24)
  return `${days} day${days === 1 ? '' : 's'}`
}

/** One item, as the inbox draws it. */
export interface AttentionRow {
  readonly item: AttentionItem
  readonly kind: AttentionKind
  readonly label: string
  readonly tone: 'warning' | 'danger' | 'success' | 'muted'
  /** The item's own line when the host served it, and the rule's words when it withheld it. */
  readonly title: string
  /** What the row says under its title. */
  readonly detail: string
  /** What a screen reader reads for the row, which never leaves the kind to a colour. */
  readonly announcement: string
  /** True when the row waits on a decision this device can take in the session it names. */
  readonly actionable: boolean
}

/**
 * The host's own line of an item, or null where the host served none. A line that is empty or holds
 * only white space is none: a heading drawn from it would be empty.
 */
function hostLine(item: AttentionItem): string | null {
  return item.summary !== null && item.summary.trim().length > 0 ? item.summary : null
}

/** What the row says under its title. */
export function detailOf(item: AttentionItem, nowMs: number): string {
  const sentences: string[] = []
  const kind = kindOf(item)
  if (kind === 'disconnected') {
    const since = nowMs - Number(item.first_seen_ms)
    // The second sentence is the whole point of the row: absence of contact is not a verdict.
    sentences.push(
      `No contact for ${describeElapsed(since)}.`,
      'Its sessions may still be running; nothing here says they are not.'
    )
  } else if (hostLine(item) !== null) {
    // The item's own line is the title; this says which rule raised it.
    sentences.push(`${RULE_WORDS[item.rule]}.`)
  } else if (item.rule === 'attention.quiet_item') {
    // A phone that is shown the item draws it from its own facts, so the host's text is not missing.
    sentences.push('A program in this session asks to open a link on this phone.')
  } else {
    sentences.push('The host did not share this item’s text with this device.')
  }
  if (!item.trusted) {
    sentences.push('A program in the session printed it. It is not a request from the host.')
  }
  if (kind === 'automation_notice' && hostLine(item) !== null) {
    // The host observed the notice node settle; the words are the workflow author's.
    sentences.push('The words are the workflow’s, not the host’s.')
  }
  const occurrences = Number(item.occurrences)
  if (occurrences > 1) sentences.push(`It happened ${occurrences} times.`)
  if (item.uncertain) {
    sentences.push('Some of the host’s records are gone, so it cannot tell whether this was resolved.')
  }
  return sentences.join(' ')
}

/**
 * Whether an item says that an agent finished a turn in a session: the rule for finished work, with
 * a session to open. The phone lists it with what waits and gives it the way to that session's
 * terminal; finished work that names no session has nowhere to lead.
 */
export function isFinishedTurn(item: AttentionItem): boolean {
  return item.rule === 'attention.review_ready' && item.session_id !== null
}

/**
 * Whether an item is a quiet one that asks this phone to open a link, with a session to ask in. The
 * phone lists it with what waits and draws it from its own facts; it needs no answer, so the tab's
 * count never holds it.
 */
export function isQuietItem(item: AttentionItem): boolean {
  return item.rule === 'attention.quiet_item' && item.session_id !== null
}

/** The rules whose items are decided on the screen that lists them. */
const DECIDED_HERE: ReadonlySet<AttentionItem['rule']> = new Set([
  'attention.pending_approval',
  'attention.pending_input',
  'attention.input_idle_reminder'
])

/** Turns one item into the row the inbox draws. */
export function present(item: AttentionItem, nowMs: number): AttentionRow {
  const kind = kindOf(item)
  const label = KIND_LABEL[kind]
  const title = hostLine(item) ?? RULE_WORDS[item.rule]
  const detail = detailOf(item, nowMs)
  return {
    item,
    kind,
    label,
    tone: KIND_TONE[kind],
    title,
    detail,
    announcement: `${label}. ${title}. ${detail}`,
    // An approval is answered where the session's worker can say what it offered, and a question
    // where the worker can say what it asked. A lost host, a notice and finished work offer nothing
    // to decide here.
    actionable: DECIDED_HERE.has(item.rule) && item.session_id !== null
  }
}

/** Which of two items is shown first: kind, then the more recent. */
function byUrgency(left: AttentionItem, right: AttentionItem): number {
  const byKind = KIND_ORDER[kindOf(left)] - KIND_ORDER[kindOf(right)]
  if (byKind !== 0) return byKind
  const byTime = BigInt(right.last_seen_ms) - BigInt(left.last_seen_ms)
  return byTime > 0n ? 1 : byTime < 0n ? -1 : 0
}

/**
 * The inbox in the order it is shown: kind first, because what is waiting on a person outranks
 * what is only waiting, then the most recent within a kind.
 */
export function order(inbox: AttentionReadResult, nowMs: number): readonly AttentionRow[] {
  return [...inbox.items].sort(byUrgency).map((item) => present(item, nowMs))
}

/** The host a row belongs to. A host in use has no reference to name: it is already the one in use. */
export interface HostTag {
  readonly reference: string | null
  readonly name: string
}

/** A row, with the host it is from and the numbers that host gives its sessions. */
export interface HostedRow {
  readonly row: AttentionRow
  readonly host: HostTag
  readonly numbers: ReadonlyMap<string, string>
}

/** The rows of several hosts in the order they are shown: by kind, then the most recent. */
export function orderAcrossHosts(rows: readonly HostedRow[]): readonly HostedRow[] {
  return [...rows].sort((left, right) => byUrgency(left.row.item, right.row.item))
}

/**
 * What the inbox says of a host this device is out of contact with: for how long when it knows, and
 * that nothing here says its processes stopped. Lost contact is a fact about the connection.
 */
export function contactWords(sinceMs: number | null, nowMs: number): string {
  const lost =
    sinceMs === null ? 'No contact.' : `No contact for ${describeElapsed(nowMs - sinceMs)}.`
  return `${lost} Its sessions may still be running; nothing here says they are not.`
}

/**
 * What the inbox says a host that answered and refused refused, as the row's title: the request of
 * the visit it refused, so that a host that would not say who it is is not said to have refused its
 * inbox. A refusal that names no request is said of the device.
 */
export function refusalTitle(host: string, request: RefusedRequest | null): string {
  switch (request) {
    case 'connection':
      return `${host} did not take this device’s connection`
    case 'host_info':
      return `${host} refused to say who it is`
    case 'session_open':
      return `${host} refused to open a session for this device`
    case 'attention_read':
      return `${host} refused to show its inbox`
    case null:
      return `${host} refused this device`
  }
}

/**
 * What the inbox says of a host that answered and refused, under the title: the host's own words
 * and what the person can do, then that this is not lost contact and says nothing of its sessions.
 */
export function refusalWords(refusal: HostError | null): string {
  const said = (refusal === null ? 'It did not say why.' : failureMessage(refusal)).trimEnd()
  const ended = /[.!?…]$/.test(said) ? said : `${said}.`
  return `${ended} It answered, so contact is not lost. Its sessions may still be running; nothing here says they are not.`
}

/** The counts of two inboxes together. */
export function addCounts(left: AttentionCounts, right: AttentionCounts): AttentionCounts {
  return {
    pending_decision: left.pending_decision + right.pending_decision,
    agent_waiting: left.agent_waiting + right.agent_waiting,
    failed_action: left.failed_action + right.failed_action,
    unknown_result: left.unknown_result + right.unknown_result,
    results_not_read: left.results_not_read + right.results_not_read,
    awaiting_review: left.awaiting_review + right.awaiting_review,
    disconnected: left.disconnected + right.disconnected,
    automation_notice: left.automation_notice + right.automation_notice,
    notice: left.notice + right.notice,
    actionable: left.actionable + right.actionable
  }
}

/** How many items of each kind there are, which is what the tab badge counts. */
export interface AttentionCounts {
  readonly pending_decision: number
  readonly agent_waiting: number
  readonly failed_action: number
  readonly unknown_result: number
  readonly results_not_read: number
  readonly awaiting_review: number
  readonly disconnected: number
  readonly automation_notice: number
  readonly notice: number
  /**
   * What the badge shows: the things a person can act on, which are the decisions, the waiting
   * agents, the failed actions and the finished turns that name a session. A lost host is not one of
   * them.
   */
  readonly actionable: number
}

/**
 * The items a person can act on, which the badge counts: the decisions, the waiting agents, the
 * failed actions and the finished turns that name a session.
 */
export function actionableItems(inbox: AttentionReadResult): readonly AttentionItem[] {
  return inbox.items.filter((item) => {
    const kind = kindOf(item)
    return kind === 'pending_decision' || kind === 'agent_waiting' || kind === 'failed_action' || isFinishedTurn(item)
  })
}

/** Counts the inbox by kind. */
export function count(inbox: AttentionReadResult): AttentionCounts {
  const counts = {
    pending_decision: 0,
    agent_waiting: 0,
    failed_action: 0,
    unknown_result: 0,
    results_not_read: 0,
    awaiting_review: 0,
    disconnected: 0,
    automation_notice: 0,
    notice: 0
  }
  for (const item of inbox.items) counts[kindOf(item)] += 1
  return { ...counts, actionable: actionableItems(inbox).length }
}

/** The filters the inbox offers: every kind, and everything. */
export type AttentionFilter = 'all' | AttentionKind

/** Applies one filter. */
export function filter(
  rows: readonly AttentionRow[],
  chosen: AttentionFilter
): readonly AttentionRow[] {
  return chosen === 'all' ? rows : rows.filter((row) => row.kind === chosen)
}

/** What the inbox says when a filter leaves nothing. */
export function emptyMessage(chosen: AttentionFilter): string {
  switch (chosen) {
    case 'pending_decision':
      return 'No item here says that something is waiting for you.'
    case 'agent_waiting':
      return 'No item here says that an agent is waiting for you.'
    case 'failed_action':
      return 'No item here says that something did not finish.'
    case 'unknown_result':
      return 'No item here says that an action’s result is unknown.'
    case 'results_not_read':
      return 'No item here says that action results cannot be read.'
    case 'awaiting_review':
      return 'No item here says that finished work is ready to review.'
    case 'disconnected':
      return 'No item here says that a host is out of contact.'
    case 'automation_notice':
      return 'No item here says that a workflow raised a notice.'
    case 'notice':
      return 'No item here says that an application asked for attention.'
    case 'all':
      return 'No item here says that anything needs you.'
  }
}

/**
 * What the inbox as a whole says beyond its items: items it holds beyond what was read, what the
 * host let go to stay inside its bound, records it can no longer read, and quiet hours. Each is said
 * rather than hidden, because a shorter inbox that looked complete would be a claim nobody made.
 */
export function inboxNotes(inbox: AttentionReadResult): readonly string[] {
  const notes: string[] = []
  if (inbox.more) {
    notes.push('The host holds more items than this list shows.')
  }
  const dropped = Number(inbox.dropped)
  if (dropped > 0) {
    notes.push(
      `The host let ${dropped} older ${dropped === 1 ? 'item' : 'items'} go to stay inside its limit.`
    )
  }
  if (inbox.gaps.length > 0) {
    notes.push(
      'Some of the records these items come from are no longer readable. An item they could have resolved stays here.'
    )
  }
  if (inbox.quiet_now) {
    notes.push('Quiet hours are on. Nothing is dropped; sounds wait until they end.')
  } else if (inbox.quiet_hours !== null && !inbox.quiet_hours_provable) {
    notes.push(
      'This host cannot prove what its clock reads, so it delivers notifications rather than holding them for quiet hours.'
    )
  }
  return notes
}
