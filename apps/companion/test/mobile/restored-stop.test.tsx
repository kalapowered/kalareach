import { cleanup, render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { createRef, useImperativeHandle, type Ref } from 'react'
import { afterEach, expect, it, vi } from 'vitest'

import type { Receipt } from '@kalareach/protocol'

import { AppProvider, useApp } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { MobileApp } from '../../src/mobile/MobileApp'
import { restore } from '../../src/mobile/model/lifecycle'
import { deviceStore, readRecord, SUBMISSIONS_KEY } from '../../src/mobile/model/store'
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
