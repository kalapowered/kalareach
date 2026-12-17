import { SETTLE_MS } from '../../src/mobile/session/settle'
import { act, cleanup, render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { createRef, useImperativeHandle, type Ref } from 'react'
import { afterEach, expect, it, vi } from 'vitest'
import { AppProvider, useApp } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { MobileApp } from '../../src/mobile/MobileApp'
import { restore } from '../../src/mobile/model/lifecycle'
import { deviceStore, SUBMISSIONS_KEY, writeRecord } from '../../src/mobile/model/store'
import { openRow } from './open-row'

const session = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const words = 'Check this report.'
const timeout = { timeout: 4000 }
const field = () => screen.getByRole('textbox', { name: 'Message this session' })
const send = () => screen.getByRole('button', { name: 'Send' })
const saved = (storage = localStorage) => restore(deviceStore(storage)).submissions
const wake = () => act(() => { document.dispatchEvent(new Event('visibilitychange')) })
const file = (n: number) => ({
  transfer_id: '8a7b6c50-22bb-4c3d-8e4f-00000000080' + String(n),
  environment_id: '3f1a2c40-11aa-4b2c-9d3e-000000000001', original_file_name: 'report' + String(n) + '.pdf',
  byte_len: '1024', content_digest: 'a'.repeat(43), session_id: session,
  declared_media_type: 'application/pdf', presented_as_image: false, preview: null,
  published_at_ms: '1', expires_at_ms: '4102444800000', submitted: false
})

afterEach(() => {
  cleanup()
  for (const storage of [localStorage, sessionStorage]) {
    storage.removeItem(SUBMISSIONS_KEY)
    storage.removeItem('kr.mobile.run')
  }
})

type Stores = Pick<ReturnType<typeof useApp>, 'drafts' | 'uploads'>
function Probe({ stores }: { stores: Ref<Stores> }) {
  const { drafts, uploads } = useApp()
  useImperativeHandle(stores, () => ({ drafts, uploads }), [drafts, uploads])
  return null
}

function phone() {
  const { port, controls } = fakeHost()
  controls.reachAsPhone({ rights: ['session.view', 'agent.prompt', 'files.upload'] })
  const host = controls.pairedUploads
  const store = controls.drafts
  const submit = vi.spyOn(port, 'composerSubmit')
  const queue = vi.spyOn(port, 'composerQueue')
  const end = vi.spyOn(port, 'draftEnd')
  const edit = vi.spyOn(port, 'draftSetText')
  const applied = new Set<string>()
  const original = port.actionRead.bind(port)
  const reads = vi.spyOn(port, 'actionRead').mockImplementation(async (...args) => {
    const id = args[0].action_id
    // An absent proof consumes no scripted answer. Only the subsequent status read does.
    if (args[2] !== 'pairedDraft' || host.delivery(session)?.actionId === id) {
      controls.readReceiptsAs(applied.has(id) ? 'applied' : 'unknown')
    }
    return original(...args)
  })

  // Verify while the older request is still on the phone. Only this test delays the
  // answer across the simulated restart. The next press replaces the one native proof.
  async function holdVerified(id: string) {
    const token = controls.standings.tokenOf(session)
    if (!token || host.delivery(session)?.actionId !== id) throw new Error('Missing original proof')
    expect(host.kept(session).submittedActionId).toBeNull()
    controls.readReceiptsAs('applied')
    const answer = await original({ session_id: session, action_id: id }, token, 'pairedDraft')
    expect(answer.receipt).toMatchObject({ state: 'applied', action_id: id, method: 'agent.prompt.submit' })
    const normal = reads.getMockImplementation()
    if (!normal) throw new Error('Missing receipt reader')
    let release = () => {}
    const held = new Promise<void>(resolve => { release = resolve })
    reads.mockImplementation(async (...args) => {
      if (args[0].action_id !== id || args[2] !== 'pairedDraft') return normal(...args)
      if (args[0].session_id !== session || !args[1] || args[1] !== controls.standings.tokenOf(session)) {
        throw new Error('Wrong opening')
      }
      await held
      return answer
    })
    return release
  }
  async function mount(count: number, storage = localStorage) {
    const stores = createRef<Stores>()
    render(<AppProvider port={port} uploadPollMs={10}>
      <Probe stores={stores} />
      <MobileApp surface="ios" storage={storage} />
    </AppProvider>)
    const person = userEvent.setup()
    await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
    if (!stores.current) throw new Error('Missing app stores')
    const { drafts, uploads } = stores.current
    const begin = vi.spyOn(drafts, 'beginSend')
    const settle = vi.spyOn(drafts, 'sendSettled')
    const settled = () => settle.mock.calls.filter(([, state]) => state === 'applied')
    await openRow(person)
    await waitFor(() => expect(uploads.ready(session)).toBe(true), timeout)
    await waitFor(() => expect(screen.queryAllByTestId('m-upload')).toHaveLength(count), timeout)
    await drafts.settled()
    return { person, drafts, uploads, begin, settled }
  }
  function extend(n: number) {
    host.keep(session, file(n))
    host.setText(session, words)
  }
  function noRepeat(count: number) {
    expect(controls.submissions).toBe(count)
    expect(submit).toHaveBeenCalledTimes(count)
    expect(queue).not.toHaveBeenCalled()
    expect(end).not.toHaveBeenCalled()
    expect(host.ended).toEqual([])
  }
  return { mount, controls, host, store, reads, applied, holdVerified, extend, noRepeat, edit }
}

type Phone = ReturnType<typeof phone>

// Hold the first answer while a real edit creates a second stored note, then restore the words.
async function replace(p: Phone, direct: boolean) {
  p.host.keep(session, file(1))
  const view = await p.mount(1)
  const { person, drafts, begin } = view
  await person.type(field(), words)
  await drafts.settled()
  const a = drafts.draft(session).stored?.id
  if (!a) throw new Error('Missing first note')
  if (!direct) p.controls.leaveNextSendUnconfirmed()
  const hold = p.controls.holdMutation()
  try {
    await person.click(send())
    await waitFor(() => expect(hold.count).toBe(1), timeout)
    expect(begin.mock.calls).toEqual([[session, { paired: true, onStored: expect.any(Function) as unknown }]])
    await person.type(field(), '!')
    await drafts.settled()
    await person.keyboard('{Backspace}')
    await drafts.settled()
    expect(field()).toHaveValue(words)
    const b = drafts.draft(session).stored?.id
    if (!b || b === a) throw new Error('Expected two independent note IDs')
    const id = p.host.kept(session).submittedActionId
    if (!id) throw new Error('Missing first action')
    const notes = p.store.all()
    expect(notes).toHaveLength(2)
    for (const row of notes) {
      expect(row.text).toBe(words)
      expect(row.attachments.map(h => h.transfer_id)).toEqual([file(1).transfer_id])
    }
    if (direct) p.extend(2)
    return { ...view, a, b, id }
  } finally {
    act(() => { hold.release() })
  }
}

for (const mode of ['direct', 'delayed'] as const) {
  it(`protects the separate same-text note on a ${mode} answer with a later binding`, async () => {
    const p = phone()
    const { a, b, id, drafts, settled, uploads } = await replace(p, mode === 'direct')
    if (mode === 'delayed') {
      await waitFor(() => expect(saved()).toMatchObject([
        { actionId: id, storedDraftId: a, pairedDraft: { noteId: a, transferIds: [file(1).transfer_id] } }
      ]), timeout)
      await waitFor(() => expect(p.controls.readActions).toContain(id), timeout)
      p.extend(2)
      p.applied.add(id)
      wake()
    }
    await waitFor(() => expect(settled()).toHaveLength(1), timeout)
    if (mode === 'delayed') expect(settled()[0][2]).toMatchObject({ storedDraftId: a, pairedDraft: { noteId: a } })
    await waitFor(() => expect(screen.queryAllByTestId('m-upload')).toHaveLength(2), timeout)
    await waitFor(() => expect(uploads.ready(session)).toBe(true), timeout)
    await waitFor(() => expect(saved()).toEqual([]), timeout)
    wake()
    await act(async () => { await drafts.settled() })
    expect(field()).toHaveValue(words)
    expect(drafts.draft(session).stored?.id).toBe(b)
    expect(p.store.all().map(row => [row.id, row.text, row.attachments.map(f => f.transfer_id)]))
      .toEqual([[b, words, [file(1).transfer_id, file(2).transfer_id]]])
    expect(p.host.kept(session).attachments).toHaveLength(2)
    expect(settled()).toHaveLength(1)
    expect(p.edit).toHaveBeenCalledTimes(1)
    p.noRepeat(1)
  }, 20000)
}

// Compose two independent WebView records from the actual caller. Only the fixture presses Send.
for (const order of ['older', 'newer', 'status only'] as const) {
  const title = order === 'status only'
    ? 'keeps the older note when only the newer proof survived a restart'
    : `releases the ${order} paired note first after restart without consuming the other`
  it(title, async () => {
    const p = phone()
    const one = await replace(p, false)
    await waitFor(() => expect(saved()[0]?.actionId).toBe(one.id), timeout)
    await one.drafts.settled()
    const [a] = saved()
    expect(a.storedDraftId).toBe(one.a)
    p.extend(2)
    const release = order === 'status only' ? null : await p.holdVerified(one.id)
    cleanup()
    const two = await p.mount(2, sessionStorage)
    expect(two.drafts.draft(session).stored?.id).toBe(one.b)
    expect(field()).toHaveValue(words)
    p.controls.leaveNextSendUnconfirmed()
    await waitFor(() => expect(send()).toBeEnabled(), timeout)
    // A restored Send slot observes the full guard because nobody has typed in this window.
    await act(async () => { await new Promise<void>(done => setTimeout(done, SETTLE_MS + 50)) })
    expect(two.begin).not.toHaveBeenCalled()
    await two.person.click(send())
    expect(two.begin.mock.calls).toEqual([[session, { paired: true, onStored: expect.any(Function) as unknown }]])
    await waitFor(() => p.noRepeat(2), timeout)
    await waitFor(() => expect(saved(sessionStorage)[0]?.actionId).toBeTruthy(), timeout)
    await two.drafts.settled()
    const [b] = saved(sessionStorage)
    expect(b.storedDraftId).toBe(one.b)
    expect(b.actionId).not.toBe(a.actionId)
    expect(b.localId).not.toBe(a.localId)
    expect(b.pairedDraft?.draftId).toBe(a.pairedDraft?.draftId)
    expect(a.pairedDraft?.transferIds).toEqual([file(1).transfer_id])
    expect(b.pairedDraft?.transferIds).toEqual([file(1).transfer_id, file(2).transfer_id])
    cleanup()
    p.noRepeat(2)
    p.extend(3)
    const native = structuredClone(p.host.kept(session))
    expect(p.host.delivery(session)?.actionId).toBe(b.actionId)
    expect(native.submittedActionId).toBeNull()
    expect(writeRecord(deviceStore(localStorage), SUBMISSIONS_KEY, [a, b])).toBe(true)
    const [first, last] = order === 'older' ? [a, b] : [b, a]
    const current = await p.mount(3)
    const { drafts, settled } = current
    await waitFor(() => expect(field()).toHaveValue(words), timeout)
    expect(drafts.draft(session).stored?.id).toBe(one.b)
    if (release === null) {
      if (!a.actionId || !b.actionId) throw new Error('Missing paired actions')
      const notes = structuredClone(p.store.all())
      const before = p.reads.mock.calls.length
      p.applied.add(a.actionId)
      wake()
      await waitFor(() => expect(saved().map(r => r.localId)).toEqual([b.localId]), timeout)
      const older = p.reads.mock.calls.slice(before).filter(([request]) => request.action_id === a.actionId)
      expect(older.map(call => call[2])).toEqual(['pairedDraft', undefined])
      await drafts.settled()
      expect(settled()).toEqual([])
      expect(p.store.all()).toEqual(notes)
      expect(field()).toHaveValue(words)
      p.applied.add(b.actionId)
      wake()
      await waitFor(() => expect(settled().map(([id]) => id)).toEqual([b.localId]), timeout)
      await waitFor(() => expect(saved()).toEqual([]), timeout)
      await drafts.settled()
      expect(p.store.all().find(row => row.id === one.a)).toEqual(notes.find(row => row.id === one.a))
      expect(p.store.all().find(row => row.id === one.a)?.text).toBe(words)
      expect(field()).toHaveValue('')
      expect(p.host.kept(session)).toEqual(native)
      expect(screen.queryAllByTestId('m-upload')).toHaveLength(3)
      p.noRepeat(2)
      return
    }
    const untouched = structuredClone(p.store.all().find(row => row.id === last.storedDraftId))
    expect(untouched?.text).toBe(words)
    const expected: string[] = []
    for (const row of [first, last]) {
      if (!row.actionId || !row.pairedDraft) throw new Error('Missing stored receipt evidence')
      if (row === a) await act(async () => { release(); await Promise.resolve() })
      else p.applied.add(row.actionId)
      expected.push(row.localId)
      wake()
      await waitFor(() => expect(settled().map(([id]) => id)).toEqual(expected), timeout)
      expect(settled().at(-1)?.[2]).toMatchObject({ storedDraftId: row.storedDraftId, pairedDraft: row.pairedDraft })
      await waitFor(() => expect(saved().map(r => r.localId)).toEqual(row === first ? [last.localId] : []), timeout)
      await act(async () => { await drafts.settled() })
      if (row === first) expect(p.store.all().find(item => item.id === last.storedDraftId)).toEqual(untouched)
      expect(p.store.all().find(item => item.id === row.storedDraftId)?.text).not.toBe(words)
      expect(field()).toHaveValue(row === first && first === a ? words : '')
      expect(drafts.draft(session).stored?.id).toBe(one.b)
      expect(screen.queryAllByTestId('m-upload')).toHaveLength(3)
      const ids = [file(1).transfer_id, file(2).transfer_id, file(3).transfer_id]
      expect(drafts.draft(session).attachments.map(file => file.transferId)).toEqual(ids)
      expect(p.store.all().find(item => item.id === one.b)?.attachments.map(h => h.transfer_id)).toEqual(ids)
      expect(p.host.kept(session)).toEqual(native)
      p.noRepeat(2)
    }
    wake()
    await act(async () => { await drafts.settled() })
    expect(settled().map(([id]) => id)).toEqual(expected)
    expect(p.reads.mock.calls.every(call => call[2] === 'pairedDraft')).toBe(true)
    expect(p.store.all().map(row => [row.id, row.text])).toEqual([[one.b, '']])
    expect(p.edit).toHaveBeenCalledTimes(2)
    p.noRepeat(2)
  }, 30000)
}

it('keeps the inline receipt outside paired note settlement', async () => {
  const p = phone()
  const { drafts, begin, person, settled } = await p.mount(0)
  const held = p.controls.holdSendsAsReceived()
  await person.type(field(), words)
  await person.click(send())
  await waitFor(() => expect(held.count).toBe(1), timeout)
  await waitFor(() => expect(p.reads).toHaveBeenCalled(), timeout)
  const id = p.reads.mock.calls[0][0].action_id
  p.applied.add(id)
  wake()
  await waitFor(() => expect(settled()).toHaveLength(1), timeout)
  await drafts.settled()
  expect(begin.mock.calls).toHaveLength(1)
  const [target, options] = begin.mock.calls[0]
  expect(target).toBe(session)
  expect(Object.keys(options ?? {})).toEqual(['onStored'])
  expect(options).toHaveProperty('onStored', expect.any(Function))
  expect(options).not.toHaveProperty('paired')
  expect(settled()[0][2]?.pairedDraft).toBeUndefined()
  expect(p.reads.mock.calls.every(call => call[2] === undefined)).toBe(true)
  expect(p.edit).not.toHaveBeenCalled()
  expect(field()).toHaveValue('')
  expect(p.store.all()).toEqual([])
  p.noRepeat(1)
}, 15000)

async function reopenAfterRemoval(retired: boolean) {
  const p = phone()
  p.host.keep(session, file(1))
  const { person, drafts, uploads, settled } = await p.mount(1)
  await person.type(field(), words)
  await drafts.settled()
  const note = drafts.draft(session).stored?.id
  if (!note) throw new Error('Missing original stored note')
  p.controls.leaveNextSendUnconfirmed()
  await person.click(send())
  await waitFor(() => expect(p.reads).toHaveBeenCalled(), timeout)
  await drafts.settled()
  const [entry] = saved()
  if (!entry.actionId) throw new Error('Missing action')
  expect(entry.pairedDraft).toMatchObject({ noteId: note, transferIds: [file(1).transfer_id] })
  await person.click(screen.getByRole('button', { name: /^Back to sessions/ }))
  await waitFor(() => expect(p.controls.standings.tokenOf(session)).toBeUndefined(), timeout)
  if (retired) {
    p.host.settlePrompt(session, entry.actionId, true)
    expect(p.host.delivery(session)).toMatchObject({ retired: true, actionId: entry.actionId })
  } else {
    p.host.sent(session)
    expect(p.host.delivery(session)).toBeUndefined()
  }
  await openRow(person)
  await waitFor(() => expect(uploads.ready(session)).toBe(true), timeout)
  await waitFor(() => expect(screen.queryByTestId('m-upload')).toBeNull(), timeout)
  await drafts.settled()
  expect(field()).toHaveValue(words)
  expect(drafts.draft(session).stored?.id).toBe(note)
  expect(p.store.all()).toMatchObject([{ id: note, text: words, attachments: [] }])
  expect(settled()).toHaveLength(0)
  const before = p.reads.mock.calls.length
  p.applied.add(entry.actionId)
  wake()
  if (!retired) {
    await waitFor(() => expect(saved()).toEqual([]), timeout)
    expect(p.reads.mock.calls.slice(before).map(call => call[2])).toEqual(['pairedDraft', undefined])
    await drafts.settled()
    expect(settled()).toHaveLength(0)
    expect(field()).toHaveValue(words)
    expect(p.store.all()).toMatchObject([{ id: note, text: words, attachments: [] }])
    p.noRepeat(1)
    return
  }
  await waitFor(() => expect(settled()).toHaveLength(1), timeout)
  expect(p.reads.mock.calls.slice(before).map(call => call[2])).toEqual(['pairedDraft'])
  expect(settled()[0][2]).toMatchObject({ storedDraftId: note, pairedDraft: entry.pairedDraft })
  await act(async () => { await drafts.settled() })
  expect(field()).toHaveValue('')
  expect(p.store.all()).toEqual([])
  expect(saved()).toEqual([])
  expect(settled()).toHaveLength(1)
  p.noRepeat(1)
}

it('settles the original live note after reopen drops its old card before the receipt', async () => {
  await reopenAfterRemoval(true)
}, 20000)

it('keeps the live note after reopen when the earlier prompt has no proof', async () => {
  await reopenAfterRemoval(false)
}, 20000)

it('keeps the full confirmed binding list when the direct answer releases the original note', async () => {
  const p = phone()
  p.host.keep(session, file(1))
  const { person, drafts, settled } = await p.mount(1)
  await person.type(field(), words)
  await drafts.settled()
  const note = drafts.draft(session).stored?.id
  if (!note) throw new Error('Missing paired note')
  const hold = p.controls.holdMutation()
  try {
    await person.click(send())
    await waitFor(() => expect(hold.count).toBe(1), timeout)
    p.extend(2)
  } finally {
    act(() => { hold.release() })
  }
  await waitFor(() => expect(settled()).toHaveLength(1), timeout)
  expect(settled()[0][2]).toMatchObject({
    pairedRemoved: false, storedDraftId: note, pairedDraft: { noteId: note, transferIds: [file(1).transfer_id] }
  })
  const ids = [file(1).transfer_id, file(2).transfer_id]
  await waitFor(() => expect(drafts.draft(session).attachments.map(row => row.transferId)).toEqual(ids), timeout)
  await drafts.settled()
  expect(field()).toHaveValue('')
  expect(drafts.draft(session).stored?.id).toBe(note)
  expect(p.store.all().map(row => [row.id, row.text, row.attachments.map(h => h.transfer_id)]))
    .toEqual([[note, '', ids]])
  expect(screen.queryAllByTestId('m-upload')).toHaveLength(2)
  expect(p.host.kept(session).attachments).toHaveLength(2)
  expect(settled()).toHaveLength(1)
  p.noRepeat(1)
}, 20000)
