/**
 * Asking the host what became of an action.
 *
 * A request whose answer never came as a receipt, or came as only its identity, is not asked again:
 * section 9 lets the host reconcile it later, and the host keeps what it recorded of it, readable
 * under the same authority. So while the host is reached the interface reads that record for each
 * action it has no outcome for, and takes what it finds as a receipt that arrived.
 *
 * An action can stay without an outcome for as long as the host takes, so the reads slow down: each
 * pass waits twice as long as the one before, up to a ceiling. A person who opens the session, or
 * comes back to the page, is answered at once and starts again at the quick pace; so does an action
 * that has just been sent.
 */

import { useEffect, useRef } from 'react'

import type { Receipt } from '@kalareach/protocol'

import { failureCode, failureWords, isHostError, type HostPort } from '../host/port'
import type { Draft } from '../model/drafts'
import {
  supersessionFor,
  type Conversation,
  type ReceiptReads,
  type Supersession
} from '../model/receipt-reads'
import { applyReceipt, isInterruptSubmission, type Submission } from '../model/receipts'
import type { OpeningGate } from './agent'
import { readOnCadence } from './cadence'
import { useApp } from './state'

/** How long after the first read of an action's record the next one starts. */
export const RECEIPT_READ_FIRST_MS = 4_000

/** The longest wait between two reads of an action's record. */
export const RECEIPT_READ_LONGEST_MS = 60_000

/** Whether the host may still change what it recorded of a submission's action. */
export function awaitsReceipt(submission: Submission): boolean {
  return (
    submission.actionId !== null &&
    (submission.state === 'sent' || submission.state === 'unknown')
  )
}

// A released phone could send before the note was saved. On restore, wait for
// the paired file list (null until read) if neither the row nor a note ID tells us.
export function mayHaveFiles(row: Submission, retainedFiles: boolean | null): boolean | null {
  if (isInterruptSubmission(row)) return false
  if (row.pairedDraft !== undefined) return true
  if (row.shown !== undefined) return row.shown.files
  if (row.storedDraftId !== undefined) return true
  return row.createdAtMs === 0 ? retainedFiles : false
}

// Only native storage can distinguish a missing proof from a failed read.
// An ordinary answer reports an action's status. It cannot remove a paired note.
export async function readFilePrompt(
  port: HostPort, params: { session_id: string; action_id: string }, opening: string | undefined,
  mayReadStatus: () => boolean
) {
  try {
    const { receipt } = await port.actionRead(params, opening, 'pairedDraft')
    return { receipt, statusOnly: false }
  } catch (failure) {
    if (!isHostError(failure) || failure.code !== 'OUTCOME_UNKNOWN' ||
      failure.noPairedProof !== true || !mayReadStatus()) throw failure
    const { receipt } = await port.actionRead(params, opening)
    if (receipt.method_version !== 1 || (receipt.method !== 'agent.prompt.submit' &&
      receipt.method !== 'agent.prompt.queue')) throw new Error('Invalid prompt receipt', { cause: failure })
    return { receipt, statusOnly: true }
  }
}

/**
 * Reads the record of every action of `sessionId` that has no outcome yet, while the host is
 * reached, and hands `onReceipt` each record that says more than the submission does.
 *
 * A screen with an opening reads under its token, and only while the host says the opening is
 * open: the host decides the read over the session under the standing it holds now, so an opening
 * that is over, refused or being taken up again reads nothing and reads at once when it is open.
 */
export function useReceiptReads({
  sessionId,
  connected,
  submissions,
  onReceipt,
  gate,
  paired = false,
  holdsDraft = false
}: {
  readonly sessionId: string
  readonly connected: boolean | null
  readonly submissions: readonly Submission[]
  readonly onReceipt: (localId: string, receipt: Receipt, statusOnly: boolean) => void
  readonly gate?: OpeningGate
  readonly paired?: boolean
  readonly holdsDraft?: boolean
}): void {
  const { port, account, receiptReads, uploads } = useApp()
  const owed = submissions.filter(awaitsReceipt)
  // What the next read asks about, as of that read; and what changes whether a read is owed at all.
  const latest = useRef(owed)
  const settle = useRef(onReceipt)
  useEffect(() => {
    latest.current = owed
    settle.current = onReceipt
  })
  const owing = owed.map((each) => `${each.localId}|${each.actionId ?? ''}`).join(',')
  const token = gate === undefined ? undefined : (gate.token ?? undefined)
  const waiting = gate !== undefined && (gate.token === null || !gate.running)
  useEffect(() => {
    if (connected !== true || owing === '' || waiting) return
    // The wait before the next read: the first pace at the start, then twice as long after each.
    let wait = RECEIPT_READ_FIRST_MS
    // False once the view is gone: a pass that is in the middle of its reads makes no more.
    let live = true
    const reads = readOnCadence(
      async () => {
        for (const each of latest.current) {
          // A hidden page reads nothing, and neither does a view that has been left.
          if (!live || document.visibilityState === 'hidden') return
          if (each.actionId === null) continue
          const owner = account.current
          const changes = account.changes
          const current = () => live && owner === account.current && changes === account.changes
          try {
            const params = { action_id: each.actionId, session_id: sessionId }
            const files = paired && mayHaveFiles(each, uploads.ready(sessionId) ? holdsDraft : null)
            if (files === null) continue
            const record = files
              ? await readFilePrompt(port, params, token, current)
              : { ...await port.actionRead(params, token), statusOnly: false }
            if (!current()) return
            // What the host said is kept as it was read, whatever the submission makes of it: a later
            // prompt quotes the revision the person was shown, and that is the newest one read.
            if (record.receipt.action_id !== each.actionId) continue
            if (!receiptReads.note(record.receipt)) continue
            // Only a record that says more than the submission does is taken, so that a read of the
            // same answer again changes nothing.
            if (applyReceipt(each, record.receipt) !== each) settle.current(each.localId, record.receipt, record.statusOnly)
          } catch (failure) {
            // A verified refusal that waits for the draft check is not the host still working. An
            // answer to a read that the account or the screen has left since is kept out, as any other.
            if (current() && isHostError(failure) && failure.heldRefusal === true) receiptReads.stopProcessing(each.actionId)
            // The host is not asked twice as fast for failing: the next read is a wait away.
          }
        }
      },
      () => {
        const next = wait
        wait = Math.min(wait * 2, RECEIPT_READ_LONGEST_MS)
        return next
      }
    )
    // A page shown again is read at once by the cadence, and is a person coming back: the quick pace.
    const shown = () => {
      if (document.visibilityState === 'visible') wait = RECEIPT_READ_FIRST_MS
    }
    document.addEventListener('visibilitychange', shown)
    // A refusal that came of a record having moved is answered by reading it again at once.
    const stopAsking = receiptReads.whenAskedAgain(sessionId, () => {
      wait = RECEIPT_READ_FIRST_MS
      reads.now()
    })
    reads.now()
    return () => {
      live = false
      stopAsking()
      document.removeEventListener('visibilitychange', shown)
      reads.stop()
    }
  }, [account, connected, holdsDraft, owing, paired, port, receiptReads, sessionId, token, uploads, waiting])
}

/** What reading the earlier prompt's record before a later prompt is sent came to. */
export type QuoteAfterReading =
  /** Send the prompt, naming `quote` when it is not null. */
  | { readonly kind: 'quote'; readonly quote: Supersession | null }
  /** The host has since said what became of the earlier prompt: show it, and send nothing. */
  | { readonly kind: 'settled'; readonly localId: string; readonly receipt: Receipt }
  /** An earlier prompt that this run has no read of could not be read, or the account changed meanwhile: send nothing. */
  | { readonly kind: 'unread' }

/**
 * Reads the record of the earlier prompt a later one would name, so that the later request quotes
 * the revision the host holds now.
 *
 * A prompt restored from an earlier run, whose outcome nobody knows, has no read in this run, and so
 * neither a quote nor a hold: each is read first, and nothing is sent when one cannot be. The page
 * quotes what it read last, and that read can be seconds old, or lost to a restart of the
 * worker that noted what this device was shown. The earlier prompt `supersessionFor` picks stays
 * the one asked about. A record that still says unknown is quoted at the revision just read. One
 * that has become applied or refused is not quoted and sends nothing: the person has not seen what
 * it came to, and a prompt sent past an applied one could run the work twice. A record that says
 * only that the host has the action stands in no prompt's way, so nothing is named, and the host
 * decides. A host that cannot be asked now leaves the last read as the quote, which the host admits
 * only while its record is still that one.
 *
 * `current` says whether the account, the sign-in and the screen's opening are still those of the
 * press: nothing a read answers is kept after it says no.
 */
export async function readBeforeQuoting({
  port,
  receiptReads,
  sessionId,
  opening,
  submissions,
  to,
  current
}: {
  readonly port: HostPort
  readonly receiptReads: ReceiptReads
  readonly sessionId: string
  readonly opening: string | undefined
  readonly submissions: readonly Submission[]
  readonly to: Conversation
  readonly current: () => boolean
}): Promise<QuoteAfterReading> {
  for (const each of submissions) {
    // Only a row kept from an earlier run (stamped zero when restored; a prompt of this run is always
    // stamped above zero) has no read to stand on: a prompt of this run whose record cannot be read is
    // left to the host, as before.
    if (each.createdAtMs !== 0 || each.state !== 'unknown' || each.actionId === null || isInterruptSubmission(each) ||
      receiptReads.read(each.actionId) !== undefined) continue
    try {
      const { receipt } = await port.actionRead({ action_id: each.actionId, session_id: sessionId }, opening)
      if (!current() || receipt.action_id !== each.actionId || !receiptReads.note(receipt)) return { kind: 'unread' }
      // The host has said what became of it: the same note is not sent again past that.
      if (saysWhatBecame(receipt)) return { kind: 'settled', localId: each.localId, receipt }
    } catch (failure) {
      // The host's own word that it holds no record of the action is an answer, not a read that
      // failed: nothing of it is uncertain at the host, so no quote names it and the host decides.
      if (!current()) return { kind: 'unread' }
      if (!hostHoldsNoReceipt(failure)) return { kind: 'unread' }
    }
  }
  const named = supersessionFor(submissions, receiptReads, to)
  if (named === null) return { kind: 'quote', quote: null }
  const earlier = submissions.find((each) => each.actionId === named.action_id)
  if (earlier === undefined) return { kind: 'quote', quote: named }
  let receipt: Receipt
  try {
    receipt = (await port.actionRead({ action_id: named.action_id, session_id: sessionId }, opening))
      .receipt
  } catch {
    return { kind: 'quote', quote: named }
  }
  if (!current()) return { kind: 'unread' }
  // A read older than the newest one is kept out, and the newest is what the quote names.
  if (!receiptReads.note(receipt)) return { kind: 'quote', quote: named }
  if (receipt.state === 'unknown') {
    return { kind: 'quote', quote: { action_id: named.action_id, revision: receipt.revision } }
  }
  if (saysWhatBecame(receipt)) return { kind: 'settled', localId: earlier.localId, receipt }
  return { kind: 'quote', quote: null }
}

/** Whether the host answered that it holds no receipt for the action asked about. */
function hostHoldsNoReceipt(failure: unknown): boolean {
  return failureCode(failure) === 'INVALID_ARGUMENT' && failureWords(failure).startsWith('no receipt for action')
}

/** Whether a record says that the host applied, refused or rejected the action. */
function saysWhatBecame(receipt: Receipt): boolean {
  return receipt.state === 'applied' || receipt.state === 'refused' || receipt.state === 'rejected'
}

/**
 * What a prompt sent from a draft depends on, as one text: the revision, which moves with every edit
 * of the text, and the files on the draft, which do not move it. A press that reads the earlier
 * record before it sends takes this at the press and again after the read, and sends nothing when
 * the two differ: what the person changed meanwhile is theirs, and the next press sends it.
 */
export function draftMark(draft: Draft): string {
  return `${String(draft.revision)}|${draft.attachments.map((each) => each.localId).join(',')}`
}
