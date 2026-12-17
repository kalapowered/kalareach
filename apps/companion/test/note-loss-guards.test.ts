import type { Receipt } from '@kalareach/protocol'
import { expect, it, vi } from 'vitest'
import { readBeforeQuoting } from '../src/app/receipts'
import { fakeHost } from '../src/host/fake'
import type { HostPort } from '../src/host/port'
import { DraftBook } from '../src/model/draft-book'
import { edit, type DraftAttachment } from '../src/model/drafts'
import { ReceiptReads } from '../src/model/receipt-reads'
import { queued } from '../src/model/receipts'

const sessionId = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const instance = '8a7b6c50-22bb-4c3d-8e4f-000000000102'
const action = '8a7b6c50-22bb-4c3d-8e4f-000000000105'
const retryAction = '8a7b6c50-22bb-4c3d-8e4f-000000000106'
const shared = '8a7b6c50-22bb-4c3d-8e4f-000000000201'
const localId = 'local:' + sessionId + ':' + action
const retryId = 'local:' + sessionId + ':' + retryAction
const first = { applicationInstanceId: instance, agentBindingRevision: '1' }
const text = 'continue'

function file(id: string): DraftAttachment {
  return {
    localId: 'file-' + id, transferId: id, name: id + '.pdf', byteLen: 9, mediaType: 'application/pdf',
    presentedAsImage: false, upload: 'uploaded', acceptedUpstream: false,
    handle: {
      transfer_id: id, environment_id: 'e', byte_len: '9', content_digest: 'c'.repeat(43),
      declared_media_type: 'application/pdf', original_file_name: id + '.pdf',
      presented_as_image: false, session_id: null, preview: null,
      published_at_ms: '1', expires_at_ms: '2', submitted: false
    }
  }
}

async function write(book: DraftBook, value: string, files: string[] = []) {
  book.update(sessionId, draft => ({
    ...edit(draft, value, Date.now()), target: { sessionId, ...first }, attachments: files.map(file)
  }))
  await book.settled()
}

/**
 * A note the earlier run sent, as a restored row names it, and a deliberate retry of it in this
 * window: the retry claims the same note at a newer revision and tells the row, as the phone does.
 * With `saidFirst` the host's word that the earlier prompt was applied comes while the retry still
 * waits for its claim, so that the book takes the row as it stands before the claim moves it.
 */
async function retried(saidFirst = false) {
  const { port, controls } = fakeHost()
  const book = new DraftBook(port)
  await book.hydrate()
  await write(book, text)
  const note = book.draft(sessionId).stored
  if (!note) throw new Error('Missing note')
  const row = { sessionId, text, sentTo: first, storedDraftId: note.id, storedDraftRevision: note.revision }
  const earlier = { ...row }
  const retry = book.beginSend(sessionId, {
    onStored: (claimed, previous) => {
      if (previous?.id === earlier.storedDraftId && previous.revision === earlier.storedDraftRevision) {
        earlier.storedDraftRevision = claimed.revision
      }
    }
  })
  if (saidFirst) book.sendSettled(localId, 'applied', earlier)
  expect(await retry.claimed).toBe(note.id)
  expect(earlier.storedDraftRevision).not.toBe(row.storedDraftRevision)
  return { book, store: controls.drafts, note, earlier, retry }
}

it('keeps the person\'s own note when a refused retry is given back after an edit away and back', async () => {
  const { book, store, note, earlier, retry } = await retried()
  await write(book, 'another thought')
  await write(book, text)
  const own = book.draft(sessionId).stored
  if (!own) throw new Error('Missing own note')
  expect(own.id).not.toBe(note.id)
  book.sendSettled(localId, 'applied', earlier)
  await book.settled()
  book.endSend(retry, 'refused', retryId)
  await book.settled()
  expect(book.draft(sessionId).text).toBe(text)
  expect(book.draft(sessionId).stored?.id).toBe(own.id)
  expect(store.all()).toContainEqual(expect.objectContaining({ id: own.id, text }))
})

it('clears the composer when the earlier prompt is applied after the retry was refused', async () => {
  const { book, store, earlier, retry } = await retried()
  book.endSend(retry, 'refused', retryId)
  await book.settled()
  book.writeAll()
  await book.settled()
  expect(book.draft(sessionId).text).toBe(text)
  expect(book.draft(sessionId).stored?.revision, 'the earlier row was told the saved revision')
    .toBe(earlier.storedDraftRevision)
  book.sendSettled(localId, 'applied', earlier)
  await book.settled()
  expect(book.draft(sessionId).text).toBe('')
  expect(store.all()).toEqual([])
})

it('clears the composer when the earlier prompt was said applied before the retry claimed and the retry was refused', async () => {
  const { book, store, retry } = await retried(true)
  book.endSend(retry, 'refused', retryId)
  await book.settled()
  book.writeAll()
  await book.settled()
  expect(book.draft(sessionId).text, 'the composer is cleared once the earlier prompt is applied').toBe('')
  expect(store.all()).toEqual([])
})

it('keeps a paired note edited away and back after its prompt returned unknown', async () => {
  const { port, controls } = fakeHost()
  const book = new DraftBook(port)
  await book.hydrate()
  await write(book, text, [shared])
  const transferIds = [shared]
  const token = book.beginSend(sessionId, { paired: true, onStored: () => undefined })
  const noteId = await token.claimed
  if (!noteId) throw new Error('expected a stored note')
  const earlier = { sessionId, text, sentTo: first, storedDraftId: noteId, pairedDraft: { noteId, transferIds }, pairedRemoved: false }
  book.endSend(token, 'unknown', localId)
  await book.settled()
  await write(book, 'A different note', [shared])
  await write(book, text, [shared])
  const before = structuredClone(controls.drafts.all())
  book.sendSettled(localId, 'applied', earlier)
  await book.settled()
  expect(book.draft(sessionId).text).toBe(text)
  expect(controls.drafts.all()).toEqual(before)
})

function receipt(method: string, state: string, revision: string): Receipt {
  return {
    action_id: action, method, method_version: 1, state, revision, updated_at_ms: revision
  } as unknown as Receipt
}

const answer = (value: Receipt) => ({ receipt: value }) as unknown as Awaited<ReturnType<HostPort['actionRead']>>

const restored = { ...queued(localId, text, 0), actionId: action, state: 'unknown' as const, sentTo: first }

it('keeps a processing steer in the records saved for a restart', () => {
  const reads = new ReceiptReads()
  expect(reads.note(receipt('agent.turn.steer', 'accepted', '5'))).toBe(true)
  const saved = reads.pendingPrompts()
  expect(saved).toEqual([{ actionId: action, method: 'agent.turn.steer', state: 'accepted', revision: '5' }])
  const next = new ReceiptReads()
  next.restorePending(saved)
  expect(next.processing([action])).toBe(true)
})

it('sends nothing when a restored unknown prompt has no read in this run and the host cannot be asked', async () => {
  const { port } = fakeHost()
  vi.spyOn(port, 'actionRead').mockRejectedValue(new Error('The host cannot be reached.'))
  const outcome = await readBeforeQuoting({
    port, receiptReads: new ReceiptReads(), sessionId, opening: undefined, submissions: [restored], to: first,
    current: () => true
  })
  expect(outcome).toEqual({ kind: 'unread' })
})

it('keeps what the host says of a restored unknown prompt before a later prompt is quoted', async () => {
  const { port } = fakeHost()
  vi.spyOn(port, 'actionRead').mockResolvedValue(answer(receipt('agent.prompt.submit', 'accepted', '5')))
  const reads = new ReceiptReads()
  const outcome = await readBeforeQuoting({
    port, receiptReads: reads, sessionId, opening: undefined, submissions: [restored], to: first,
    current: () => true
  })
  expect(reads.processing([action])).toBe(true)
  expect(outcome).toEqual({ kind: 'quote', quote: null })
})

it.each(['applied', 'refused', 'rejected'])(
  'sends nothing when the first read of a restored unknown prompt says it was %s',
  async (state) => {
    const { port } = fakeHost()
    const read = vi.spyOn(port, 'actionRead').mockResolvedValue(answer(receipt('agent.prompt.submit', state, '5')))
    const reads = new ReceiptReads()
    const outcome = await readBeforeQuoting({
      port, receiptReads: reads, sessionId, opening: undefined, submissions: [restored], to: first,
      current: () => true
    })
    expect(outcome).toMatchObject({ kind: 'settled', localId, receipt: { action_id: action, state } })
    expect(read).toHaveBeenCalledTimes(1)
  }
)

it('takes the host\'s word that it holds no record of a restored unknown prompt', async () => {
  const { port } = fakeHost()
  const read = vi.spyOn(port, 'actionRead').mockRejectedValue({
    code: 'INVALID_ARGUMENT', message: `INVALID_ARGUMENT: no receipt for action ${action}`
  })
  const outcome = await readBeforeQuoting({
    port, receiptReads: new ReceiptReads(), sessionId, opening: undefined, submissions: [restored], to: first,
    current: () => true
  })
  expect(read).toHaveBeenCalledTimes(1)
  expect(outcome).toEqual({ kind: 'quote', quote: null })
})

it('sends nothing when the host refuses the first read of a restored unknown prompt for another reason', async () => {
  const { port } = fakeHost()
  vi.spyOn(port, 'actionRead').mockRejectedValue({ code: 'INVALID_ARGUMENT', message: 'the parameters are not an object' })
  const outcome = await readBeforeQuoting({
    port, receiptReads: new ReceiptReads(), sessionId, opening: undefined, submissions: [restored], to: first,
    current: () => true
  })
  expect(outcome).toEqual({ kind: 'unread' })
})

it('keeps nothing of a first read, or of the host\'s word of no record, that the press has been overtaken by', async () => {
  const { port } = fakeHost()
  const reads = new ReceiptReads()
  const read = vi.spyOn(port, 'actionRead').mockResolvedValue(answer(receipt('agent.prompt.submit', 'unknown', '7')))
  const press = {
    receiptReads: reads, sessionId, opening: undefined, submissions: [restored], to: first, current: () => false
  }
  expect(await readBeforeQuoting({ port, ...press })).toEqual({ kind: 'unread' })
  expect(reads.read(action)).toBeUndefined()
  read.mockRejectedValue({ code: 'INVALID_ARGUMENT', message: `no receipt for action ${action}` })
  expect(await readBeforeQuoting({ port, ...press })).toEqual({ kind: 'unread' })
})

it('keeps nothing of a read that the account change of its press has overtaken', async () => {
  const { port } = fakeHost()
  const reads = new ReceiptReads()
  expect(reads.note(receipt('agent.prompt.submit', 'unknown', '5'))).toBe(true)
  vi.spyOn(port, 'actionRead').mockResolvedValue(answer(receipt('agent.prompt.submit', 'unknown', '7')))
  const outcome = await readBeforeQuoting({
    port, receiptReads: reads, sessionId, opening: undefined, submissions: [restored], to: first,
    current: () => false
  })
  expect(reads.read(action)?.revision).toBe('5')
  expect(outcome).toEqual({ kind: 'unread' })
})

it('quotes the newest revision read when the read made for the quote is older', async () => {
  const { port } = fakeHost()
  const reads = new ReceiptReads()
  expect(reads.note(receipt('agent.prompt.submit', 'unknown', '9'))).toBe(true)
  vi.spyOn(port, 'actionRead').mockResolvedValue(answer(receipt('agent.prompt.submit', 'unknown', '7')))
  const outcome = await readBeforeQuoting({
    port, receiptReads: reads, sessionId, opening: undefined, submissions: [restored], to: first,
    current: () => true
  })
  expect(outcome).toEqual({ kind: 'quote', quote: { action_id: action, revision: '9' } })
})
