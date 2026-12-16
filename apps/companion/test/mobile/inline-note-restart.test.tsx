import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { createRef, useImperativeHandle, type Ref } from 'react'
import { afterEach, expect, it, vi } from 'vitest'
import { AppProvider, useApp } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { MobileApp } from '../../src/mobile/MobileApp'
import { deviceStore, readRecord, SUBMISSIONS_KEY, writeRecord } from '../../src/mobile/model/store'
import type { DraftBook } from '../../src/model/draft-book'
import type { Submission } from '../../src/model/receipts'
import { openRow } from './open-row'

const session = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const text = 'continue'
const field = () => screen.getByRole('textbox', { name: 'Message this session' })
const timeout = { timeout: 4000 }

afterEach(() => {
  cleanup()
  vi.restoreAllMocks()
  localStorage.removeItem(SUBMISSIONS_KEY)
  localStorage.removeItem('kr.mobile.run')
})

function saved() {
  const result = readRecord<Submission[]>(deviceStore(localStorage), SUBMISSIONS_KEY)
  if (result.kind !== 'read') throw new Error('No submission record')
  return result.value
}

function Probe({ book }: { book: Ref<DraftBook> }) {
  const { drafts } = useApp()
  useImperativeHandle(book, () => drafts, [drafts])
  return null
}

function phone() {
  const { port, controls } = fakeHost()
  controls.reachAsPhone({ rights: ['session.view', 'agent.prompt', 'files.upload'] })
  controls.holdSendsAsReceived()
  const applied = new Set<string>()
  const submit = vi.spyOn(port, 'composerSubmit')
  const normal = port.actionRead.bind(port)
  vi.spyOn(port, 'actionRead').mockImplementation((...args) => {
    if (args[2] !== 'pairedDraft') controls.readReceiptsAs(applied.has(args[0].action_id) ? 'applied' : 'unknown')
    return normal(...args)
  })
  async function mount() {
    const ref = createRef<DraftBook>()
    const person = userEvent.setup()
    render(<AppProvider port={port} uploadPollMs={10}>
      <Probe book={ref} />
      <MobileApp surface="android" storage={localStorage} />
    </AppProvider>)
    await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
    await openRow(person)
    if (!ref.current) throw new Error('Missing draft book')
    const book = ref.current
    await act(() => book.settled())
    const change = async (value: string) => {
      fireEvent.change(field(), { target: { value } })
      await act(() => book.settled())
      expect(field()).toHaveValue(value)
    }
    const press = async (again: boolean) => {
      const button = await screen.findByRole('button', { name: again ? 'I checked; send anyway' : 'Send' })
      await waitFor(() => expect(button).toBeEnabled(), timeout)
      await person.click(button)
      await waitFor(() => {
        expect(controls.submissions).toBe(again ? 2 : 1)
        expect(saved()).toHaveLength(again ? 2 : 1)
        expect(saved().every(row => row.state === 'unknown' && row.actionId)).toBe(true)
        expect(field()).toHaveValue(text)
      }, timeout)
      await act(() => book.settled())
      const note = controls.drafts.all()[0]
      expect(controls.drafts.all()).toHaveLength(1)
      expect(book.draft(session).stored).toEqual({ id: note.id, revision: note.revision })
      expect(saved().every(row => row.storedDraftId === note.id)).toBe(true)
      return note
    }
    return { book, change, press }
  }
  return { controls, port, submit, mount, applied }
}

for (const mode of ['original', 'edited', 'listed', 'edited list', 'retry', 'edited retry', 'missing', 'malformed', 'stale'] as const) {
  it('settles an inline note after restart: ' + mode, async () => {
    const { controls, port, submit, mount, applied } = phone()
    const first = await mount()
    await first.change(text)
    const original = await first.press(false)
    const [sent] = saved()
    const action = sent.actionId
    if (!action) throw new Error('Missing first action')
    const retry = mode === 'retry' || mode === 'edited retry'
    if (retry) {
      const claimed = await first.press(true)
      expect(claimed.id).toBe(original.id)
      expect(claimed.revision).not.toBe(original.revision)
      expect(submit.mock.calls[1][2]).toEqual({ action_id: action, revision: sent.revision })
    }
    const recorded = saved()
    if (mode === 'edited' || mode === 'edited retry') {
      await first.change('another thought')
      await first.change(text)
    }
    expect(saved()).toEqual(recorded)
    cleanup()

    // Another window can replace a listed note at the same address and with identical words.
    const store = controls.drafts
    const listed = mode === 'listed' || mode === 'edited list'
    if (mode === 'edited list') {
      store.writeAsAnotherWindow(original.id, { text: 'another thought' })
      store.writeAsAnotherWindow(original.id, { text })
    }
    if (listed) store.save({
      id: null, expectedRevision: null, sessionId: session, text: 'other note', state: 'open', attachments: [],
      applicationInstanceId: original.applicationInstanceId, agentBindingRevision: original.agentBindingRevision
    })
    const current = store.all()[0]
    expect(current).toMatchObject({ id: original.id, text })
    if (mode.startsWith('edited')) expect(current.revision).not.toBe(original.revision)
    if (mode === 'missing' || mode === 'malformed' || mode === 'stale') {
      const storedDraftRevision = mode === 'missing' ? undefined : mode === 'malformed' ? Number(current.revision) : '1'
      expect(current.revision).not.toBe('1')
      writeRecord(deviceStore(localStorage), SUBMISSIONS_KEY, [{ ...sent, storedDraftRevision }])
    }
    const snapshot = structuredClone(store.all())
    const discard = vi.spyOn(port, 'deviceDraftDiscard')
    const reads = controls.readActions.length
    applied.add(action)
    const next = await mount()
    expect(next.book).not.toBe(first.book)
    await waitFor(() => {
      expect(controls.readActions.slice(reads)).toContain(action)
      expect(saved().some(row => row.actionId === action)).toBe(false)
    }, timeout)
    await act(() => next.book.settled())
    expect(submit).toHaveBeenCalledTimes(retry ? 2 : 1)
    expect(controls.queuedParams).toEqual([])
    const remove = mode === 'original' || mode === 'listed' || mode === 'retry'
    expect(store.all(), 'The late receipt removed an unowned note').toEqual(
      remove ? snapshot.filter(note => note.id !== original.id) : snapshot
    )
    const visible = listed ? 'other note' : remove ? '' : text
    expect(field()).toHaveValue(visible)
    expect(next.book.draft(session).text).toBe(visible)
    expect(next.book.snapshot().kept.map(row => row.id)).toEqual(listed && !remove ? [original.id] : [])
    expect(discard).toHaveBeenCalledTimes(remove ? 1 : 0)
    if (remove) expect(discard).toHaveBeenCalledWith({ id: current.id, expectedRevision: current.revision })
  }, 20_000)
}

it('follows the stored version through an explicit inline retry but no further edit', async () => {
  const { mount, submit } = phone()
  const { book, change, press } = await mount()
  await change(text)
  const first = await press(false)
  const original = saved()[0]
  expect(original).toMatchObject({ storedDraftId: first.id, storedDraftRevision: first.revision })
  expect(original.pairedDraft).toBeUndefined()
  const retry = await press(true)
  expect(retry.id).toBe(first.id)
  expect(retry.revision).not.toBe(first.revision)
  const returned = saved()
  expect(returned).toHaveLength(2)
  expect(returned[0].actionId).toBe(original.actionId)
  expect(returned[1].actionId).not.toBe(original.actionId)
  for (const row of returned) {
    expect(row).toMatchObject({ storedDraftId: retry.id, storedDraftRevision: retry.revision })
    expect(row.pairedDraft).toBeUndefined()
    expect(row.shown?.files).toBe(false)
  }
  await change('another thought')
  await change(text)
  expect(saved()).toEqual(returned)
  expect(book.draft(session).stored?.revision).not.toBe(retry.revision)
  expect(submit).toHaveBeenCalledTimes(2)
}, 20_000)
