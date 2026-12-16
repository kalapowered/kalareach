import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { createRef, useImperativeHandle, type Ref } from 'react'
import { afterEach, expect, it, vi } from 'vitest'
import { AppProvider, useApp } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { MobileApp } from '../../src/mobile/MobileApp'
import { deviceStore, PROCESSING_KEY, readRecord, SUBMISSIONS_KEY } from '../../src/mobile/model/store'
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
  localStorage.removeItem(PROCESSING_KEY)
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
  const submit = vi.spyOn(port, 'composerSubmit')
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
  return { controls, port, submit, mount }
}

for (const edited of [false, true]) {
  it('retains both restart records for the ' + (edited ? 'edited note' : 'original note'), async () => {
    const { controls, port, mount, submit } = phone()
    const lookup = port.actionRead.bind(port)
    type Answer = 'unknown' | 'accepted' | 'applied'
    let state: Answer = 'unknown'
    let revision = '1'
    let available = true
    const read = vi.spyOn(port, 'actionRead').mockImplementation(async (...args) => {
      if (!available) throw new Error('Receipt unavailable')
      controls.readReceiptsAs(state)
      const result = await lookup(...args)
      return { ...result, receipt: { ...result.receipt, revision } }
    })
    const first = await mount()
    await first.change(text)
    const note = await first.press(false)
    const [original] = saved()
    const id = original.actionId
    if (!id) throw new Error('Missing initial action')
    expect(original).toMatchObject({ storedDraftId: note.id, storedDraftRevision: note.revision })
    const pending = () => readRecord<unknown>(deviceStore(localStorage), PROCESSING_KEY)
    const wake = async (value: Answer, stamp: string) => {
      const before = read.mock.calls.length
      state = value
      revision = stamp
      await act(async () => { document.dispatchEvent(new Event('visibilitychange')) })
      await waitFor(() => expect(read.mock.calls.length).toBeGreaterThan(before), timeout)
      expect(read.mock.calls.at(-1)?.[0]).toEqual({ session_id: session, action_id: id })
    }
    await wake('accepted', '9')
    const hold = () => {
      expect(pending()).toMatchObject({ kind: 'read', value: [
        { actionId: id, method: 'agent.prompt.submit', state: 'accepted', revision: '9' }
      ] })
      expect(saved()).toMatchObject([{
        actionId: id, localId: original.localId, text, storedDraftId: note.id, storedDraftRevision: note.revision
      }])
      expect(field()).toHaveValue(text)
      expect(screen.getByRole('button', { name: 'Send' })).toBeDisabled()
      expect(screen.queryByTestId('composer-send-anyway')).toBeNull()
      expect(submit).toHaveBeenCalledTimes(1)
    }
    await waitFor(hold, timeout)
    if (edited) {
      await first.change('another thought')
      await first.change(text)
    }
    hold()
    const snapshot = structuredClone(controls.drafts.all())
    expect(snapshot[0].id).toBe(note.id)
    expect(snapshot[0].revision === note.revision).toBe(!edited)
    cleanup()
    const count = read.mock.calls.length
    available = false
    const discard = vi.spyOn(port, 'deviceDraftDiscard')
    const next = await mount()
    await waitFor(() => expect(read.mock.calls.length).toBeGreaterThan(count), timeout)
    expect(next.book).not.toBe(first.book)
    hold()
    available = true
    await wake('applied', '8')
    await act(() => next.book.settled())
    hold()
    expect(discard).not.toHaveBeenCalled()
    await wake('applied', '10')
    await waitFor(() => expect(saved()).toEqual([]), timeout)
    await act(() => next.book.settled())
    expect(pending()).toMatchObject({ kind: 'read', value: [] })
    expect(field()).toHaveValue(edited ? text : '')
    expect(controls.drafts.all()).toEqual(edited ? snapshot : [])
    expect(discard).toHaveBeenCalledTimes(edited ? 0 : 1)
    if (!edited) expect(discard).toHaveBeenCalledWith({ id: note.id, expectedRevision: note.revision })
    expect(submit).toHaveBeenCalledTimes(1)
    expect(controls.submissions).toBe(1)
  }, 20_000)
}
