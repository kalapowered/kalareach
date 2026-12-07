/**
 * Follows the answers that the host holds and has not finished with.
 *
 * An approval's answer can come back as received, accepted or dispatching, or lost with the action's
 * identity: the host has it, or may have it, and its record says later whether it was applied or
 * refused. The lock of such an answer reads that record through the application's own receipt
 * reads, on the same call that a conversation uses: the record is read at their pace, noted as it
 * was read, and read again at once when the host asks. A refusal frees the request to be answered
 * again, and an applied answer reads as taken.
 */

import type { ReactNode } from 'react'

import { useReceiptReads } from '../../app/receipts'
import { sendOutcomeOf, stateOfReceipt, type Submission } from '../../model/receipts'
import { useLockBook, type FollowedLock, type LockBook } from './locks'

/** The answer as the receipt reads track a submission: sent, with the action the host made of it. */
function submissionOf(each: FollowedLock): Submission {
  return {
    localId: `${each.where}|${each.kind}|${each.id}`,
    actionId: each.action,
    label: '',
    text: '',
    state: 'sent',
    createdAtMs: 0,
    error: null
  }
}

/** Reads the records of the answers of one session. */
function FollowSession({
  session,
  locks,
  connected,
  book
}: {
  readonly session: string
  readonly locks: readonly FollowedLock[]
  readonly connected: boolean | null
  readonly book: LockBook
}): ReactNode {
  useReceiptReads({
    sessionId: session,
    connected,
    submissions: locks.map(submissionOf),
    onReceipt: (localId, receipt) => {
      const lock = locks.find((each) => submissionOf(each).localId === localId)
      if (lock === undefined || !book.follows(lock.kind, lock.where, lock.id, receipt.action_id)) return
      // Only a final word changes the lock: a record that says nothing yet, or that the host cannot
      // establish, proves nothing, and the answer can still arrive.
      const outcome = sendOutcomeOf(stateOfReceipt(receipt))
      if (outcome === 'refused') book.refused(lock.kind, lock.where, lock.id)
      else if (outcome === 'taken') book.settled(lock.kind, lock.where, lock.id, 'taken')
    }
  })
  return null
}

/**
 * Reads the records of the answers on their way to the computer in use. An answer to another
 * computer's request is read when that computer is in use, because its host is the one that holds it.
 */
export function FollowedAnswers({
  computer,
  connected
}: {
  readonly computer: string
  readonly connected: boolean | null
}): ReactNode {
  const book = useLockBook()
  const bySession = new Map<string, FollowedLock[]>()
  for (const each of book.following()) {
    if (each.where !== computer) continue
    bySession.set(each.session, [...(bySession.get(each.session) ?? []), each])
  }
  return [...bySession].map(([session, locks]) => (
    <FollowSession key={session} session={session} locks={locks} connected={connected} book={book} />
  ))
}
