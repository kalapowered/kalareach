import { act, cleanup, render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { createRef, useImperativeHandle, type Ref } from 'react'
import { afterEach, expect, it, vi } from 'vitest'

import type { Receipt } from '@kalareach/protocol'

import { AppProvider, useApp } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { MobileApp } from '../../src/mobile/MobileApp'
import { restore } from '../../src/mobile/model/lifecycle'
import { deviceStore, PROCESSING_KEY, readRecord, SUBMISSIONS_KEY } from '../../src/mobile/model/store'
import { SETTLE_MS } from '../../src/mobile/session/settle'
import type { Submission } from '../../src/model/receipts'
import { openRow } from './open-row'

const session = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const opening = 'bc611b42-3e3f-4c81-81e7-a256ecc02ca6'
const localId = 'local:' + session + ':e19d83cb-05af-4999-a438-dd9b1d8963af'
const note = 'Compare the two totals.'
const file = {
  transfer_id: '3a10867c-0de8-4617-b16a-fe8f8d652119', environment_id: '3f1a2c40-11aa-4b2c-9d3e-000000000001',
  session_id: session, original_file_name: 'totals.pdf', byte_len: '312', content_digest: 'c'.repeat(43),
  declared_media_type: 'application/pdf', presented_as_image: false, preview: null,
  published_at_ms: '1', expires_at_ms: '4102444800000', submitted: false
}
const field = () => screen.getByRole('textbox', { name: 'Message this session' })
const button = (name: string) => screen.getByRole('button', { name })
const timeout = { timeout: 3200 }
type Stores = Pick<ReturnType<typeof useApp>, 'drafts' | 'uploads'>

afterEach(() => {
  cleanup()
  vi.restoreAllMocks()
  localStorage.removeItem(SUBMISSIONS_KEY)
  localStorage.removeItem(PROCESSING_KEY)
  localStorage.removeItem('kr.mobile.run')
})

function Probe({ stores }: { stores: Ref<Stores> }) {
  const { drafts, uploads } = useApp()
  useImperativeHandle(stores, () => ({ drafts, uploads }), [drafts, uploads])
  return null
}

function persisted() {
  const record = readRecord<Submission[]>(deviceStore(localStorage), SUBMISSIONS_KEY)
  if (record.kind !== 'read') throw new Error('Missing submission record')
  return record.value
}

function phone() {
  const { port, controls } = fakeHost()
  controls.reachAsPhone({ rights: ['session.view', 'agent.prompt', 'agent.cancel', 'files.upload'] })
  const sentTo = {
    applicationInstanceId: controls.records.sessionAgents(session).instances.instances[0].application_instance_id,
    agentBindingRevision: controls.records.agentOf(session).binding.binding_revision
  }
  const files = controls.pairedUploads
  files.keep(session, file)
  const { draft } = controls.drafts.save({
    id: null, expectedRevision: null, sessionId: session, ...sentTo, text: note,
    attachments: [file], state: 'open'
  })
  const mount = async () => {
    const stores = createRef<Stores>()
    const person = userEvent.setup()
    render(<AppProvider port={port} uploadPollMs={10}>
      <Probe stores={stores} />
      <MobileApp surface="ios" storage={localStorage} />
    </AppProvider>)
    await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
    await openRow(person)
    const view = stores.current
    if (!view) throw new Error('No current phone stores')
    await waitFor(() => expect(view.uploads.ready(session)).toBe(true), timeout)
    await view.drafts.settled()
    return { person, ...view }
  }
  return { controls, port, files, mount, sentTo, draft }
}

const cancelId = '00000000-0000-4000-8000-00000000abcd'
const stop = 'Interrupt the turn'
const remove = () => screen.getByRole('button', { name: /^Remove totals[.]pdf/ })
function cancelReceipt(): Receipt {
  return {
    action_id: cancelId, actor_id: 'owner:local', method: 'agent.cancel', method_version: 1,
    revision: '1', state: 'applied', error: null, payload_digest: '0'.repeat(64), reason: null,
    updated_at_ms: '0', accepted_deadline_ms: null
  }
}

type Phone = ReturnType<typeof phone>

function previous(p: Phone, identified: boolean) {
  return {
    localId, actionId: identified ? cancelId : null, label: stop, text: '', state: identified ? 'sent' : 'queued',
    createdAtMs: 1720092091123, error: null, sentTo: p.sentTo, opening, grantId: null,
    ...(identified && { revision: '1' })
  }
}

function reload(rows: readonly unknown[]) {
  localStorage.setItem('kr.mobile.run', '1')
  localStorage.setItem(SUBMISSIONS_KEY, JSON.stringify({ version: 1, value: rows }))
  expect(persisted()).toEqual(rows)
}

function observe(p: Phone) {
  const kept = structuredClone(p.files.kept(session))
  const noteBefore = structuredClone(p.controls.drafts.all())
  const end = vi.spyOn(p.port, 'draftEnd')
  const discard = vi.spyOn(p.port, 'deviceDraftDiscard')
  const edit = vi.spyOn(p.port, 'draftSetText')
  const settle = vi.spyOn(p.files, 'settlePrompt')
  const submit = vi.spyOn(p.port, 'composerSubmit')
  const queue = vi.spyOn(p.port, 'composerQueue')
  const read = vi.spyOn(p.port, 'actionRead').mockImplementation(async (params, token, purpose) => {
    if (params.action_id !== cancelId || params.session_id !== session ||
      token !== p.controls.standings.tokenOf(session) || purpose !== undefined) {
      throw new Error('Unexpected Stop lookup')
    }
    return { receipt: cancelReceipt(), result: null }
  })
  const unchanged = () => {
    expect(field()).toHaveValue(note)
    expect(screen.getByTestId('m-upload')).toHaveTextContent(file.original_file_name)
    expect(p.files.kept(session)).toEqual(kept)
    expect(p.controls.drafts.all()).toEqual(noteBefore)
    for (const call of [end, discard, edit, settle, submit, queue]) expect(call).not.toHaveBeenCalled()
    expect(p.controls.interrupts).toBe(0)
  }
  return { read, unchanged }
}

async function usable() {
  await waitFor(() => expect(button('Send')).toBeEnabled(), timeout)
  expect(button('Attach a photo or file')).toBeEnabled()
  expect(remove()).toBeEnabled()
  for (const name of ['Review earlier prompt', 'Check draft files', 'Check again', 'I checked; send anyway']) {
    expect(screen.queryByRole('button', { name })).toBeNull()
  }
}

for (const identified of [true, false]) {
  it('restores a released Stop beside a bound draft ' + (identified ? 'with a receipt' : 'without an ID'), async () => {
    const p = phone()
    const original = previous(p, identified)
    reload([original])
    const bytes = localStorage.getItem(SUBMISSIONS_KEY)
    const { read, unchanged } = observe(p)
    const { drafts } = await p.mount()
    if (identified) {
      await waitFor(() => expect(persisted()).toEqual([]), timeout)
      expect(read.mock.calls).toEqual([[
        { action_id: cancelId, session_id: session }, p.controls.standings.tokenOf(session)
      ]])
      expect(screen.getByTestId('send-state')).toHaveAttribute('data-state', 'applied')
    } else {
      expect(read).not.toHaveBeenCalled()
      // A read leaves the stored queued bytes alone. The active submission has an unknown outcome.
      expect(localStorage.getItem(SUBMISSIONS_KEY)).toBe(bytes)
      expect(persisted()).toEqual([original])
      expect(restore(deviceStore(localStorage)).submissions).toEqual([{
        ...original, actionId: null, state: 'unknown', createdAtMs: 0
      }])
      expect(screen.getByTestId('send-state')).toHaveAttribute('data-state', 'unknown')
    }
    await usable()
    await drafts.settled()
    unchanged()
  }, 20_000)
}

it('records the explicit action of a new Stop and restores it without a file lookup', async () => {
  const p = phone()
  const before = structuredClone(p.files.kept(session))
  const interrupt = vi.spyOn(p.port, 'composerInterrupt').mockResolvedValue({
    action_id: null, receipt: null, value: null, answer_lost: true
  })
  const { person } = await p.mount()
  await person.click(await screen.findByRole('button', { name: 'More ways to send' }))
  const action = await screen.findByRole('button', { name: 'Stop' })
  await new Promise(resolve => setTimeout(resolve, SETTLE_MS + 10))
  await person.click(action)
  await waitFor(() => expect(interrupt).toHaveBeenCalledTimes(1), timeout)
  await waitFor(() => expect(persisted()).toMatchObject([{
    composerAction: 'interrupt', text: '', label: stop, state: 'unknown', actionId: null
  }]), timeout)
  expect(persisted()[0]).not.toHaveProperty('shown')
  expect(p.files.kept(session)).toEqual(before)
  cleanup()
  const { read, unchanged } = observe(p)
  await p.mount()
  await usable()
  expect(read).not.toHaveBeenCalled()
  expect(interrupt).toHaveBeenCalledTimes(1)
  unchanged()
}, 20_000)

for (const kind of ['empty file text', 'same label', 'explicit Queue', 'stored note'] as const) {
  it('keeps the real file hold beside Stop for ' + kind, async () => {
    const p = phone()
    const prompt = {
      ...previous(p, false), localId: localId.slice(0, -1) + 'e',
      ...(kind === 'empty file text' ? { label: '' } :
        kind === 'same label' ? { text: stop } :
        kind === 'explicit Queue' ? { composerAction: 'queue' } : { storedDraftId: p.draft.id })
    }
    reload([previous(p, true), prompt])
    const { read, unchanged } = observe(p)
    const { drafts } = await p.mount()
    await waitFor(() => expect(persisted().map(row => row.localId)).toEqual([prompt.localId]), timeout)
    expect(read.mock.calls).toEqual([[
      { action_id: cancelId, session_id: session }, p.controls.standings.tokenOf(session)
    ]])
    await waitFor(() => expect(button('Review earlier prompt')).toBeEnabled(), timeout)
    expect(button('Send')).toBeDisabled()
    expect(button('Attach a photo or file')).toBeDisabled()
    expect(screen.queryByRole('button', { name: 'I checked; send anyway' })).toBeNull()
    await drafts.settled()
    unchanged()
  }, 20_000)
}

it('never stores a direct or observed pending Stop as a prompt', async () => {
  const p = phone()
  const saved = structuredClone(p.files.kept(session))
  const interrupt = vi.spyOn(p.port, 'composerInterrupt').mockResolvedValue({
    action_id: cancelId, value: null, answer_lost: false,
    receipt: { ...cancelReceipt(), state: 'received' }
  })
  const read = vi.spyOn(p.port, 'actionRead').mockResolvedValue({
    receipt: { ...cancelReceipt(), state: 'accepted', revision: '2' }, result: null
  })
  const { person } = await p.mount()
  await person.click(await screen.findByRole('button', { name: 'More ways to send' }))
  const action = await screen.findByRole('button', { name: 'Stop' })
  await new Promise(resolve => setTimeout(resolve, SETTLE_MS + 10))
  await person.click(action)
  await waitFor(() => expect(read).toHaveBeenCalled(), timeout)
  await waitFor(() => expect(persisted()).toMatchObject([{
    actionId: cancelId, composerAction: 'interrupt', revision: '2', state: 'sent'
  }]), timeout)
  expect(localStorage.getItem(PROCESSING_KEY)).toBeNull()
  await usable()
  cleanup()

  read.mockRejectedValue(new Error('Stop receipt unavailable'))
  const count = read.mock.calls.length
  await p.mount()
  await waitFor(() => expect(read.mock.calls.length).toBeGreaterThan(count), timeout)
  expect(read.mock.calls.at(-1)).toEqual([
    { action_id: cancelId, session_id: session }, p.controls.standings.tokenOf(session)
  ])
  await usable()
  expect(localStorage.getItem(PROCESSING_KEY)).toBeNull()
  expect(p.files.kept(session)).toEqual(saved)
  expect(interrupt).toHaveBeenCalledTimes(1)
  expect(p.controls.submissions).toBe(0)
}, 20_000)

it('restores only the file Queue hold beside a released Stop when the host cannot answer', async () => {
  const p = phone()
  reload([previous(p, true)])
  const { controls, files, port } = p
  const send = vi.spyOn(port, 'composerSubmit')
  const queue = vi.spyOn(port, 'composerQueue')
  const interrupt = vi.spyOn(port, 'composerInterrupt')
  const edit = vi.spyOn(port, 'draftSetText')
  const settle = vi.spyOn(files, 'settlePrompt')
  const lookup = port.actionRead.bind(port)
  const seen: { action: string; token?: string; purpose?: string }[] = []
  let mode: 'dispatching' | 'unavailable' | 'stale' | 'unknown' = 'dispatching'
  vi.spyOn(port, 'actionRead').mockImplementation(async (...args) => {
    const [{ action_id: id }, token, purpose] = args
    seen.push({ action: id, token, purpose })
    if (id === cancelId) {
      return { receipt: { ...cancelReceipt(), state: 'accepted', revision: '2' }, result: null }
    }
    if (mode === 'unavailable') throw new Error('Queue receipt unavailable')
    const answer = await lookup(...args)
    const revision = mode === 'dispatching' ? '7' : mode === 'stale' ? '6' : '8'
    return { ...answer, receipt: { ...answer.receipt, revision } }
  })
  const first = await p.mount()
  await waitFor(() => expect(seen.some(entry => entry.action === cancelId)).toBe(true), timeout)
  await usable()
  expect(localStorage.getItem(PROCESSING_KEY)).toBeNull()
  controls.holdSendsAsReceived()
  controls.readReceiptsAs('dispatching')
  await first.person.click(await screen.findByRole('button', { name: 'More ways to send' }))
  const action = await screen.findByRole('button', { name: 'Queue' })
  await waitFor(() => expect(action).toBeEnabled(), timeout)
  await first.person.click(action)
  await waitFor(() => expect(controls.queuedParams).toHaveLength(1), timeout)
  const marker = structuredClone(files.kept(session))
  const id = marker.submittedActionId
  if (!id || id === cancelId) throw new Error('Missing distinct file Queue action')
  expect(files.delivery(session)).toMatchObject({ actionId: id, method: 'agent.prompt.queue' })
  const hold = () => readRecord<unknown>(deviceStore(localStorage), PROCESSING_KEY)
  const pending = { kind: 'read', value: [
    { actionId: id, method: 'agent.prompt.queue', state: 'dispatching', revision: '7' }
  ] }
  await waitFor(() => expect(hold()).toEqual(pending), timeout)
  await waitFor(() => expect(persisted()).toMatchObject([
    { localId, actionId: cancelId, text: '' },
    { actionId: id, composerAction: 'queue', text: note, shown: { files: true, queued: true } }
  ]), timeout)
  const pressed = persisted()[1].localId
  await first.drafts.settled()
  cleanup()

  mode = 'unavailable'
  const offset = seen.length
  const again = await p.mount()
  const token = controls.standings.tokenOf(session)
  const checked = () => seen.slice(offset)
  await waitFor(() => expect(checked()).toEqual(expect.arrayContaining([
    { action: id, token, purpose: 'pairedDraft' },
    { action: cancelId, token, purpose: undefined }
  ])), timeout)
  const once = () => {
    expect(checked().every(call => call.token === token && (call.action === cancelId
      ? call.purpose === undefined : call.action === id && call.purpose === 'pairedDraft'))).toBe(true)
    expect(controls.submissions).toBe(1)
    expect(controls.queuedParams).toMatchObject([{ text: null, draft_id: marker.draftId }])
    expect(queue).toHaveBeenCalledTimes(1)
    expect(edit).toHaveBeenCalledTimes(1)
    expect(send).not.toHaveBeenCalled()
    expect(interrupt).not.toHaveBeenCalled()
    expect(settle).not.toHaveBeenCalled()
    expect(files.kept(session)).toEqual(marker)
    expect(files.ended).toEqual([])
    expect(persisted()).toMatchObject([
      { localId, actionId: cancelId, text: '' }, { localId: pressed, actionId: id, text: note }
    ])
    expect(button('Send')).toBeDisabled()
  }
  const held = () => {
    expect(hold()).toEqual(pending)
    expect(screen.queryByRole('button', { name: 'Review earlier prompt' })).toBeNull()
    expect(screen.queryByTestId('composer-send-anyway')).toBeNull()
    expect(screen.getByText('The host is still processing the earlier prompt.')).toBeVisible()
    once()
  }
  held()
  await again.person.click(button('Send'))
  await again.person.click(await screen.findByRole('button', { name: 'More ways to send' }))
  const blocked = await screen.findByRole('button', { name: 'Queue' })
  expect(blocked).toBeDisabled()
  await again.person.click(blocked)
  await again.person.keyboard('{Escape}')
  await waitFor(() => expect(blocked).not.toBeInTheDocument(), timeout)
  held()

  const wake = async (next: 'stale' | 'unknown') => {
    mode = next
    const count = checked().filter(call => call.action === id).length
    controls.readReceiptsAs('unknown')
    await act(async () => { document.dispatchEvent(new Event('visibilitychange')) })
    await waitFor(() => expect(checked().filter(call => call.action === id).length).toBeGreaterThan(count), timeout)
  }
  await wake('stale')
  held()
  await wake('unknown')
  await waitFor(() => expect(screen.getByTestId('composer-send-anyway')).toBeEnabled(), timeout)
  expect(hold()).toEqual({ kind: 'read', value: [] })
  once()
}, 30_000)
