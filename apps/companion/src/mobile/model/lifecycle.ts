/**
 * Coming back: after a suspension, after the system reclaimed the process, after the network
 * changed under it, and after a cold start.
 *
 * KR-ACC-012 asks for all four to recover without a lost draft and without a false claim that an
 * action succeeded. Those are two different duties and this module keeps them apart.
 *
 * The drafts are kept by native code on this device, in the book the window holds
 * (`model/draft-book.ts`); what this module keeps in the WebView is the unresolved submissions. The
 * draft is durable and the association is not. A draft is this device's own record with its
 * own identity and revision; the attachment that presents it in an editor is a binding that the
 * connection owns. Losing the connection removes the binding and leaves the draft exactly as it
 * was. Coming back offers a rebind to a detached draft. The same authorised device against an
 * unchanged target gets one, and so does a draft that holds nothing or never learnt its
 * conversation, which takes the one that is current; a changed application or binding revision is
 * a conflict the person resolves, and a session that has gone orphans the draft. Nothing here
 * submits anything.
 *
 * An action is the other way round. The connection coming back is not an outcome. A submission
 * that was in flight when contact was lost is unresolved until a receipt says otherwise, and the
 * one thing this must never do is treat reconnection, or a network acknowledgement, as success.
 */

import { rebind, type Draft, type DraftTarget } from '../../model/drafts'
import { awaitsHost, submittedDraft, unresolved, type Submission } from '../../model/receipts'
import { SUBMISSIONS_KEY, readRecord, writeRecord, type DurableStore } from './store'

/** What put the application back in front of the person. */
export type Resumption =
  /** The process stayed alive; the operating system suspended and resumed it. */
  | 'suspended'
  /** A previous run existed and this is a new process: the system started it again. */
  | 'restarted'
  /** Wi-Fi became cellular, or the other way round: a new transport, the same process. */
  | 'network_changed'
  /** The person started the application from nothing. */
  | 'cold_start'

/** What the interface says about each. */
export function describeResumption(resumption: Resumption): string {
  switch (resumption) {
    case 'suspended':
      return 'Resumed'
    case 'restarted':
      return 'Started again'
    case 'network_changed':
      return 'The network changed'
    case 'cold_start':
      return 'Started'
  }
}

/** Everything the WebView keeps across a restart. */
export interface DurableState {
  readonly submissions: readonly Submission[]
  /**
   * The submissions that were out when this run was suspended or its network changed: an answer
   * could have been lost in that stop. Memory only. A submission made after it is not among them,
   * and neither is one still on its way over the connection it was sent on.
   */
  readonly outAtBreak: readonly string[]
}

/** Nothing kept. */
export const EMPTY_DURABLE_STATE: DurableState = { submissions: [], outAtBreak: [] }

/**
 * Keep unanswered actions and paired notes that still need a decision. After a restart
 * the host must confirm the original action again before the note can be released.
 *
 * Answers false when the record could not be written, which is this run having no durability
 * rather than having lost anything: what is in memory is still exactly what the person typed.
 */
export function persist(store: DurableStore, state: Pick<DurableState, 'submissions'>): boolean {
  const pending = state.submissions.filter(entry => awaitsHost(entry) ||
    (entry.state === 'applied' && entry.noteCheck && entry.actionId && entry.storedDraftId))
  const submissions = writeRecord(store, SUBMISSIONS_KEY, pending.map(entry =>
    entry.noteCheck ? { ...entry, noteCheck: undefined, state: 'unknown' } : entry
  ))
  return submissions && store.isDurable(SUBMISSIONS_KEY)
}

/**
 * Reads what the last run left, and puts it in the state a fresh process is actually in.
 *
 * Nothing is connected yet, so every submission that was in flight is of unknown outcome. That is a
 * recovery, not a failure, and not a claim. A submission that was still queued is one too: the phone
 * keeps it queued from the press until the host answers, so its request may have left.
 */
export function restore(store: DurableStore): DurableState {
  const submissions = readList<Submission>(
    store,
    SUBMISSIONS_KEY,
    (each) =>
      typeof each.localId === 'string' &&
      typeof each.text === 'string' &&
      typeof each.state === 'string'
  )
  return {
    outAtBreak: [],
    // A prompt kept from an earlier run was made before every refusal this run will keep, so it
    // carries no time of its own: a stamp ahead of this clock, from a clock that had stepped back,
    // would rank it above the action a refusal names.
    submissions: submissions.map((submission) => ({
      ...submission,
      shown: typeof submission.shown?.files === 'boolean' ? submission.shown : undefined,
      pairedDraft: submittedDraft(submission),
      noteCheck: undefined,
      state: 'unknown' as const,
      createdAtMs: 0
    }))
  }
}

/**
 * Reads a list of records, keeping only the entries that are the shape this build expects.
 *
 * A record is bytes a previous run wrote, and a build that mapped over whatever it found would
 * fail on the first entry that was not what it assumed. One unreadable entry is one lost draft,
 * not a broken application.
 */
function readList<T>(
  store: DurableStore,
  key: string,
  recognised: (value: Record<string, unknown>) => boolean
): T[] {
  const found = readRecord<unknown>(store, key)
  if (found.kind !== 'read' || !Array.isArray(found.value)) return []
  return found.value.filter(
    (each): each is T =>
      typeof each === 'object' && each !== null && recognised(each as Record<string, unknown>)
  )
}

/**
 * What a resumption does to the state in memory.
 *
 * A suspension and a network change keep the process, so the submissions are already here, and
 * the ones that are out are marked: their answer could have been lost in the stop. A cold start
 * and a termination have nothing in memory, so they read what was written. Every resumption takes
 * the drafts' associations away, which the window's book is told separately.
 */
export function onResume(
  resumption: Resumption,
  current: DurableState,
  store: DurableStore
): DurableState {
  if (resumption === 'cold_start' || resumption === 'restarted') return restore(store)
  const out = unresolved(current.submissions)
    .filter(awaitsHost)
    .map((submission) => submission.localId)
    .filter((localId) => !current.outAtBreak.includes(localId))
  return out.length === 0 ? current : { ...current, outAtBreak: [...current.outAtBreak, ...out] }
}

/** What the host reported about one draft's target when contact came back. */
export interface ObservedTarget {
  readonly draftId: string
  /** The target as it stands now, or null when the session has gone. */
  readonly target: DraftTarget | null
  /** The attachment that would present the draft again. */
  readonly attachmentId: string
}

/**
 * Offers each draft its rebind.
 *
 * This is where the specification's three outcomes are decided, and all three are decided by
 * comparing what the draft was written for with what the host now reports. None of them submits,
 * and none of them edits the text.
 */
export function rebindAll(
  drafts: readonly Draft[],
  observed: readonly ObservedTarget[]
): readonly Draft[] {
  const byId = new Map(observed.map((each) => [each.draftId, each]))
  return drafts.map((draft) => {
    const match = byId.get(draft.draftId)
    if (!match) return draft
    return rebind(draft, match.target, match.attachmentId)
  })
}

/** What a recovery left behind, which is what the banner reports. */
export interface RecoverySummary {
  /** Drafts that came through the break and are waiting to be bound to an editor again. */
  readonly kept: number
  readonly conflicted: number
  readonly orphaned: number
  readonly unresolvedActions: number
}

/**
 * Summarises what is still a consequence of a break.
 *
 * A draft that is bound is not a consequence of anything: it is a draft. Only the ones still
 * detached, conflicted or orphaned, and the actions with no confirmed outcome, are things the
 * person has not yet been told about, so those are the only things counted. A run in which
 * nothing broke therefore summarises to nothing and shows no banner.
 *
 * An action has no confirmed outcome only when its answer can no longer come on the connection it
 * was sent on: the host could not establish it, an earlier run sent it, or it was out when this
 * run was suspended or its network changed. A send on its way over a live connection is none of
 * these, and is not counted.
 */
export function summarise(state: DurableState, drafts: readonly Draft[]): RecoverySummary {
  return {
    kept: drafts.filter((draft) => draft.state === 'detached').length,
    conflicted: drafts.filter((draft) => draft.state === 'conflicted').length,
    orphaned: drafts.filter((draft) => draft.state === 'orphaned').length,
    unresolvedActions: unresolved(state.submissions)
      .filter(awaitsHost)
      .filter((submission) => submission.state === 'unknown' || state.outAtBreak.includes(submission.localId)).length
  }
}

/** What the recovery banner says, or null when there is nothing to say. */
export interface RecoveryBanner {
  readonly tone: 'accent' | 'warning'
  readonly title: string
  readonly detail: string
}

/**
 * The sentence shown after a recovery.
 *
 * It reports drafts and actions separately because they mean different things: a recovered draft
 * is a fact about this device, and an unresolved action is a question about a host. It never
 * reports an action as done.
 */
export function recoveryBanner(
  resumption: Resumption,
  summary: RecoverySummary
): RecoveryBanner | null {
  const parts: string[] = []
  if (summary.kept > 0) {
    parts.push(`${summary.kept} draft${summary.kept === 1 ? '' : 's'} kept`)
  }
  if (summary.conflicted > 0) {
    parts.push(
      `${summary.conflicted} need${summary.conflicted === 1 ? 's' : ''} a new destination`
    )
  }
  if (summary.orphaned > 0) {
    parts.push(`${summary.orphaned} lost ${summary.orphaned === 1 ? 'its' : 'their'} session`)
  }
  if (summary.unresolvedActions > 0) {
    parts.push(
      `${summary.unresolvedActions} action${summary.unresolvedActions === 1 ? '' : 's'} with no confirmed outcome`
    )
  }
  if (parts.length === 0) return null
  const needsAttention = summary.conflicted > 0 || summary.orphaned > 0
  return {
    tone: needsAttention || summary.unresolvedActions > 0 ? 'warning' : 'accent',
    title: describeResumption(resumption),
    detail: `${parts.join(', ')}. Nothing was sent again.`
  }
}
