import type { Receipt } from '@kalareach/protocol'
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { createRef, useImperativeHandle, useState, type ReactNode, type Ref } from 'react'
import { afterEach, expect, it, vi } from 'vitest'
import { AppProvider, useApp } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import type { HostPort, SessionStanding } from '../../src/host/port'
import { MobileApp } from '../../src/mobile/MobileApp'
import { deviceStore, PROCESSING_KEY, readRecord, SUBMISSIONS_KEY } from '../../src/mobile/model/store'
import { useDraftReceipt } from '../../src/mobile/useDraftReceipt'
import { useLifecycle } from '../../src/mobile/useLifecycle'
import type { AccountView } from '../../src/model/account'
import { queued, type Submission } from '../../src/model/receipts'
import { openRow } from './open-row'

const session = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const action = '8a7b6c50-22bb-4c3d-8e4f-000000000105'
const marker = '8a7b6c50-22bb-4c3d-8e4f-000000000107'
const token = 'opening-restart-holds'
const share = '5d0e2a40-77aa-4b2c-9d3e-000000000901'
const text = 'continue'
const field = () => screen.getByRole('textbox', { name: 'Message this session' })
const timeout = { timeout: 4000 }
const open: SessionStanding = {
  state: 'open', via: 'share', grant_id: share, actions: ['session.view', 'agent.prompt'],
  includes_live_screen: true, history_from_ms: null, ends_at_ms: null
}
const signedIn = (mark: string): AccountView => ({
  state: 'signed_in', email: null, name: null, usage_readable: false,
  machines_readable: false, generation: 'g', mark, outcome: null
})

afterEach(() => {
  cleanup()
  vi.restoreAllMocks()
  for (const key of [SUBMISSIONS_KEY, PROCESSING_KEY, 'kr.mobile.run']) localStorage.removeItem(key)
})

function receipt(state: string, revision: string, method = 'agent.prompt.submit'): Receipt {
  return {
    action_id: action, method, method_version: 1, state, revision, updated_at_ms: revision
  } as unknown as Receipt
}

const pending = () => readRecord<{ actionId: string }[]>(deviceStore(localStorage), PROCESSING_KEY)
const rows = () => readRecord<Submission[]>(deviceStore(localStorage), SUBMISSIONS_KEY)

type Stores = Pick<ReturnType<typeof useApp>, 'drafts' | 'openings' | 'receiptReads'>
function Probe({ stores }: { stores: Ref<Stores> }) {
  const { drafts, openings, receiptReads } = useApp()
  useImperativeHandle(stores, () => ({ drafts, openings, receiptReads }), [drafts, openings, receiptReads])
  return null
}

function phone(storage: Storage = localStorage) {
  const { port, controls } = fakeHost()
  controls.reachAsPhone({ rights: ['session.view', 'agent.prompt', 'files.upload'] })
  controls.holdSendsAsReceived()
  function start() {
    const stores = createRef<Stores>()
    render(<AppProvider port={port} uploadPollMs={10}>
      <Probe stores={stores} />
      <MobileApp surface="android" storage={storage} />
    </AppProvider>)
    return stores
  }
  /** The application taken away and started again on the same device storage and host: nothing else is kept. */
  function restart() {
    cleanup()
    const { current } = start()
    if (!current) throw new Error('Missing app stores')
    return current
  }
  async function mount() {
    const stores = start()
    const person = userEvent.setup()
    await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
    await openRow(person)
    if (!stores.current) throw new Error('Missing app stores')
    const { drafts, openings, receiptReads } = stores.current
    await act(() => drafts.settled())
    fireEvent.change(field(), { target: { value: text } })
    await act(() => drafts.settled())
    return { person, drafts, openings, receiptReads }
  }
  return { controls, port, mount, restart }
}

it('keeps the processing hold of a pending direct answer that comes after its opening ended', async () => {
  const { controls, mount } = phone()
  const { person, openings } = await mount()
  const held = controls.holdMutation()
  await person.click(screen.getByRole('button', { name: 'Send' }))
  await waitFor(() => expect(held.count).toBe(1), timeout)
  const opening = openings.tokenOf(session)
  expect(opening).toBeTruthy()
  act(() => { openings.end(session, opening ?? '') })
  await act(async () => { held.release() })
  await waitFor(() => expect(pending()).toMatchObject({ kind: 'read', value: [{ method: 'agent.prompt.submit', state: 'received' }] }), timeout)
  expect(controls.submissions).toBe(1)
})

it('writes the row with its action before the processing record that names the action', async () => {
  // A phone that is taken away right after the processing record is written writes nothing more.
  let stopped = false
  const dying: Storage = {
    get length() { return localStorage.length },
    clear: () => { localStorage.clear() },
    getItem: (key) => localStorage.getItem(key),
    key: (index) => localStorage.key(index),
    removeItem: (key) => { if (!stopped) localStorage.removeItem(key) },
    setItem: (key, value) => {
      if (stopped) return
      localStorage.setItem(key, value)
      if (key === PROCESSING_KEY) stopped = true
    }
  }
  const { controls, mount } = phone(dying)
  const { person } = await mount()
  await person.click(screen.getByRole('button', { name: 'Send' }))
  await waitFor(() => expect(stopped).toBe(true), timeout)
  const saved = pending()
  if (saved.kind !== 'read') throw new Error('No processing record')
  expect(saved.value).toHaveLength(1)
  expect(rows()).toMatchObject({ kind: 'read', value: [{ actionId: saved.value[0].actionId }] })
  expect(controls.submissions).toBe(1)
})

it('notes the direct answer of a Steer as a processing hold and keeps it across a restart', async () => {
  const { controls, mount, restart } = phone()
  const { person } = await mount()
  await person.click(await screen.findByRole('button', { name: 'More ways to send' }))
  await waitFor(() => { expect(screen.getByRole('button', { name: 'Steer' })).toBeEnabled() }, timeout)
  await person.click(screen.getByRole('button', { name: 'Steer' }))
  await waitFor(() => {
    expect(controls.standings.carried.filter((call) => call.command === 'composerSteer'), 'the steer reached the host').toHaveLength(1)
  }, timeout)
  await waitFor(() => {
    expect(pending(), 'the steer was noted as a processing record').toMatchObject(
      { kind: 'read', value: [{ method: 'agent.turn.steer', state: 'received' }] }
    )
  }, timeout)
  expect(controls.submissions).toBe(0)
  const saved = pending()
  if (saved.kind !== 'read') throw new Error('No processing record')
  const { receiptReads } = restart()
  expect(receiptReads.pendingPrompts(), 'the restarted run holds the steer').toMatchObject(
    [{ actionId: saved.value[0].actionId, method: 'agent.turn.steer', state: 'received' }]
  )
})

it('forgets the processing record of a prompt whose row is gone and keeps a record that never had one', async () => {
  const { port } = fakeHost()
  const seen = createRef<{ app: ReturnType<typeof useApp>; lifecycle: ReturnType<typeof useLifecycle> }>()
  function Hook() {
    const app = useApp()
    const lifecycle = useLifecycle(null)
    useImperativeHandle(seen, () => ({ app, lifecycle }))
    return null
  }
  render(<AppProvider port={port}><Hook /></AppProvider>)
  const reads = () => {
    if (!seen.current) throw new Error('Missing hook')
    return seen.current
  }
  act(() => {
    reads().app.receiptReads.restorePending([
      { actionId: marker, method: 'agent.prompt.submit', state: 'accepted', revision: '3' }
    ])
  })
  const row = { ...queued('local:' + session + ':' + action, text, 1), actionId: action, state: 'sent' as const }
  act(() => { reads().lifecycle.setSubmissions((current) => [...current, row]) })
  act(() => { reads().app.receiptReads.note(receipt('accepted', '5')) })
  expect(reads().app.receiptReads.pendingPrompts().map((each) => each.actionId).sort()).toEqual([action, marker].sort())
  act(() => { reads().lifecycle.setSubmissions(() => []) })
  expect(reads().app.receiptReads.pendingPrompts().map((each) => each.actionId)).toEqual([marker])
})

it('does not keep the answer of a paired read that straddles an account change', async () => {
  const { port, controls } = fakeHost()
  controls.account.set(signedIn('aa'))
  let release = () => {}
  const pause = new Promise<void>((resolve) => { release = resolve })
  const read = vi.spyOn(port, 'actionRead').mockImplementation(async () => {
    await pause
    return { receipt: receipt('accepted', '5') } as unknown as Awaited<ReturnType<HostPort['actionRead']>>
  })
  const watch = createRef<Stores & Pick<ReturnType<typeof useApp>, 'account'>>()
  function Seen() {
    const app = useApp()
    useImperativeHandle(watch, () => app)
    return null
  }
  function Ready({ children }: { children: ReactNode }) {
    const { openings, uploads } = useApp()
    useState(() => {
      openings.begin(session, token, share, Date.now())
      openings.apply(session, token, open, Date.now())
      uploads.attach(session, {} as never)
      return null
    })
    return children
  }
  function Reader() {
    useDraftReceipt(session, token, action, true, false, true, () => undefined)
    return null
  }
  const { rerender } = render(<AppProvider port={port}><Seen /></AppProvider>)
  await waitFor(() => expect(watch.current?.account.current).toBe('aa'))
  rerender(<AppProvider port={port}><Seen /><Ready><Reader /></Ready></AppProvider>)
  await waitFor(() => expect(read).toHaveBeenCalled())
  if (!watch.current) throw new Error('Missing stores')
  const { account, receiptReads } = watch.current
  const changes = account.changes
  vi.spyOn(port, 'accountStatus').mockImplementation(() => new Promise(() => {}))
  act(() => {
    controls.account.set(signedIn('bb'))
    controls.account.set(signedIn('aa'))
  })
  expect(account.current).toBe('aa')
  expect(account.changes).toBe(changes + 2)
  await act(async () => { release(); await pause })
  await act(async () => { await Promise.resolve() })
  expect(receiptReads.read(action)).toBeUndefined()
})
