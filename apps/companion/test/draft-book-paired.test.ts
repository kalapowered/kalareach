import { expect, it } from 'vitest'
import { fakeHost } from '../src/host/fake'
import { DraftBook } from '../src/model/draft-book'
import { edit, type DraftAttachment } from '../src/model/drafts'

const sessionId = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const text = 'Review these files'
const sentTo = { applicationInstanceId: '8a7b6c50-22bb-4c3d-8e4f-000000000301', agentBindingRevision: '1' }
const shared = '8a7b6c50-22bb-4c3d-8e4f-000000000201'
const extra = '8a7b6c50-22bb-4c3d-8e4f-000000000202'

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

async function write(book: DraftBook, words: string, files: string[]) {
  book.update(sessionId, draft => ({
    ...edit(draft, words, Date.now()), target: { sessionId, ...sentTo }, attachments: files.map(file)
  }))
  await book.settled()
}

async function claim(book: DraftBook, localId: string) {
  const transferIds = book.draft(sessionId).attachments.map(row => row.handle?.transfer_id ?? '')
  const token = book.beginSend(sessionId, { paired: true })
  const noteId = await token.claimed
  if (!noteId) throw new Error('expected a stored note')
  return { token, localId, earlier: { sessionId, text, sentTo, storedDraftId: noteId, pairedDraft: { noteId, transferIds } } }
}

async function open() {
  const { port, controls } = fakeHost()
  const book = new DraftBook(port)
  await book.hydrate()
  await write(book, text, [shared])
  const first = await claim(book, 'first')
  return { book, port, store: controls.drafts, first }
}

for (const run of ['live', 'restored'] as const) {
  for (const order of ['first', 'second'] as const) {
    for (const files of ['same', 'extended'] as const) {
      it(`settles ${order} before the other ${run} note with ${files} files`, async () => {
        const { book, store, port, first } = await open()
        const ids = files === 'same' ? [shared] : [shared, extra]
        await write(book, 'A different note', ids)
        book.endSend(first.token, 'unknown', first.localId)
        await book.settled()
        await write(book, text, ids)
        const second = await claim(book, 'second')
        book.endSend(second.token, 'unknown', second.localId)
        await book.settled()
        const [one, two] = order === 'first' ? [first, second] : [second, first]
        const a = one.earlier.storedDraftId
        const b = two.earlier.storedDraftId
        expect(a).not.toBe(b)
        const before = structuredClone(store.all().find(row => row.id === b))
        expect(before?.text).toBe(text)
        expect(store.all().find(row => row.id === a)?.text).toBe(text)
        const active = run === 'live' ? book : new DraftBook(port)
        active.sendSettled(one.localId, 'applied', one.earlier)
        if (run === 'restored') await active.hydrate()
        await active.settled()
        expect(active.textConsumed({ localId: two.localId })).toBe(false)
        expect(store.all().find(row => row.id === b)).toEqual(before)
        expect(store.all().find(row => row.id === a)?.text).not.toBe(text)
        if (order === 'first') {
          expect(active.draft(sessionId).stored?.id).toBe(b)
          expect(active.draft(sessionId).text).toBe(text)
          expect(active.draft(sessionId).attachments.map(row => row.transferId)).toEqual(ids)
        }
        active.sendSettled(two.localId, 'applied', two.earlier)
        await active.settled()
        expect(store.all().filter(row => row.text === text)).toEqual([])
        expect(active.draft(sessionId).text).toBe('')
      })
    }
  }
}

it('does not move the claim to an identical replacement before the first answer', async () => {
  const { book, store, first } = await open()
  await write(book, 'New', [shared])
  await write(book, text, [shared])
  const replacement = book.draft(sessionId).stored?.id
  expect(replacement).toBeTruthy()
  expect(replacement).not.toBe(first.earlier.storedDraftId)
  const before = structuredClone(store.all().find(row => row.id === replacement))
  const held: (string | null)[] = []
  book.endSend(first.token, 'unknown', first.localId, id => held.push(id))
  await book.settled()
  expect(held).toEqual([first.earlier.storedDraftId])
  book.sendSettled(first.localId, 'applied')
  await book.settled()
  expect(book.draft(sessionId).text).toBe(text)
  expect(store.all()).toEqual([before])
})

for (const evidence of ['missing', 'different'] as const) {
  it(`keeps the note with a ${evidence} paired identity after restart`, async () => {
    const { book, store, port, first } = await open()
    book.endSend(first.token, 'unknown', first.localId)
    await book.settled()
    const before = structuredClone(store.all())
    const next = new DraftBook(port)
    const pairedDraft = evidence === 'missing' ? null : { ...first.earlier.pairedDraft, noteId: extra }
    next.sendSettled(first.localId, 'applied', { ...first.earlier, pairedDraft })
    await next.hydrate()
    await next.settled()
    expect(next.draft(sessionId).text).toBe(text)
    expect(store.all()).toEqual(before)
  })
}

it('keeps an edit to the original note after a second binding', async () => {
  const { book, store, first } = await open()
  book.endSend(first.token, 'unknown', first.localId)
  await book.settled()
  await write(book, text + ' later', [shared, extra])
  const before = structuredClone(store.all())
  expect(book.draft(sessionId).stored?.id).toBe(first.earlier.storedDraftId)
  book.sendSettled(first.localId, 'applied')
  await book.settled()
  expect(store.all()).toEqual(before)
  expect(book.draft(sessionId).text).toBe(text + ' later')
})
