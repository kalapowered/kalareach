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

const own = '8a7b6c50-22bb-4c3d-8e4f-000000000203'

for (const proof of ['exact', 'unverified', 'session', 'target', 'text', 'order', 'partly removed', 'edited', 'replaced'] as const) {
  it('checks the live paired claim after card removal with ' + proof, async () => {
    const { port, controls } = fakeHost()
    const book = new DraftBook(port)
    await book.hydrate()
    await write(book, text, [shared, extra])
    const { token, earlier, localId } = await claim(book, 'sent')
    book.endSend(token, 'unknown', localId)
    await book.settled()
    const files = proof === 'partly removed' ? [extra, own] : [own]
    const current = proof === 'edited' ? text + ' again' : text
    await write(book, current, files)
    const before = structuredClone(controls.drafts.all())
    expect(before).toMatchObject([{ id: earlier.storedDraftId, text: current }])
    const id = proof === 'replaced' ? own : earlier.storedDraftId
    book.sendSettled(localId, 'applied', {
      ...earlier,
      storedDraftId: id,
      pairedRemoved: proof !== 'unverified',
      pairedDraft: { noteId: id, transferIds: proof === 'order' ? [extra, shared] : [shared, extra] },
      sessionId: proof === 'session' ? own : sessionId,
      sentTo: proof === 'target' ? { ...sentTo, applicationInstanceId: own } : sentTo,
      text: proof === 'text' ? 'Changed' : text
    })
    await book.settled()
    expect(book.draft(sessionId).text).toBe(proof === 'exact' ? '' : current)
    expect(book.draft(sessionId).stored?.id).toBe(earlier.storedDraftId)
    expect(book.draft(sessionId).attachments.map(f => f.transferId)).toEqual(files)
    const after = controls.drafts.all()
    if (proof !== 'exact') expect(after).toEqual(before)
    else {
      expect(after).toMatchObject([{ id: earlier.storedDraftId, text: '' }])
      expect(after[0].attachments).toEqual(before[0].attachments)
    }
  })
}

for (const state of ['confirmed', 'reordered', 'edited', 'other claim'] as const) {
  it('keeps all files after a later bind with the note ' + state, async () => {
    const { port, controls } = fakeHost()
    const book = new DraftBook(port)
    await book.hydrate()
    await write(book, text, [shared, extra])
    const { token, earlier, localId } = await claim(book, 'original')
    book.endSend(token, 'unknown', localId)
    await book.settled()
    const ids = state === 'reordered' ? [extra, shared, own] : [shared, extra, own]
    const words = state === 'edited' ? text + ' again' : text
    await write(book, words, ids)
    const before = structuredClone(controls.drafts.all())
    const noteId = state === 'other claim' ? own : earlier.storedDraftId
    book.sendSettled(localId, 'applied', {
      ...earlier, storedDraftId: noteId, pairedRemoved: false,
      pairedDraft: { ...earlier.pairedDraft, noteId },
      sentTo
    })
    await book.settled()
    const expected = state === 'confirmed' ? '' : words
    expect(book.draft(sessionId).text).toBe(expected)
    expect(book.draft(sessionId).attachments.map(file => file.transferId)).toEqual(ids)
    expect(controls.drafts.all()).toMatchObject([{ id: earlier.storedDraftId, text: expected }])
    expect(controls.drafts.all()[0].attachments).toEqual(before[0].attachments)
    if (state !== 'confirmed') expect(controls.drafts.all()).toEqual(before)
  })
}
