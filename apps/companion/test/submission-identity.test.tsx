import { act, cleanup, render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, expect, it, vi } from 'vitest'
import { AppProvider } from '../src/app/state'
import { fakeHost } from '../src/host/fake'
import { MobileApp } from '../src/mobile/MobileApp'
import { restore } from '../src/mobile/model/lifecycle'
import { deviceStore, SUBMISSIONS_KEY, writeRecord } from '../src/mobile/model/store'
import { composerKey, DraftBook } from '../src/model/draft-book'
import { edit, startDraft, type DraftAttachment } from '../src/model/drafts'
import { queued, submittedDraft } from '../src/model/receipts'
import { openRow } from './mobile/open-row'

const sessionId = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const instance = '8a7b6c50-22bb-4c3d-8e4f-000000000102'
const next = '8a7b6c50-22bb-4c3d-8e4f-000000000103'
const transfer = '8a7b6c50-22bb-4c3d-8e4f-000000000104'
const action = '8a7b6c50-22bb-4c3d-8e4f-000000000105'
const first = { applicationInstanceId: instance, agentBindingRevision: '1' }
const text = 'continue'
const wait = { timeout: 3000 }

afterEach(cleanup)

for (const replace of [false, true]) {
  it('matches the live inline receipt to the ' + (replace ? 'discarded note' : 'original note'), async () => {
    const { port, controls } = fakeHost()
    const person = userEvent.setup()
    const submit = vi.spyOn(port, 'composerSubmit').mockResolvedValue({
      receipt: null, value: null, action_id: action, answer_lost: true
    })
    let applied = false
    const read = vi.spyOn(port, 'actionRead').mockImplementation(async params => ({
      receipt: {
        action_id: params.action_id, actor_id: 'owner:local', error: null, method: 'agent.prompt.submit',
        method_version: 1, payload_digest: '0'.repeat(64), reason: null, revision: applied ? '2' : '1',
        state: applied ? 'applied' : 'unknown', updated_at_ms: '0', accepted_deadline_ms: null
      },
      result: null
    }))
    render(<AppProvider port={port}><MobileApp surface="ios" storage={null} /></AppProvider>)
    await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
    await openRow(person)
    const field = () => screen.getByRole('textbox', { name: 'Message this session' })
    await person.type(field(), text)
    await person.click(screen.getByRole('button', { name: 'Send' }))
    await waitFor(() => expect(read).toHaveBeenCalled(), wait)
    await waitFor(() => expect(controls.drafts.all().map(row => row.text)).toEqual([text]), wait)
    const original = controls.drafts.all()[0].id
    if (replace) {
      await person.clear(field())
      await waitFor(() => expect(controls.drafts.all()).toEqual([]), wait)
      await person.type(field(), text)
      await waitFor(() => expect(controls.drafts.all().map(row => row.text)).toEqual([text]), wait)
      expect(controls.drafts.all()[0].id).not.toBe(original)
    }
    const before = structuredClone(controls.drafts.all())
    const count = read.mock.calls.length
    applied = true
    act(() => { document.dispatchEvent(new Event('visibilitychange')) })
    await waitFor(() => expect(read.mock.calls.length).toBeGreaterThan(count), wait)
    await waitFor(() => expect(screen.queryByTestId('composer-send-anyway')).toBeNull(), wait)
    await waitFor(() => expect(field()).toHaveValue(replace ? text : ''), wait)
    expect(controls.drafts.all()).toEqual(replace ? before : [])
    expect(submit).toHaveBeenCalledTimes(1)
    expect(read.mock.calls.every(([params]) => params.action_id === action)).toBe(true)
  }, 15_000)
}

const invalid = {
  missing: undefined,
  empty: {},
  noRevision: { applicationInstanceId: instance },
  noInstance: { agentBindingRevision: '1' },
  nulls: { applicationInstanceId: null, agentBindingRevision: null },
  badInstance: { ...first, applicationInstanceId: 'bad' },
  badRevision: { ...first, agentBindingRevision: 'not a revision' },
  overflow: { ...first, agentBindingRevision: '18446744073709551616' },
  noncanonical: { ...first, agentBindingRevision: '01' }
}

function reloaded(id: string, sentTo: unknown) {
  const store = deviceStore(null)
  writeRecord(store, SUBMISSIONS_KEY, [{
    ...queued('local:' + sessionId + ':' + action, text, 1), actionId: action, state: 'unknown', sentTo,
    storedDraftId: id, shown: { after: null, files: true, queued: false },
    pairedDraft: { draftId: next, noteId: id, revision: '2', transferIds: [transfer] }
  }])
  const [entry] = restore(store).submissions
  expect(entry.actionId).toBe(action)
  expect(entry.storedDraftId).toBe(id)
  expect(entry.text).toBe(text)
  return entry
}

for (const [name, target] of Object.entries(invalid)) {
  it('withholds a paired projection with binding ' + name, () => {
    const entry = reloaded(transfer, target)
    expect(entry.pairedDraft).toBeUndefined()
    expect(submittedDraft(entry)).toBeUndefined()
  })
}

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

for (const scenario of ['matching', 'moved', 'missing after move', 'incomplete after move', 'missing at book'] as const) {
  it('checks the restored paired conversation when ' + scenario, async () => {
    const { controls, port } = fakeHost()
    const original = new DraftBook(port)
    await original.hydrate()
    original.update(sessionId, draft => ({
      ...edit(draft, text, Date.now()), target: { sessionId, ...first }, attachments: [file(transfer)]
    }))
    await original.settled()
    const held = original.beginSend(sessionId, { paired: true })
    const noteId = await held.claimed
    if (!noteId) throw new Error('No claimed note')
    original.endSend(held, 'unknown', 'sent')
    await original.settled()
    const missing = scenario.startsWith('missing')
    const target = missing ? undefined : scenario === 'incomplete after move' ? invalid.noInstance : first
    const entry = reloaded(noteId, target)
    const active = new DraftBook(port)
    await active.hydrate()
    const move = scenario !== 'matching'
    if (move) {
      active.retarget(sessionId, { sessionId, applicationInstanceId: next, agentBindingRevision: '2' })
      await active.settled()
    }
    const before = structuredClone(controls.drafts.all())
    expect(before).toMatchObject([{
      id: noteId, text, applicationInstanceId: move ? next : instance, agentBindingRevision: move ? '2' : '1',
      attachments: [{ transfer_id: transfer }]
    }])
    const proof = scenario === 'missing at book' ? { noteId, transferIds: [transfer] } : submittedDraft(entry) ?? null
    active.sendSettled(entry.localId, 'applied', {
      sessionId, text, sentTo: entry.sentTo, storedDraftId: noteId, pairedDraft: proof, pairedRemoved: true
    })
    await active.settled()
    expect(active.draft(sessionId).text).toBe(move ? text : '')
    if (move) {
      expect(controls.drafts.all()).toEqual(before)
      expect(active.draft(sessionId).attachments.map(row => row.transferId)).toEqual([transfer])
    }
  })
}

for (const state of ['matching', 'instance', 'revision', 'session', 'note', 'missing'] as const) {
  it('checks the live paired claim against the original ' + state, async () => {
    const { controls, port } = fakeHost()
    const book = new DraftBook(port)
    await book.hydrate()
    book.update(sessionId, draft => ({
      ...edit(draft, text, Date.now()), target: { sessionId, ...first }, attachments: [file(transfer)]
    }))
    await book.settled()
    const sending = book.beginSend(sessionId, { paired: true })
    const claimed = await sending.claimed
    if (!claimed) throw new Error('No original record')
    book.endSend(sending, 'unknown', 'one')
    await book.settled()
    const before = structuredClone(controls.drafts.all())
    const noteId = state === 'note' ? next : claimed
    book.sendSettled('one', 'applied', {
      sessionId: state === 'session' ? next : sessionId, text, storedDraftId: noteId,
      pairedRemoved: true, pairedDraft: { noteId, transferIds: [transfer] },
      sentTo: state === 'missing' ? undefined : {
        applicationInstanceId: state === 'instance' ? next : instance, agentBindingRevision: state === 'revision' ? '2' : '1'
      }
    })
    await book.settled()
    if (state === 'matching') {
      expect(controls.drafts.all()).toEqual([])
      expect(book.draft(sessionId).text).toBe('')
    } else {
      expect(book.draft(sessionId).stored?.id).toBe(claimed)
      expect(book.draft(sessionId).text).toBe(text)
      expect(controls.drafts.all()).toEqual(before)
    }
  })
}

it('does not adopt another inline record created before the first answer', async () => {
  const { port, controls } = fakeHost()
  const book = new DraftBook(port)
  await book.hydrate()
  const write = async (value: string) => {
    book.update(sessionId, draft => ({ ...edit(draft, value, Date.now()), target: { sessionId, ...first } }))
    await book.settled()
  }
  await write(text)
  const sending = book.beginSend(sessionId)
  const old = await sending.claimed
  await write('A separate note')
  await write(text)
  const newer = book.draft(sessionId).stored?.id
  expect(newer).toBeTruthy()
  expect(old).toBeTruthy()
  expect(newer).not.toBe(old)
  const before = structuredClone(controls.drafts.all().find(row => row.id === newer))
  const names: (string | null)[] = []
  book.endSend(sending, 'unknown', 'first', id => names.push(id))
  await book.settled()
  book.sendSettled('first', 'applied')
  await book.settled()
  expect(names).toEqual([old])
  expect(controls.drafts.all()).toEqual([before])
  expect(book.draft(sessionId).text).toBe(text)
  expect(book.draft(sessionId).stored?.id).toBe(newer)
})

it('keeps an independently rewritten note when neither note can be stored', async () => {
  const { port, controls } = fakeHost()
  const book = new DraftBook(port)
  await book.hydrate()
  controls.drafts.refuseSaves({ code: 'STORAGE_UNAVAILABLE', message: 'Unavailable' })
  const write = async (value: string) => {
    book.update(sessionId, draft => edit(draft, value, Date.now()))
    await book.settled()
  }
  await write(text)
  const sending = book.beginSend(sessionId)
  expect(await sending.claimed).toBeNull()
  book.endSend(sending, 'unknown', 'first')
  await book.settled()
  await write('')
  await write(text)
  book.sendSettled('first', 'applied')
  await book.settled()
  expect(book.draft(sessionId).text).toBe(text)
  controls.drafts.refuseSaves(null)
  book.writeAll()
  await book.settled()
  expect(controls.drafts.all().map(row => row.text)).toEqual([text])
})

for (const paired of [false, true]) {
  it('keeps an unsaved first revision beside a restored ' + (paired ? 'paired' : 'inline') + ' claim', async () => {
    const { port, controls } = fakeHost()
    const original = new DraftBook(port)
    await original.hydrate()
    const target = { sessionId, ...first }
    const attachments = paired ? [file(transfer)] : []
    original.update(sessionId, draft => ({ ...edit(draft, text, Date.now()), target, attachments }))
    await original.settled()
    const sending = original.beginSend(sessionId, paired ? { paired: true } : undefined)
    const noteId = await sending.claimed
    if (!noteId) throw new Error('Missing first note')
    original.endSend(sending, 'unknown', 'earlier')
    await original.settled()

    // The replacement has its own first revision before the device lists the old note.
    const active = new DraftBook(port)
    controls.drafts.refuseSaves({ code: 'STORAGE_UNAVAILABLE', message: 'Unavailable' })
    active.setDrafts(() => [{ ...startDraft(composerKey(sessionId), target, Date.now(), text), attachments }])
    await active.hydrate()
    await active.settled()
    expect(active.draft(sessionId)).toMatchObject({ revision: 1, stored: null, text })
    expect(active.snapshot().kept.map(row => row.id)).toEqual([noteId])
    active.sendSettled('earlier', 'applied', {
      sessionId, text, storedDraftId: noteId, sentTo: first,
      ...(paired ? { pairedDraft: { noteId, transferIds: [transfer] }, pairedRemoved: true } : {})
    })
    await active.settled()
    expect(controls.drafts.all()).toEqual([])
    expect(active.draft(sessionId)).toMatchObject({ revision: 1, stored: null, text, attachments })
    controls.drafts.refuseSaves(null)
    active.writeAll()
    await active.settled()
    expect(controls.drafts.all().map(row => row.text)).toEqual([text])
    expect(controls.drafts.all()[0].id).not.toBe(noteId)
  })
}
