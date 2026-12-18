/**
 * Who holds the action of a draft's marker once the marker goes.
 *
 * The device's record of a paired draft carries the action of the prompt that used it. Remove from phone
 * deletes that record, and with it the only copy of an action that the phone's own row of the prompt never
 * learnt. The press goes on only when something else holds the action: a row of the session, a row that the
 * marker's press made, or the host's own word that the action is settled.
 */

import type { Receipt } from '@kalareach/protocol'

import type { ReceiptRead } from '../../model/receipt-reads'
import { awaitsHost, type Submission } from '../../model/receipts'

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

/** Where the action of a marker can live, among the rows of the marker's session. */
export function claimOf(
  rows: readonly Submission[],
  actionId: string,
  original: MarkedPress | null,
  read: ReceiptRead | undefined
): Claim {
  const named = rows.find((row) => row.actionId === actionId)
  if (named) return awaitsHost(named) ? { kind: 'named' } : { kind: 'settled' }
  if (read && FINAL.includes(read.state)) return { kind: 'settled' }
  const made = original ? rows.filter((row) => row.localId === original.localId) : []
  const row = made.length === 1 ? made[0] : undefined
  return row && row.actionId === null && awaitsHost(row) ? { kind: 'link', row } : { kind: 'open' }
}
