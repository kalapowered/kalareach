import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { createRef, useImperativeHandle, type Ref } from 'react'
import { afterEach, expect, it, vi } from 'vitest'
import { AppProvider, useApp } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { MobileApp } from '../../src/mobile/MobileApp'
import { deviceStore, PROCESSING_KEY, readRecord, SUBMISSIONS_KEY } from '../../src/mobile/model/store'
import type { AccountView } from '../../src/model/account'
import { openRow } from './open-row'

const session = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const signedIn = (mark: string): AccountView => ({
  state: 'signed_in', email: null, name: null, usage_readable: false,
  machines_readable: false, generation: 'g', mark, outcome: null
})
type Watch = Pick<ReturnType<typeof useApp>, 'account' | 'uploads' | 'receiptReads'>

function Probe({ watch }: { watch: Ref<Watch> }) {
  const { account, uploads, receiptReads } = useApp()
  useImperativeHandle(watch, () => ({ account, uploads, receiptReads }), [account, uploads, receiptReads])
  return null
}

afterEach(() => {
  cleanup()
  vi.restoreAllMocks()
  localStorage.removeItem(SUBMISSIONS_KEY)
  localStorage.removeItem(PROCESSING_KEY)
  localStorage.removeItem('kr.mobile.run')
})

const note = 'Check the report.'
const field = () => screen.getByRole('textbox', { name: 'Message this session' })
const retry = () => screen.getByTestId('composer-send-anyway')
const wake = async () => {
  await act(async () => { document.dispatchEvent(new Event('visibilitychange')) })
}

async function waiting(file: boolean) {
  const { controls, port } = fakeHost()
  controls.reachAsPhone({ rights: ['session.view', 'agent.prompt', 'files.upload'], organisation: true })
  controls.account.set(signedIn('aa'))
  if (file) controls.pairedUploads.keep(session, {
    transfer_id: '8a7b6c50-22bb-4c3d-8e4f-000000000801', environment_id: '3f1a2c40-11aa-4b2c-9d3e-000000000001',
    original_file_name: 'report.pdf', byte_len: '1024', content_digest: 'a'.repeat(43), session_id: session,
    declared_media_type: 'application/pdf', presented_as_image: false, preview: null,
    published_at_ms: '1', expires_at_ms: '4102444800000', submitted: false
  })
  const watch = createRef<Watch>()
  const person = userEvent.setup()
  render(<AppProvider port={port} uploadPollMs={10}>
    <Probe watch={watch} />
    <MobileApp surface="android" storage={localStorage} />
  </AppProvider>)
  await waitFor(() => expect(watch.current?.account.current).toBe('aa'))
  await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
  await openRow(person)
  if (file) await waitFor(() => expect(screen.getByTestId('upload-line')).toHaveTextContent('Added to this draft'))
  if (!watch.current) throw new Error('Missing phone stores')
  const { account, receiptReads, uploads } = watch.current
  const token = controls.standings.tokenOf(session)
  expect(token).toBeTruthy()
  const lookup = port.actionRead.bind(port)
  const read = vi.spyOn(port, 'actionRead').mockImplementation(async (...args) => {
    const answer = await lookup(...args)
    return { ...answer, receipt: { ...answer.receipt, revision: '7', updated_at_ms: '700' } }
  })
  const submit = vi.spyOn(port, 'composerSubmit')
  controls.holdSendsAsReceived()
  const state = file ? 'dispatching' : 'unknown'
  controls.readReceiptsAs(state)
  await person.type(field(), note)
  await person.click(screen.getByRole('button', { name: 'Send' }))
  await waitFor(() => expect(controls.readActions.length).toBeGreaterThan(0))
  const id = controls.readActions[0]
  const initial = { state, revision: '7', updatedAtMs: '700' }
  await waitFor(() => expect(receiptReads.read(id)).toMatchObject(initial))
  if (file) {
    expect(controls.pairedUploads.kept(session).submittedActionId).toBe(id)
    expect(receiptReads.processing([id])).toBe(true)
  } else {
    await waitFor(() => expect(retry()).toBeEnabled())
    await waitFor(() => expect(field()).toHaveValue(note))
  }
  await waitFor(() => expect(controls.drafts.all().map(draft => draft.text)).toEqual([note]))
  const version = receiptReads.version([id])
  const store = deviceStore(localStorage)
  const held = readRecord<unknown>(store, PROCESSING_KEY)
  const unchanged = () => {
    expect(controls.submissions).toBe(1)
    expect(submit).toHaveBeenCalledTimes(1)
    expect(controls.queuedParams).toEqual([])
    expect(controls.drafts.all().map(draft => draft.text)).toEqual([note])
    expect(receiptReads.read(id)).toMatchObject(initial)
    expect(receiptReads.version([id])).toBe(version)
    expect(readRecord<unknown>(store, PROCESSING_KEY)).toEqual(held)
    if (file) {
      expect(controls.pairedUploads.kept(session).submittedActionId).toBe(id)
      expect(screen.queryByTestId('composer-send-anyway')).toBeNull()
    }
  }
  const delay = async (outcome: 'unknown' | 'applied') => {
    let finish = () => {}
    const gate = new Promise<void>(resolve => { finish = resolve })
    let captured = false
    controls.readReceiptsAs(outcome)
    read.mockImplementationOnce(async (...args) => {
      const answer = await lookup(...args)
      captured = true
      await gate
      return { ...answer, receipt: { ...answer.receipt, revision: '8', updated_at_ms: '800' } }
    })
    if (file) await wake()
    else await person.click(retry())
    await waitFor(() => expect(captured).toBe(true))
    const last = read.mock.calls.at(-1)
    expect(last?.[0]).toEqual({ session_id: session, action_id: id })
    expect(last?.[1]).toBe(token)
    expect(last?.[2]).toBe(file ? 'pairedDraft' : undefined)
    read.mockRejectedValue(new Error('Fresh read unavailable'))
    return async () => {
      await act(async () => { finish(); await gate })
      await act(async () => { await new Promise(resolve => setTimeout(resolve, 0)) })
    }
  }
  const fresh = async (outcome: 'unknown' | 'applied') => {
    controls.readReceiptsAs(outcome)
    read.mockImplementation(async (...args) => {
      const answer = await lookup(...args)
      return { ...answer, receipt: { ...answer.receipt, revision: '9', updated_at_ms: '900' } }
    })
    await wake()
    await waitFor(() => expect(receiptReads.read(id)).toMatchObject({ state: outcome, revision: '9', updatedAtMs: '900' }))
    expect(controls.submissions).toBe(1)
    expect(controls.queuedParams).toEqual([])
  }
  return { person, controls, port, account, uploads, token, read, submit, delay, fresh, unchanged }
}

for (const file of [false, true]) {
  const kind = file ? 'paired receipt' : 'inline retry'
  it('discards an old ' + kind + ' answer after an account round trip', async () => {
    const p = await waiting(file)
    const old = await p.delay('unknown')
    const changes = p.account.changes
    const cycle = p.uploads.cycle
    const statuses: ((view: AccountView) => void)[] = []
    vi.spyOn(p.port, 'accountStatus').mockImplementation(() => new Promise(resolve => { statuses.push(resolve) }))
    act(() => {
      p.controls.account.set(signedIn('bb'))
      p.controls.account.set(signedIn('aa'))
    })
    expect(p.account.current).toBe('aa')
    expect(p.account.changes).toBe(changes + 2)
    expect(p.uploads.cycle).toBe(cycle)
    expect(p.controls.standings.tokenOf(session)).toBe(p.token)
    p.unchanged()
    await old()
    p.unchanged()
    await act(async () => { for (const status of statuses) status(signedIn('aa')) })
    await p.fresh('unknown')
  }, 30000)

  it('preserves the note when an old ' + kind + ' answer follows a new opening', async () => {
    const p = await waiting(file)
    const outcome = file ? 'unknown' : 'applied'
    const old = await p.delay(outcome)
    const before = p.read.mock.calls.length
    await p.person.click(screen.getByRole('button', { name: /^Back to sessions/ }))
    await openRow(p.person)
    const next = p.controls.standings.tokenOf(session)
    expect(next).toBeTruthy()
    expect(next).not.toBe(p.token)
    await waitFor(() => expect(p.read.mock.calls.slice(before).some(call => call[1] === next)).toBe(true))
    p.unchanged()
    await old()
    p.unchanged()
    await p.fresh(outcome)
  }, 30000)
}

for (const input of ['touch', 'Enter'] as const) {
  for (const switched of [false, true]) {
    it('checks an ordinary ' + input + ' press across ' + (switched ? 'an account round trip' : 'an unchanged sign-in'), async () => {
      const p = await waiting(false)
      const button = retry()
      const target = p.submit.mock.calls[0][0].target
      const [action] = p.controls.readActions
      const reads = p.read.mock.calls.length
      const changes = p.account.changes
      const cycle = p.uploads.cycle
      const pressed = p.controls.holdMutation()
      const finger = { button: 0, pointerId: 72, pointerType: 'touch', isPrimary: true, clientX: 0, clientY: 0 }
      const begin = () => {
        if (input === 'touch') fireEvent.pointerDown(button, finger)
        else {
          act(() => { button.focus() })
          fireEvent.keyDown(button, { key: 'Enter' })
        }
        expect(button).toHaveAttribute('data-pressed', 'true')
      }
      const release = () => {
        if (input === 'touch') {
          fireEvent.pointerUp(button, finger)
          fireEvent.click(button, { detail: 1 })
        } else fireEvent.keyUp(button, { key: 'Enter' })
      }
      begin()
      const answers: ((view: AccountView) => void)[] = []
      vi.spyOn(p.port, 'accountStatus').mockImplementation(() => new Promise(resolve => { answers.push(resolve) }))
      act(() => {
        p.controls.account.set(signedIn(switched ? 'bb' : 'aa'))
        p.controls.account.set(signedIn('aa'))
      })
      expect(p.account.current).toBe('aa')
      expect(p.account.changes).toBe(changes + (switched ? 2 : 0))
      expect(p.uploads.cycle).toBe(cycle)
      expect(p.controls.standings.tokenOf(session)).toBe(p.token)
      expect(retry()).toBe(button)
      p.unchanged()
      release()
      await act(async () => { await new Promise(resolve => setTimeout(resolve, 0)) })
      if (switched) {
        p.unchanged()
        expect(p.read).toHaveBeenCalledTimes(reads)
        expect(pressed.count).toBe(0)
        expect(field()).toHaveValue(note)
      }
      await act(async () => { for (const answer of answers) answer(signedIn('aa')) })
      if (switched) {
        begin()
        release()
      }
      await waitFor(() => expect(pressed.count).toBe(1))
      expect(p.submit).toHaveBeenCalledTimes(2)
      expect(p.controls.submissions).toBe(2)
      expect(p.controls.queuedParams).toEqual([])
      expect(p.submit.mock.calls[1][0]).toEqual({ text: note, draft_id: null, target })
      expect(p.submit.mock.calls[1][1]).toBe(p.token)
      expect(p.submit.mock.calls[1][2]).toEqual({ action_id: action, revision: '7' })
    }, 30000)
  }
}
