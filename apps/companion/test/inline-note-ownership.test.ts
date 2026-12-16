import { expect, it, vi } from 'vitest'
import { fakeHost } from '../src/host/fake'
import { restore } from '../src/mobile/model/lifecycle'
import { deviceStore, SUBMISSIONS_KEY, writeRecord } from '../src/mobile/model/store'
import { DraftBook } from '../src/model/draft-book'
import { edit } from '../src/model/drafts'
import { queued } from '../src/model/receipts'

const sessionId = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const instance = '8a7b6c50-22bb-4c3d-8e4f-000000000102'
const other = '8a7b6c50-22bb-4c3d-8e4f-000000000103'
const action = '8a7b6c50-22bb-4c3d-8e4f-000000000105'
const localId = 'local:' + sessionId + ':' + action
const first = { applicationInstanceId: instance, agentBindingRevision: '1' }
const next = { applicationInstanceId: other, agentBindingRevision: '2' }
const text = 'continue'
const unavailable = { code: 'STORAGE_UNAVAILABLE', message: 'Unavailable' }

async function write(book: DraftBook, value: string) {
  book.update(sessionId, draft => ({
    ...edit(draft, value, Date.now()), target: { sessionId, ...first }
  }))
  await book.settled()
}

async function unsaved(open = true) {
  const { port, controls } = fakeHost()
  const store = controls.drafts
  if (open) store.refuseSaves(unavailable)
  else store.breakOpening()
  const book = new DraftBook(port)
  await book.hydrate()
  await write(book, text)
  const revision = book.draft(sessionId).revision
  const sending = book.beginSend(sessionId)
  expect(await sending.claimed).toBeNull()
  expect(book.draft(sessionId).stored).toBeNull()
  expect(store.all()).toEqual([])
  const recover = async () => {
    store.refuseSaves(null)
    store.mendOpening()
    if (open) book.writeAll()
    else await book.hydrate()
    await book.settled()
  }
  return { book, store, sending, revision, recover }
}

for (const timing of ['unknown', 'memory only', 'while ending', 'held', 'applied', 'recovered first'] as const) {
  it('keeps the unsaved inline replacement made before the first answer: ' + timing, async () => {
    const { book, store, sending, revision, recover } = await unsaved(timing !== 'memory only')
    await write(book, '')
    await write(book, text)
    const replacement = book.draft(sessionId)
    expect(replacement.revision).toBeGreaterThan(revision)
    expect(replacement.stored).toBeNull()
    if (timing === 'held') {
      book.holdSend(sending, localId)
      book.sendSettled(localId, 'unknown')
    } else {
      book.endSend(sending, timing === 'applied' ? 'taken' : 'unknown', localId)
    }
    if (timing !== 'while ending') await book.settled()
    if (timing === 'recovered first') await recover()
    if (timing !== 'applied') book.sendSettled(localId, 'applied')
    await book.settled()
    const after = book.draft(sessionId)
    if (timing !== 'recovered first') await recover()
    expect(after.text).toBe(text)
    expect(after.revision).toBe(replacement.revision)
    expect(after.target).toEqual(replacement.target)
    expect(store.all()).toMatchObject([{ id: book.draft(sessionId).stored?.id, text, sessionId, ...first }])
    expect(book.snapshot().kept).toEqual([])
  })
}

it('keeps both unsaved drafts after a refusal and restores the original separately', async () => {
  const { book, store, sending, recover } = await unsaved()
  await write(book, '')
  await write(book, text)
  const newer = book.draft(sessionId)
  book.endSend(sending, 'refused', localId)
  await book.settled()
  await recover()
  expect(book.draft(sessionId).revision).toBe(newer.revision)
  expect(store.all().map(draft => draft.text)).toEqual([text, text])
  expect(book.snapshot().kept).toHaveLength(1)
  expect(book.snapshot().kept[0].id).not.toBe(book.draft(sessionId).stored?.id)
})

it('keeps the unsaved inline note moved without changing its edit number', async () => {
  const { book, store, sending, revision, recover } = await unsaved()
  book.retarget(sessionId, { sessionId, ...next })
  await book.settled()
  expect(book.draft(sessionId).revision).toBe(revision)
  book.endSend(sending, 'unknown', localId)
  await book.settled()
  book.sendSettled(localId, 'applied')
  await book.settled()
  await recover()
  expect(book.draft(sessionId)).toMatchObject({ text, target: { sessionId, ...next } })
  expect(store.all()).toMatchObject([{ text, ...next }])
})

it('clears the unchanged unsaved original after a late applied outcome', async () => {
  const { book, store, sending, recover } = await unsaved()
  book.endSend(sending, 'unknown', localId)
  await book.settled()
  book.sendSettled(localId, 'applied')
  await book.settled()
  await recover()
  expect(book.draft(sessionId).text).toBe('')
  expect(store.all()).toEqual([])
})

it('does not clear a later edit under the same stored ID and binding', async () => {
  const { port, controls } = fakeHost()
  const book = new DraftBook(port)
  await book.hydrate()
  await write(book, text)
  const sending = book.beginSend(sessionId)
  const id = await sending.claimed
  expect(id).toBeTruthy()
  book.endSend(sending, 'unknown', localId)
  await book.settled()
  const original = book.draft(sessionId)
  await write(book, 'another thought')
  await write(book, text)
  const newer = book.draft(sessionId)
  expect(newer.stored?.id).toBe(id)
  expect(newer.revision).toBeGreaterThan(original.revision)
  const saved = structuredClone(controls.drafts.all())
  book.sendSettled(localId, 'applied')
  await book.settled()
  expect(book.draft(sessionId)).toEqual(newer)
  expect(controls.drafts.all()).toEqual(saved)
})

function reloaded(storedDraftId: string, sentTo: unknown, storedDraftRevision?: string) {
  const store = deviceStore(null)
  writeRecord(store, SUBMISSIONS_KEY, [{
    ...queued(localId, text, 1), actionId: action, storedDraftId, storedDraftRevision, sentTo,
    shown: { after: null, files: false, queued: false }
  }])
  const [row] = restore(store).submissions
  expect(row).toMatchObject({ localId, actionId: action, storedDraftId, text, state: 'unknown' })
  return row
}

const moves = [
  ['missing after move', undefined, next],
  ['incomplete after move', { applicationInstanceId: instance }, next],
  ['valid after move', first, next],
  ['different binding', first, { ...first, agentBindingRevision: '2' }],
  ['different instance', first, { ...first, applicationInstanceId: other }],
  ['missing', undefined, first],
  ['incomplete', { agentBindingRevision: '1' }, first],
  ['matching', first, first]
] as const

for (const [name, sentTo, destination] of moves) {
  it('checks the restored inline conversation when ' + name, async () => {
    const { port, controls } = fakeHost()
    const prior = new DraftBook(port)
    await prior.hydrate()
    await write(prior, text)
    const sending = prior.beginSend(sessionId)
    const id = await sending.claimed
    if (!id) throw new Error('Missing original note')
    prior.endSend(sending, 'unknown', localId)
    await prior.settled()
    const stored = controls.drafts.all().find(note => note.id === id)
    if (!stored) throw new Error('Missing returned note')
    const row = reloaded(id, sentTo, stored.revision)
    const active = new DraftBook(port)
    await active.hydrate()
    if (destination !== first) {
      active.retarget(sessionId, { sessionId, ...destination })
      await active.settled()
    }
    const saved = structuredClone(controls.drafts.all())
    expect(saved).toMatchObject([{ text, id, ...destination }])
    const discard = vi.spyOn(port, 'deviceDraftDiscard')
    active.sendSettled(row.localId, 'applied', { ...row, sessionId })
    await active.settled()
    const applied = name === 'matching'
    expect(active.draft(sessionId).text).toBe(applied ? '' : text)
    expect(controls.drafts.all()).toEqual(applied ? [] : saved)
    expect(discard).toHaveBeenCalledTimes(applied ? 1 : 0)
    if (applied) expect(discard).toHaveBeenCalledWith({ id, expectedRevision: saved[0].revision })
  })
}

for (const sentTo of [undefined, first]) {
  it('checks a listed inline note before hydration: ' + (sentTo ? 'verified' : 'missing'), async () => {
    const { port, controls } = fakeHost()
    const prior = new DraftBook(port)
    await prior.hydrate()
    await write(prior, text)
    const sending = prior.beginSend(sessionId)
    const id = await sending.claimed
    if (!id) throw new Error('Missing original note')
    await write(prior, 'separate')
    prior.endSend(sending, 'unknown', localId)
    await prior.settled()
    const stored = controls.drafts.all().find(note => note.id === id)
    if (!stored) throw new Error('Missing returned note')
    const row = reloaded(id, sentTo, stored.revision)
    const saved = structuredClone(controls.drafts.all())
    expect(saved).toHaveLength(2)
    const active = new DraftBook(port)
    active.sendSettled(localId, 'applied', { ...row, sessionId })
    await active.hydrate()
    await active.settled()
    expect(active.draft(sessionId).text).toBe('separate')
    expect(controls.drafts.all()).toEqual(sentTo ? saved.filter(note => note.id !== id) : saved)
    if (!sentTo) {
      expect(active.snapshot().kept.map(note => note.id)).toEqual([id])
      await active.discard(id, active.snapshot().kept[0].revision)
      await active.settled()
      expect(controls.drafts.all().map(note => note.text)).toEqual(['separate'])
    }
  })
}

it('does not save an unchanged editor again even on another write request', async () => {
  const { port, controls } = fakeHost()
  const save = vi.spyOn(port, 'deviceDraftSave')
  const book = new DraftBook(port)
  await book.hydrate()
  await write(book, text)
  expect(save).toHaveBeenCalledTimes(1)
  const saved = structuredClone(controls.drafts.all())
  const revision = book.draft(sessionId).revision
  await write(book, text)
  book.writeAll()
  await book.settled()
  expect(book.draft(sessionId).revision).toBe(revision)
  expect(controls.drafts.all()).toEqual(saved)
  expect(save).toHaveBeenCalledTimes(1)
  const reopened = new DraftBook(port)
  await reopened.hydrate()
  reopened.writeAll()
  await reopened.settled()
  expect(controls.drafts.all()).toEqual(saved)
  expect(save).toHaveBeenCalledTimes(1)
  await write(reopened, 'a real edit')
  expect(save).toHaveBeenCalledTimes(2)
  expect(controls.drafts.all()).toMatchObject([{ id: saved[0].id, text: 'a real edit' }])
})

it('restores one text-only desktop copy after the screen returns refused text', async () => {
  const { port, controls } = fakeHost()
  const book = new DraftBook(port)
  await book.hydrate()
  await write(book, text)
  const sending = book.beginSend(sessionId)
  const claim = await sending.claimed
  expect(claim).toBeTruthy()
  await write(book, '')
  await write(book, text)
  const restored = book.draft(sessionId).stored
  if (!restored) throw new Error('Expected a saved desktop copy')
  expect(restored.id).not.toBe(claim)
  const returned: (string | null)[] = []
  book.endSend(sending, 'refused', 's-1-0.5', id => returned.push(id))
  await book.settled()
  expect(returned).toEqual([restored.id])
  const nextBook = new DraftBook(port)
  await nextBook.hydrate()
  await nextBook.settled()
  expect(nextBook.draft(sessionId)).toMatchObject({ stored: restored, text, attachments: [] })
  expect(nextBook.snapshot().kept).toEqual([])
  expect(controls.drafts.all()).toMatchObject([{ id: restored.id, text, ...first }])
})

it('does not apply an otherwise exact phone receipt under another session prefix', async () => {
  const { port, controls } = fakeHost()
  const book = new DraftBook(port)
  await book.hydrate()
  await write(book, text)
  const id = book.draft(sessionId).stored?.id
  if (!id) throw new Error('Missing note')
  const earlier = {
    sessionId, text, storedDraftId: id, storedDraftRevision: book.draft(sessionId).stored?.revision, sentTo: first
  }
  const saved = structuredClone(controls.drafts.all())
  book.sendSettled('local:' + other + ':' + action, 'applied', earlier)
  await book.settled()
  expect(controls.drafts.all()).toEqual(saved)
  expect(book.draft(sessionId).text).toBe(text)
  book.sendSettled(localId, 'applied', earlier)
  await book.settled()
  expect(book.draft(sessionId).text).toBe('')
  expect(controls.drafts.all()).toEqual([])
})

it('keeps an unbound phone note when an old row supplies no destination', async () => {
  const { port, controls } = fakeHost()
  const book = new DraftBook(port)
  await book.hydrate()
  book.update(sessionId, draft => edit(draft, text, Date.now()))
  await book.settled()
  const saved = structuredClone(controls.drafts.all())
  const row = reloaded(saved[0].id, undefined)
  book.sendSettled(row.localId, 'applied', { sessionId, text, storedDraftId: row.storedDraftId })
  await book.settled()
  expect(controls.drafts.all()).toEqual(saved)
  expect(book.draft(sessionId).text).toBe(text)
})

it('writes a replacement on recovery after an immediate result with no store', async () => {
  const { book, store, sending, recover } = await unsaved(false)
  await write(book, '')
  await write(book, text)
  const replacement = book.draft(sessionId)
  book.endSend(sending, 'taken', localId)
  await book.settled()
  await recover()
  expect(book.draft(sessionId).revision).toBe(replacement.revision)
  expect(store.all()).toMatchObject([{ id: book.draft(sessionId).stored?.id, text, ...first }])
})

it('keeps a listed edit of the same words when the original receipt arrives here', async () => {
  const { port, controls } = fakeHost()
  const book = new DraftBook(port)
  await book.hydrate()
  await write(book, text)
  const sending = book.beginSend(sessionId)
  const id = await sending.claimed
  if (!id) throw new Error('Missing sent note')
  await write(book, 'separate')
  book.endSend(sending, 'unknown', localId)
  await book.settled()
  const held = book.snapshot().kept[0]
  expect(held.id).toBe(id)
  controls.drafts.writeAsAnotherWindow(id, { text: 'another thought' })
  const newer = controls.drafts.writeAsAnotherWindow(id, { text })
  await book.reload()
  expect(newer.revision).not.toBe(held.revision)
  const discard = vi.spyOn(port, 'deviceDraftDiscard')
  book.sendSettled(localId, 'applied')
  await book.settled()
  expect(discard, 'Listed edit was discarded').not.toHaveBeenCalled()
  expect(book.snapshot().kept).toMatchObject([{ id, text, revision: newer.revision }])
  expect(controls.drafts.all()).toContainEqual(newer)
  expect(book.draft(sessionId).text).toBe('separate')
})

it('protects a later edit when its save fails after a restart', async () => {
  const { port, controls } = fakeHost()
  const prior = new DraftBook(port)
  await prior.hydrate()
  await write(prior, text)
  const note = controls.drafts.all()[0]
  const active = new DraftBook(port)
  await active.hydrate()
  controls.drafts.refuseSaves(unavailable)
  await write(active, 'another thought')
  await write(active, text)
  const draft = active.draft(sessionId)
  expect(draft.stored).toEqual({ id: note.id, revision: note.revision })
  const discard = vi.spyOn(port, 'deviceDraftDiscard')
  const earlier = {
    sessionId, text, sentTo: first, storedDraftId: note.id, storedDraftRevision: note.revision
  }
  active.sendSettled(localId, 'applied', earlier)
  await active.settled()
  expect(discard, 'Unsaved edit lost its stored note').not.toHaveBeenCalled()
  expect(active.draft(sessionId)).toEqual(draft)
  controls.drafts.refuseSaves(null)
  active.writeAll()
  await active.settled()
  expect(controls.drafts.all()).toMatchObject([{ id: note.id, text }])
  expect(controls.drafts.all()[0].revision).not.toBe(note.revision)
})
