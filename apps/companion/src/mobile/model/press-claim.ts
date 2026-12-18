/**
 * Who holds the action of a draft's marker once the marker goes.
 *
 * The device's record of a paired draft carries the action of the prompt that used it. Remove from phone
 * deletes that record, and with it the only copy of an action that the phone's own row of the prompt never
 * learnt. The press goes on only when something else holds the action: a row of the session, a row that the
 * marker's press made, or the host's own word that the action is settled.
 *
 * The marker names a row only when every check that identifies the press passes. The receipt that links a
 * row to the marker and the press that lets the marker go use the same checks.
 */

import type { Receipt } from '@kalareach/protocol'

import type { Conversation, ReceiptRead } from '../../model/receipt-reads'
import { awaitsHost, submittedDraft, type Submission } from '../../model/receipts'

/** The press that wrote the marker, as the device recorded it. */
export interface MarkedPress {
  readonly localId: string
  readonly draftId: string
  readonly revision: string
  readonly transferIds: readonly string[]
}

/** What stands between the marker's action and its loss. */
export type Claim =
  /** A row that still waits on the host names the action. */
  | { readonly kind: 'named' }
  /** The host has settled the action: nobody owes it an outcome. */
  | { readonly kind: 'settled' }
  /** The row that the marker's press made takes the action. */
  | { readonly kind: 'link'; readonly row: Submission }
  /** No row can hold the action and the host has not settled it. */
  | { readonly kind: 'open' }

/** What a press that lets the marker go finds: the action is kept, still open, or could not be saved. */
export type Hold = 'kept' | 'open' | 'unsaved'

const FINAL: readonly Receipt['state'][] = ['applied', 'refused', 'rejected']

/** The method that the press of a prompt row sent: Queue or Send. */
export function methodOf(row: Submission): 'agent.prompt.queue' | 'agent.prompt.submit' {
  return row.shown?.queued ? 'agent.prompt.queue' : 'agent.prompt.submit'
}

/**
 * The one row that the marker's press made, or null. The press ID names exactly one row; the row waits with
 * no action and no share; and its recorded draft, revision, ordered files and destination are those of the
 * marker and of the conversation that is live now.
 */
export function rowOfPress(
  rows: readonly Submission[],
  original: MarkedPress | null,
  live: Conversation
): Submission | null {
  if (!original) return null
  const made = rows.filter((row) => row.localId === original.localId)
  const row = made.length === 1 ? made[0] : undefined
  const copy = row && submittedDraft(row)
  const sent = row?.sentTo
  return row && copy && row.state === 'unknown' && row.actionId === null && row.grantId === null &&
    sent?.applicationInstanceId && sent.agentBindingRevision &&
    sent.applicationInstanceId === live.applicationInstanceId &&
    sent.agentBindingRevision === live.agentBindingRevision &&
    copy.draftId === original.draftId && copy.revision === original.revision &&
    copy.transferIds.length === original.transferIds.length &&
    copy.transferIds.every((id, i) => id === original.transferIds[i]) ? row : null
}

/**
 * Where the action of a marker can live, among the rows of the marker's session. A read of the action that
 * names another method than the press sent leaves the row out: its action is another one.
 */
export function claimOf(
  rows: readonly Submission[],
  actionId: string,
  original: MarkedPress | null,
  live: Conversation,
  read: ReceiptRead | undefined
): Claim {
  const named = rows.find((row) => row.actionId === actionId)
  if (named) return awaitsHost(named) ? { kind: 'named' } : { kind: 'settled' }
  if (read && FINAL.includes(read.state)) return { kind: 'settled' }
  const row = rowOfPress(rows, original, live)
  return row && (read === undefined || read.method === methodOf(row)) ? { kind: 'link', row } : { kind: 'open' }
}
