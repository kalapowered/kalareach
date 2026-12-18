import { expect, it } from 'vitest'

import { claimOf, methodOf, rowOfPress, type MarkedPress } from '../../src/mobile/model/press-claim'
import type { ReceiptRead } from '../../src/model/receipt-reads'
import type { Submission } from '../../src/model/receipts'

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const PRESS = 'local:' + SESSION + ':8a7b6c50-22bb-4c3d-8e4f-000000000301'
const NOTE = '8a7b6c50-22bb-4c3d-8e4f-000000000401'
const DRAFT = '8a7b6c50-22bb-4c3d-8e4f-000000000501'
const FILE = '8a7b6c50-22bb-4c3d-8e4f-000000000801'
const INSTANCE = '8a7b6c50-22bb-4c3d-8e4f-000000000601'
const ACTION = '8a7b6c50-22bb-4c3d-8e4f-000000000701'
const live = { applicationInstanceId: INSTANCE, agentBindingRevision: '3' }
const marker: MarkedPress = { localId: PRESS, draftId: DRAFT, revision: '4', transferIds: [FILE] }

function row(change: Partial<Submission> = {}): Submission {
  return {
    localId: PRESS, actionId: null, label: 'Check this', text: 'Check this', state: 'unknown', createdAtMs: 0,
    error: null, grantId: null, storedDraftId: NOTE, shown: { after: null, files: true, queued: false },
    pairedDraft: { noteId: NOTE, draftId: DRAFT, revision: '4', transferIds: [FILE] },
    sentTo: { applicationInstanceId: INSTANCE, agentBindingRevision: '3' },
    ...change
  }
}

function read(state: ReceiptRead['state'], method = 'agent.prompt.submit'): ReceiptRead {
  return { method, state, revision: '2', updatedAtMs: '1' }
}

it('names the one row that the marker\'s press made', () => {
  expect(rowOfPress([row()], marker, live)).toEqual(row())
})

for (const [name, change, original, now] of [
  ['another press', { localId: PRESS + '-other' }, marker, live],
  ['an answered row', { actionId: ACTION }, marker, live],
  ['a settled row', { state: 'refused' as const }, marker, live],
  ['a row under a share', { grantId: 'share' }, marker, live],
  ['another draft', { pairedDraft: { noteId: NOTE, draftId: NOTE, revision: '4', transferIds: [FILE] } }, marker, live],
  ['another revision', { pairedDraft: { noteId: NOTE, draftId: DRAFT, revision: '5', transferIds: [FILE] } }, marker, live],
  ['other files', { pairedDraft: { noteId: NOTE, draftId: DRAFT, revision: '4', transferIds: [NOTE] } }, marker, live],
  ['another destination', {}, marker, { ...live, applicationInstanceId: NOTE }],
  ['another binding', {}, marker, { ...live, agentBindingRevision: '4' }],
  ['no destination now', {}, marker, { applicationInstanceId: null, agentBindingRevision: null }],
  ['no marker press', {}, null, live]
] as const) {
  it('names no row for ' + name, () => {
    expect(rowOfPress([row(change)], original, now)).toBeNull()
  })
}

it('names no row when two rows carry the press', () => {
  expect(rowOfPress([row(), row()], marker, live)).toBeNull()
})

it('keeps the action on a row that already names it, or on the host\'s word that it is settled', () => {
  expect(claimOf([row({ actionId: ACTION })], ACTION, marker, live, undefined)).toEqual({ kind: 'named' })
  expect(claimOf([row({ actionId: ACTION, state: 'applied' })], ACTION, marker, live, undefined)).toEqual({ kind: 'settled' })
  expect(claimOf([], ACTION, marker, live, read('refused'))).toEqual({ kind: 'settled' })
  expect(claimOf([], ACTION, marker, live, read('unknown'))).toEqual({ kind: 'open' })
})

it('links the press\'s row, and leaves the action open when a read names another method than the press sent', () => {
  expect(claimOf([row()], ACTION, marker, live, undefined)).toEqual({ kind: 'link', row: row() })
  expect(claimOf([row()], ACTION, marker, live, read('unknown'))).toEqual({ kind: 'link', row: row() })
  expect(claimOf([row({ shown: { after: null, files: true, queued: true } })], ACTION, marker, live, read('unknown')))
    .toEqual({ kind: 'open' })
  expect(claimOf([row({ shown: { after: null, files: true, queued: true } })], ACTION, marker, live,
    read('unknown', 'agent.prompt.queue'))).toMatchObject({ kind: 'link' })
  expect(methodOf(row())).toBe('agent.prompt.submit')
})
