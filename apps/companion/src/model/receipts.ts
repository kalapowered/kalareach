/**
 * Queued, sent, applied: what the person's own input is doing.
 *
 * Section 13 asks for these three as different states, and section 9 says where they come from. The
 * first is local: the text is in the composer and nothing has left this device. The second is a
 * request that is with the host. The third needs a receipt, and only a receipt: a network
 * acknowledgement says the bytes arrived, not that the agent took the prompt.
 *
 * The reconnect banner rests on the same rule. It reports what is unresolved; it never reports
 * success because a connection came back.
 */

import type { Receipt } from '@kalareach/protocol'

/**
 * What has happened to one thing the person sent.
 *
 * `refused` is the host's definite word that it did not happen. `not_taken` is the host saying it
 * cannot take it now: nothing took effect, and the same thing may be sent again. `unknown` is the
 * host saying it cannot establish whether it happened.
 */
export type InputState =
  | 'queued'
  | 'sent'
  | 'applied'
  | 'refused'
  | 'rejected'
  | 'not_taken'
  | 'unknown'

/**
 * How a message to a channel session that confirms nothing was handed over, kept in memory only.
 *
 * `keeping`: the answer is recorded and the device's store of channel messages is keeping the text.
 * `ended`: the store took it, so the row no longer holds the next message and is no longer counted
 * as waiting for the host. `released`: the host was asked, once, to let go of the action.
 */
export type ChannelMark = 'keeping' | 'ended' | 'released'

/** One submission the interface is tracking. */
export interface Submission {
  /** This device's own identity for the submission, which exists before an action does. */
  readonly localId: string
  /** The action identifier, once the request has been made. */
  readonly actionId: string | null
  /** The text or label the person will recognise. */
  readonly label: string
  /**
   * Exactly what was submitted.
   *
   * Kept until the outcome permits letting it go, because a refusal has to be able to give it
   * back, and the label above is a trimmed thing to show rather than the text itself.
   */
  readonly text: string
  /**
   * The opening of its session the submission was made under, when it was made under one: a result
   * that comes after the screen opened the session again settles this record, and is told apart from
   * the current opening's by this.
   */
  readonly opening?: string
  /** The share that opening ran under, or null for the pairing. */
  readonly grantId?: string | null
  /** Its current state. */
  readonly state: InputState
  /** The revision of the newest receipt this has taken, so that an older one never replaces it. */
  readonly revision?: string
  /**
   * The stored draft the prompt was sent from, when the device kept one for it. A phone keeps its
   * unresolved submissions across a restart, and this is how a prompt that is then said to have been
   * applied finds the draft that holds its text: the draft, and not any draft with the same words.
   */
  readonly storedDraftId?: string
  /** The conversation the prompt was sent to: a draft that has been sent to another one is not the prompt's. */
  readonly sentTo?: { readonly applicationInstanceId: string | null; readonly agentBindingRevision: string | null }
  /**
   * The stamp that puts this prompt in order against the host's refusals this window keeps
   * (`ReceiptReads.stamp`), which is never below an earlier stamp and so can be ahead of the clock.
   * It is zero for a prompt kept from an earlier run. It is not a time to show.
   */
  readonly createdAtMs: number
  /** The failure, when it has one. */
  readonly error: { readonly code: string; readonly message: string } | null
  /** Set once the text is handed over to the channel store: no text of the row returns to a composer. Memory only. */
  readonly channel?: ChannelMark
  /** The record of the send that this row's press wrote, which holds the next message to its session. Memory only. */
  readonly holdId?: string
}

/** Whether the row's text is, or is being, handed over: no text of it ever returns to a composer, and no later receipt acts on one. */
export function isHandOver(submission: Submission): boolean {
  return submission.channel !== undefined
}

/**
 * Whether the row has left the counts: its text is kept apart and it no longer holds the next
 * message, waits on the host, or is written for a restart. A row still being kept counts as an
 * unknown row until the store answers.
 */
export function isOutOfCounts(submission: Submission): boolean {
  return submission.channel === 'ended' || submission.channel === 'released'
}

/** Whether the host still owes this submission an outcome, and the interface still counts it. */
export function awaitsHost(submission: Submission): boolean {
  return (
    (submission.state === 'queued' || submission.state === 'sent' || submission.state === 'unknown') &&
    !isOutOfCounts(submission)
  )
}

/**
 * Whether a person may remove the record `holdId`: not while the row of this window that the record
 * was written for waits on the host's answer. Only a row whose outcome nobody could establish
 * (`unknown`) lets its record go, and so does a record that no row of this window belongs to, such as
 * one left by an earlier run.
 */
export function holdRemovable(submissions: readonly Submission[], holdId: string): boolean {
  const row = submissions.find((each) => each.holdId === holdId)
  return row === undefined || row.state === 'unknown'
}

/**
 * The state a receipt puts a submission in.
 *
 * `received`, `accepted` and `dispatching` are all "with the host and not done". `applied` is the
 * only one that means the effect happened. The rest are outcomes of their own, and `unknown` is
 * the one the interface must never round up: it is the state whose whole point is that nobody
 * knows.
 */
export function stateOfReceipt(receipt: Receipt): InputState {
  switch (receipt.state) {
    case 'received':
    case 'accepted':
    case 'dispatching':
      return 'sent'
    case 'applied':
      return 'applied'
    case 'refused':
      return 'refused'
    case 'rejected':
      return 'rejected'
    case 'unknown':
      return 'unknown'
    default:
      return 'unknown'
  }
}

/** What the interface says about a state. */
export function describeState(state: InputState): string {
  switch (state) {
    case 'queued':
      return 'Queued on this device'
    case 'sent':
      return 'Sent, waiting for the host'
    case 'applied':
      return 'Applied'
    case 'refused':
      return 'Refused by the host'
    case 'rejected':
      return 'Rejected'
    case 'not_taken':
      return 'Not taken for now'
    case 'unknown':
      return 'Outcome unknown'
  }
}

/** A submission that has not left this device. */
export function queued(
  localId: string,
  label: string,
  createdAtMs: number,
  text = label
): Submission {
  return { localId, actionId: null, label, text, state: 'queued', createdAtMs, error: null }
}

/** Whether an outcome means the submission did not happen and its text should come back. */
export function wasRefused(state: InputState): boolean {
  return state === 'refused' || state === 'rejected' || state === 'not_taken'
}

/** Records that the request has been made. */
export function sent(submission: Submission, actionId: string): Submission {
  return { ...submission, actionId, state: 'sent' }
}

/**
 * Records what a receipt said.
 *
 * The revision held is the newest one seen: an event can report where an action stands without
 * saying which revision of the record that is, and it must not make the submission forget the
 * revision it has, which is what puts an older record in its place.
 */
export function settled(submission: Submission, receipt: Receipt): Submission {
  return {
    ...submission,
    actionId: receipt.action_id,
    state: stateOfReceipt(receipt),
    error: receipt.error
      ? { code: String(receipt.error.code), message: String(receipt.error.message) }
      : null,
    revision: receipt.revision ?? submission.revision
  }
}

/**
 * What a settled submission means for the prompt it carried: whether the host took it, did not,
 * or nobody knows. Null while the host still has it, because a prompt the host has only accepted is
 * not yet a prompt it took.
 */
export function sendOutcomeOf(state: InputState): 'taken' | 'refused' | 'unknown' | null {
  switch (state) {
    case 'applied':
      return 'taken'
    case 'refused':
    case 'rejected':
    case 'not_taken':
      return 'refused'
    case 'unknown':
      return 'unknown'
    case 'queued':
    case 'sent':
      return null
  }
}

/**
 * Why nothing more is sent while an outcome is unknown, or null when none is.
 *
 * An action whose outcome nobody knows may have been dispatched, and the person's text comes back to
 * the composer: sending it again could run it twice. A later receipt settles it, or the host's
 * record of it when the interface asks, or a person who has checked sends it anyway, as an action of
 * its own that leaves this one listed as it is.
 */
export function unconfirmedReason(submissions: readonly Submission[]): string | null {
  const count = submissions.filter(
    (submission) => submission.state === 'unknown' && !isOutOfCounts(submission)
  ).length
  return count === 0 ? null : unconfirmedWords(count)
}

/** The sentence for `count` actions that have no confirmed outcome. */
export function unconfirmedWords(count: number): string {
  return `${count === 1 ? 'One action has' : `${String(count)} actions have`} no confirmed outcome yet. ${count === 1 ? 'It' : 'They'} may still run, so sending again could make the work happen twice.`
}

/** What the way past that hold is called: the person has looked, and takes the risk. */
export const SEND_ANYWAY_WORDS = 'I checked; send anyway'

/** Whether the host will not change what it said of an action: applied, refused or rejected. */
function isFinal(state: InputState): boolean {
  return state === 'applied' || state === 'refused' || state === 'rejected'
}

/** Whether `revision` is a receipt revision older than `held`; a revision that is not one is never older. */
function isOlder(revision: string | undefined, held: string | undefined): boolean {
  if (revision === undefined || held === undefined) return false
  try {
    return BigInt(revision) < BigInt(held)
  } catch {
    return false
  }
}

/**
 * What a receipt that arrives later does to a submission: by an event, or because the host's record
 * of the action was read.
 *
 * It never goes back. A final state is terminal; a receipt older than the one already taken says
 * less than it, and an answer read before an event may arrive after it; and an outcome nobody knows
 * stays unknown until the host says it was applied or refused, so that a record that still reads
 * `accepted` does not lift the hold on sending it again.
 */
export function applyReceipt(submission: Submission, receipt: Receipt): Submission {
  if (isFinal(submission.state)) return submission
  if (isOlder(receipt.revision, submission.revision)) return submission
  const next = settled(submission, receipt)
  if (submission.state === 'unknown' && !isFinal(next.state)) return submission
  // A record that says what the submission already says is not news: the same submission comes
  // back, so that reading the host's record again changes nothing.
  return next.state === submission.state &&
    next.revision === submission.revision &&
    next.actionId === submission.actionId &&
    next.error?.code === submission.error?.code &&
    next.error?.message === submission.error?.message
    ? submission
    : next
}

/**
 * What is known of a request that failed, as native code says it (the `outcome` of its failure):
 * `refused` is that the computer answered and refused it, `not_sent` is proof that nothing of it
 * left this device, and `unknown` is everything else, a lost answer among it. Only the first two
 * let the person ask again.
 */
export type Known = 'refused' | 'not_sent' | 'unknown'

/** Whether a value is one of the three words of `Known`. */
export function isKnown(value: unknown): value is Known {
  return value === 'refused' || value === 'not_sent' || value === 'unknown'
}

/**
 * What the page says of a prompt of which nothing is known: where the outcome shows. It offers
 * nothing again: a retry sentence would, and so the words of a failure are not used for it.
 */
export const UNKNOWN_OUTCOME_WORDS = 'Not known if that was sent. The conversation shows it.'

/**
 * What the page says of an answer to an approval or a question of which nothing is known: the one
 * way on, and where it is done. The agent asks in its own terminal too, so a request that still
 * waits can be answered there; the list shows it only while it waits.
 */
export const ANSWER_UNKNOWN_WORDS = 'Not known if your answer arrived. If it still waits, answer it in the terminal.'

/**
 * What the page says of a close of which nothing is known: the one act, with the launch, that stays
 * possible after `unknown` (the launch is offered again only after a new read of the prompt).
 *
 * The evidence: each press of Close makes a request of its own (the close command passes no earlier
 * action, so the second press is not a repeat of the first). The controller forwards a mutation for a
 * session whose worker is gone as `ControllerError::SessionClosed` (`forwarded_mutation` in
 * `net/dispatch/forwarding.rs`), a definite code; where the closure is recorded the refusal is
 * `SESSION_CLOSED`, otherwise `UNKNOWN_SESSION` (`closed_or` in `service/close.rs`). A close that was
 * accepted and is still closing is accepted again the same way (`kr-worker` `service.rs`, the
 * `closing` state). So a second close is never a second effect, and the computer's refusal of it is
 * told as a refusal. The words say where the outcome shows (the list of sessions) and never ask for
 * the act again: the control stays, and the words do not point at it.
 */
export const CLOSE_UNKNOWN_WORDS = 'Not known if the session closed. The list of sessions shows it.'

/**
 * What is known of a request whose call failed with `failure`: the ONE reader of it.
 *
 * `sent` is whether the request had left with the call: a caller sets it where the act's own call
 * is made, and not for a read that comes before. Before then the act never ran, so nothing was
 * sent whatever failed, and a failed read never holds the act. After it the failure's own word
 * decides; a value that carries none (a throw of the platform or of the page, a call that was cut
 * off) says nothing of what the computer did, so it is unknown.
 */
export function outcomeOf(failure: unknown, sent: boolean): Known {
  if (!sent) return 'not_sent'
  const word = typeof failure === 'object' && failure !== null ? (failure as { outcome?: unknown }).outcome : undefined
  return isKnown(word) ? word : 'unknown'
}

/**
 * Records a failure the request itself produced, with what is known of it (`outcomeOf`).
 *
 * `retry` is the retry category of the host's code, as native code hands it over. Only the
 * computer's definite word is a refusal. A submission of which nothing is known stays unknown: the
 * interface asks what became of it rather than telling the person it failed. One the computer
 * cannot take for now, or that never left, is not taken, and is not called refused: it may be sent
 * again.
 */
export function failed(
  submission: Submission,
  known: Known,
  error: { code: string; message: string; retry: string | null }
): Submission {
  const state: InputState =
    known === 'unknown'
      ? 'unknown'
      : known === 'not_sent' || error.retry === 'transient'
        ? 'not_taken'
        : 'refused'
  return { ...submission, state, error: { code: error.code, message: error.message } }
}

/** A reason as the first word of a sentence. */
function sentence(reason: string): string {
  return reason.charAt(0).toUpperCase() + reason.slice(1)
}

/**
 * The submissions that are not finished. A submission that a host's answer no longer concerns
 * (`awaitsHost` is false for it) is among them until its release; what counts only the ones the host
 * still has to answer filters with `awaitsHost`: the reconnect banner, what a restart keeps, and
 * the phone's count and its list of what waits.
 */
export function unresolved(submissions: readonly Submission[]): readonly Submission[] {
  return submissions.filter(
    (submission) =>
      submission.state === 'queued' || submission.state === 'sent' || submission.state === 'unknown'
  )
}

/** What to do about a host that is out of contact: the banner takes plain text, so the command is plain. */
const NEXT_STEP = 'Check that the computer is on and online. To find the cause, run kr doctor on that computer.'

/**
 * What the reconnect banner says.
 *
 * It never says an action succeeded. While anything is unresolved it says so and counts them; when
 * nothing is, it says the connection is back and nothing more. Before anything has answered
 * whether the host is in contact, `connected` is null and it says nothing at all: neither contact
 * nor its loss is known yet.
 *
 * A caller says which loss it speaks of. By default `connected: false` is the connection to the
 * host being down. `ownLink` is given instead when a session's own connection is the one that is
 * down while the host is in contact; its `noRoom` is the reason that connection was not made when
 * that reason is a limit on connections, the host's or this computer's: the banner then names the
 * limit in place of contact lost, and promises no time.
 *
 * `nextStep` adds what to do about a host that is out of contact. It is said only for the
 * connection to the host being down: where the host is in contact, the same words would be false.
 */
export function reconnectBanner(
  connected: boolean | null,
  submissions: readonly Submission[],
  ownLink: { readonly noRoom: string | null } | null = null,
  nextStep = false
): { readonly tone: 'warning' | 'accent'; readonly title: string; readonly detail: string } | null {
  if (connected === null) return null
  const pending = unresolved(submissions).filter(awaitsHost)
  if (!connected) {
    const noRoom = ownLink?.noRoom ?? null
    const named = nextStep && ownLink === null
    return {
      tone: 'warning',
      title: noRoom === null ? 'Not in contact with this host' : sentence(noRoom),
      detail:
        pending.length > 0
          ? `${pending.length} ${pending.length === 1 ? 'action has' : 'actions have'} no confirmed outcome. Their processes may still be running.${named ? ` ${NEXT_STEP}` : ''}`
          : named
            ? `Its processes may still be running. ${NEXT_STEP}`
            : 'Its processes may still be running. Nothing here says they are not.'
    }
  }
  if (pending.length > 0) {
    return {
      tone: 'accent',
      title: 'Connected again',
      detail: `${pending.length} ${pending.length === 1 ? 'action is' : 'actions are'} still waiting for a receipt. The connection coming back is not an outcome.`
    }
  }
  return null
}

/**
 * What a mutation's answer carries: the receipt, the method's own result, or only the action's
 * identity when the host never confirmed what became of it.
 */
export interface Answer {
  readonly receipt: Receipt | null
  readonly value: unknown
  readonly action_id: string | null
  /** Whether the answer was lost; false is the worker's own word. See `Settled`. */
  readonly answer_lost?: boolean
}

/**
 * The state one answer puts a submission in.
 *
 * A receipt says it in its own state. A host answers with the method's own result only for an
 * action it performed, so a result is applied. An answer that carries neither is an action whose
 * outcome nobody knows, which is never rounded up to a success or down to a refusal.
 */
export function answeredState(answer: Answer): InputState {
  if (answer.receipt !== null) return stateOfReceipt(answer.receipt)
  if (answer.value !== null && answer.value !== undefined) return 'applied'
  return 'unknown'
}

/**
 * What one answer means, in words.
 *
 * Only an applied action is completion. Everything else is named for what it is, because "waiting"
 * for an outcome the host has already refused is the one thing the receipt contract exists to
 * prevent.
 */
export function outcomeMessage(done: string, answer: Answer): string {
  switch (answeredState(answer)) {
    case 'applied':
      return `${done}.`
    case 'refused':
      return 'The host refused that.'
    case 'rejected':
      return 'The host rejected that.'
    case 'not_taken':
      return 'The host could not take that now.'
    case 'unknown':
      return 'The host could not confirm what became of that.'
    case 'queued':
    case 'sent':
      return 'Sent. Waiting for the host to confirm.'
  }
}

/** What an answer says when a channel took it and the host's own word is that nothing confirms it. */
export const CHANNEL_ANSWER_WORDS =
  'The host cannot tell whether Claude Code took this answer. Claude Code does not confirm answers. If the request still waits in its terminal, answer it there.'

/** What stays beside a request whose answer a channel took, for as long as the host lists it. */
export const CHANNEL_ANSWER_LINE =
  'The host cannot tell whether Claude Code took the answer to this request. If it still waits in its terminal, answer it there.'

/** What stands for the answers beyond the lines kept one by one: how many there are, and what to do. */
export function channelAnswersRest(count: number): string {
  return count === 1
    ? 'One more answer is in the same state: the host cannot tell whether Claude Code took it. If that request still waits in its terminal, answer it there.'
    : `${String(count)} more answers are in the same state: the host cannot tell whether Claude Code took them. If those requests still wait in its terminal, answer them there.`
}

/**
 * Whether an answer ended as a channel end: the host's own word, not a lost answer, says the
 * outcome is unknown, the request's package takes messages and answers over a channel that
 * confirms nothing (`viaChannel`), and the action has an identity to keep the text under. A lost
 * answer, an answer with no action, and every unknown outcome of another package, are not.
 */
export function endsAsChannelEnd(answer: Answer, viaChannel: boolean): boolean {
  return (
    answeredState(answer) === 'unknown' &&
    answer.answer_lost === false &&
    viaChannel &&
    answer.action_id !== null
  )
}

/**
 * How an answer reads. Only an applied action is completion; anything still with the host is
 * pending, and a pending outcome wearing a completion mark is the same false claim in another
 * shape.
 */
export function outcomeTone(answer: Answer): 'success' | 'danger' | 'pending' {
  switch (answeredState(answer)) {
    case 'applied':
      return 'success'
    case 'queued':
    case 'sent':
      return 'pending'
    case 'refused':
    case 'rejected':
    case 'not_taken':
    case 'unknown':
      return 'danger'
  }
}

/**
 * Records what one answer said about a submission: its receipt's state, applied for a host's own
 * result, and unknown for an answer that carried only the action's identity.
 */
export function answered(submission: Submission, answer: Answer): Submission {
  if (answer.receipt !== null) return settled(submission, answer.receipt)
  const identified =
    answer.action_id === null ? submission : { ...submission, actionId: answer.action_id }
  return { ...identified, state: answeredState(answer), error: null }
}
