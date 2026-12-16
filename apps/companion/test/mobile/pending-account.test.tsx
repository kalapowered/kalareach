import { act, cleanup, render, screen, waitFor } from '@testing-library/react'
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

it('requires a new read when the same account returns during a restored prompt lookup', async () => {
  const { controls, port } = fakeHost()
  controls.reachAsPhone({ rights: ['session.view', 'agent.prompt', 'files.upload'], organisation: true })
  controls.account.set(signedIn('aa'))
  const mount = async () => {
    const watch = createRef<Watch>()
    const person = userEvent.setup()
    render(<AppProvider port={port}>
      <Probe watch={watch} />
      <MobileApp surface="android" storage={localStorage} />
    </AppProvider>)
    await waitFor(() => expect(watch.current?.account.current).toBe('aa'))
    await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
    await openRow(person)
    if (!watch.current) throw new Error('Missing phone stores')
    return { person, ...watch.current }
  }
  const first = await mount()
  controls.holdSendsAsReceived()
  controls.readReceiptsAs('dispatching')
  const original = port.actionRead.bind(port)
  const read = vi.spyOn(port, 'actionRead').mockImplementation(async (...args) => {
    const answer = await original(...args)
    return { ...answer, receipt: { ...answer.receipt, revision: '7', updated_at_ms: '700' } }
  })
  await first.person.type(screen.getByRole('textbox', { name: 'Message this session' }), 'Check the report.')
  await first.person.click(screen.getByRole('button', { name: 'Send' }))
  await waitFor(() => expect(controls.readActions).toHaveLength(1))
  const id = controls.readActions[0]
  const saved = () => readRecord<unknown>(deviceStore(localStorage), PROCESSING_KEY)
  const hold = { kind: 'read', value: [{
    actionId: id, method: 'agent.prompt.submit', state: 'dispatching', revision: '7'
  }] }
  await waitFor(() => expect(saved()).toEqual(hold))
  cleanup()

  let release = () => {}
  const pause = new Promise<void>(resolve => { release = resolve })
  let delayed = true
  controls.readReceiptsAs('unknown')
  read.mockImplementation(async (...args) => {
    const answer = await original(...args)
    const prior = delayed
    if (prior) await pause
    return { ...answer, receipt: { ...answer.receipt, revision: prior ? '8' : '9', updated_at_ms: prior ? '800' : '900' } }
  })
  const { account, uploads, receiptReads } = await mount()
  await waitFor(() => expect(controls.readActions).toHaveLength(2))
  const token = controls.standings.tokenOf(session)
  expect(token).toBeTruthy()
  const version = receiptReads.version([id])
  const mark = account.changes
  const cycle = uploads.cycle
  const held = () => {
    expect(receiptReads.processing([id])).toBe(true)
    expect(receiptReads.version([id])).toBe(version)
    expect(receiptReads.read(id)).toMatchObject({ state: 'dispatching', revision: '7', updatedAtMs: '0' })
    expect(saved()).toEqual(hold)
    expect(screen.queryByTestId('composer-send-anyway')).toBeNull()
    expect(controls.submissions).toBe(1)
  }
  held()
  // Both account notifications arrive before either status reply. The opening stays live.
  const answers: ((status: AccountView) => void)[] = []
  vi.spyOn(port, 'accountStatus').mockImplementation(() => new Promise(resolve => { answers.push(resolve) }))
  act(() => {
    controls.account.set(signedIn('bb'))
    controls.account.set(signedIn('aa'))
  })
  expect(account.current).toBe('aa')
  expect(account.changes).toBe(mark + 2)
  expect(uploads.cycle).toBe(cycle)
  expect(controls.standings.tokenOf(session)).toBe(token)
  held()
  await act(async () => { delayed = false; release(); await pause })
  held()
  await act(async () => {
    for (const answer of answers) answer(signedIn('aa'))
    document.dispatchEvent(new Event('visibilitychange'))
  })
  await waitFor(() => expect(receiptReads.read(id)).toMatchObject({ state: 'unknown', revision: '9', updatedAtMs: '900' }))
  expect(saved()).toEqual({ kind: 'read', value: [] })
  expect(receiptReads.processing([id])).toBe(false)
  expect(controls.submissions).toBe(1)
  expect(controls.queuedParams).toEqual([])
}, 30000)
