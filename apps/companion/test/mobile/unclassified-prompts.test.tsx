import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { createRef, useImperativeHandle, type Ref } from 'react'
import { afterEach, expect, it, vi } from 'vitest'

import { AppProvider, useApp } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { MobileApp } from '../../src/mobile/MobileApp'
import { restore } from '../../src/mobile/model/lifecycle'
import { deviceStore, SUBMISSIONS_KEY } from '../../src/mobile/model/store'
import { openRow } from './open-row'

const session = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const opening = 'bc611b42-3e3f-4c81-81e7-a256ecc02ca6'
const note = 'Compare the two totals.'
const file = {
  transfer_id: '3a10867c-0de8-4617-b16a-fe8f8d652119', environment_id: '3f1a2c40-11aa-4b2c-9d3e-000000000001',
  session_id: session, original_file_name: 'totals.pdf', byte_len: '312', content_digest: 'c'.repeat(43),
  declared_media_type: 'application/pdf', presented_as_image: false, preview: null,
  published_at_ms: '1', expires_at_ms: '4102444800000', submitted: false
}
const text = () => screen.getByRole('textbox', { name: 'Message this session' })
const retry = () => screen.queryByRole('button', { name: 'I checked; send anyway' })
const review = () => screen.queryByRole('button', { name: 'Review earlier prompt' })
const send = () => screen.getByRole('button', { name: 'Send' })
const timeout = { timeout: 3500 }
type Stores = Pick<ReturnType<typeof useApp>, 'drafts' | 'uploads'>

function Probe({ stores }: { stores: Ref<Stores> }) {
  const { drafts, uploads } = useApp()
  useImperativeHandle(stores, () => ({ drafts, uploads }), [drafts, uploads])
  return null
}

afterEach(() => {
  cleanup()
  vi.restoreAllMocks()
  localStorage.removeItem(SUBMISSIONS_KEY)
  localStorage.removeItem('kr.mobile.run')
})

// The released phone wrote the queued row before the claim. A null claim added no key.
// A received answer added the action and revision but still no draft identity.
function releasedBytes(ids: readonly (string | null)[], sentTo: { applicationInstanceId: string; agentBindingRevision: string }) {
  const value = ids.map((actionId, i) => ({
    localId: 'local:' + session + ':e19d83cb-05af-4999-a438-dd9b1d8963a' + String(i),
    actionId, label: note, text: note, state: actionId ? 'sent' : 'queued',
    createdAtMs: 1720092091123 + i, error: null, sentTo, opening, grantId: null,
    ...(actionId ? { revision: '1' } : {})
  }))
  return JSON.stringify({ version: 1, value })
}

type Discovery = 'ready' | 'delayed' | 'failed'
async function reopen(count: number, withFile: boolean, discovery: Discovery = 'ready', restricted = false) {
  const { port, controls } = fakeHost()
  controls.reachAsPhone({ rights: ['session.view', 'agent.prompt', 'files.upload'] })
  const sentTo = {
    applicationInstanceId: controls.records.sessionAgents(session).instances.instances[0].application_instance_id,
    agentBindingRevision: controls.records.agentOf(session).binding.binding_revision
  }
  const files = controls.pairedUploads
  if (withFile) files.keep(session, file)
  const ids: string[] = []
  if (count) {
    const target = { subject: { session_id: session, application_instance_id: sentTo.applicationInstanceId },
      binding_revision: sentTo.agentBindingRevision }
    await port.openSession({ sessionId: session, grantId: null, opening })
    controls.holdSendsAsReceived()
    for (let i = 0; i < count; i++) {
      const kept = withFile ? files.setText(session, note) : null
      const reply = kept
        ? await port.composerSubmit({ target, draft_id: kept.draftId, text: null,
          localId: 'local:' + session + ':e19d83cb-05af-4999-a438-dd9b1d8963a' + String(i),
          expected: { draftId: kept.draftId, revision: kept.revision, transferIds: [file.transfer_id] } }, opening)
        : await port.composerSubmit({ target, draft_id: null, text: note }, opening)
      if (!reply.action_id) throw new Error('Missing synthetic action')
      ids.push(reply.action_id)
      if (kept) files.settlePrompt(session, reply.action_id, false)
    }
    await port.leaveSession(session, opening)
  }
  expect(files.delivery(session)).toBeUndefined()
  const saved = structuredClone(files.kept(session))
  expect(saved.submittedActionId).toBeNull()
  expect(saved.submittedLocalId).toBeNull()
  // Only the current note is in the local book. The old press cannot claim it.
  controls.drafts.save({ id: null, expectedRevision: null, sessionId: session, ...sentTo, text: note,
    attachments: [], state: 'open' })
  const bytes = releasedBytes(ids.length ? ids : [null], sentTo)
  localStorage.setItem('kr.mobile.run', '1')
  localStorage.setItem(SUBMISSIONS_KEY, bytes)
  const original = restore(deviceStore(localStorage)).submissions
  expect(original.map(row => row.actionId)).toEqual(ids.length ? ids : [null])
  for (const row of original) {
    expect(row).not.toHaveProperty('storedDraftId')
    expect(row.shown).toBeUndefined()
    expect(row.pairedDraft).toBeUndefined()
    expect(row).toMatchObject({ state: 'unknown', createdAtMs: 0, text: note, sentTo })
  }
  if (restricted) controls.setRights(['session.view', 'agent.prompt'])
  const create = port.draftCreate.bind(port)
  const lookup = vi.spyOn(port, 'draftCreate')
  let unlock = () => {}
  const wait = new Promise<void>(resolve => { unlock = resolve })
  if (discovery === 'delayed') lookup.mockImplementationOnce(async (...args) => {
    await wait
    return create(...args)
  })
  if (discovery === 'failed') lookup.mockRejectedValueOnce(new Error('File list unavailable'))
  const read = vi.spyOn(port, 'actionRead')
  const submit = vi.spyOn(port, 'composerSubmit')
  const queue = vi.spyOn(port, 'composerQueue')
  const edit = vi.spyOn(port, 'draftSetText')
  const discard = vi.spyOn(port, 'deviceDraftDiscard')
  const end = vi.spyOn(port, 'draftEnd')
  const baseline = controls.submissions
  const stores = createRef<Stores>()
  const person = userEvent.setup()
  const mount = async () => {
    render(<AppProvider port={port} uploadPollMs={10}><Probe stores={stores} />
      <MobileApp surface="ios" storage={localStorage} /></AppProvider>)
    await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
    await openRow(person)
    const view = stores.current
    if (!view) throw new Error('Missing phone stores')
    await waitFor(() => expect(lookup).toHaveBeenCalled(), timeout)
    await waitFor(() => expect(text()).toHaveValue(note), timeout)
    return view
  }
  const untouched = () => {
    expect(submit).not.toHaveBeenCalled()
    expect(queue).not.toHaveBeenCalled()
    expect(edit).not.toHaveBeenCalled()
    expect(discard).not.toHaveBeenCalled()
    expect(end).not.toHaveBeenCalled()
    expect(controls.submissions).toBe(baseline)
    expect(files.kept(session)).toEqual(saved)
    expect(files.ended).toEqual([])
    expect(restore(deviceStore(localStorage)).submissions).toEqual(original)
  }
  const ready = async (view: Stores) => {
    await waitFor(() => expect(view.uploads.ready(session)).toBe(true), timeout)
    await view.drafts.settled()
    if (withFile) await waitFor(() => expect(screen.getByTestId('m-upload')).toHaveTextContent(file.original_file_name), timeout)
    else expect(screen.queryByTestId('m-upload')).toBeNull()
  }
  const release = async (view: Stores) => {
    if (discovery === 'delayed') await act(async () => { unlock(); await wait })
    if (discovery === 'failed') await act(async () => { await view.uploads.reconcile(session) })
  }
  const calls = () => read.mock.calls.map(([params, token, purpose]) => [params.action_id, token, purpose ?? 'ordinary'])
  const pair = (id: string) => {
    const current = controls.standings.tokenOf(session)
    expect(current).toBeTruthy()
    expect(current).not.toBe(opening)
    return [[id, current, 'pairedDraft'], [id, current, 'ordinary']]
  }
  return { controls, person, files, ids, read, submit, edit, queue, mount, ready, release, untouched, calls, pair, saved }
}

it('holds a restored file prompt without either ID and offers separate text', async () => {
  const p = await reopen(0, true)
  await p.ready(await p.mount())
  expect(retry(), 'Interrupted file retry escaped').toBeNull()
  expect(send()).toBeDisabled()
  expect(review()).toBeEnabled()
  expect(p.read).not.toHaveBeenCalled()
  p.untouched()
  await p.person.click(screen.getByRole('button', { name: 'Review earlier prompt' }))
  const dialog = await screen.findByRole('dialog', { name: 'Review earlier prompt' })
  await p.person.click(within(dialog).getByRole('button', { name: 'Write a new message' }))
  const field = await within(dialog).findByRole('textbox', { name: 'New message' })
  const separate = within(dialog).getByRole('button', { name: 'Send new message' })
  await p.person.type(field, note)
  expect(separate).toBeDisabled()
  await p.person.clear(field)
  await p.person.type(field, 'List the columns.')
  expect(separate).toBeEnabled()
  p.untouched()
  await p.person.click(separate)
  await waitFor(() => expect(p.submit).toHaveBeenCalledTimes(1), timeout)
  expect(p.submit.mock.calls[0][0]).toMatchObject({ draft_id: null, text: 'List the columns.' })
  expect(p.queue).not.toHaveBeenCalled()
  expect(p.edit).not.toHaveBeenCalled()
  expect(p.files.kept(session)).toEqual(p.saved)
  expect(p.read).not.toHaveBeenCalled()
}, 15000)

for (const discovery of ['delayed', 'failed'] as const) {
  for (const count of [0, 1]) {
    it('holds a restored ' + (count ? 'known' : 'unidentified') + ' prompt during ' + discovery + ' file discovery', async () => {
      const p = await reopen(count, true, discovery)
      p.controls.readReceiptsAs('unknown')
      const view = await p.mount()
      try {
        expect(view.uploads.ready(session)).toBe(false)
        expect([retry() !== null, p.read.mock.calls.length], 'Unclassified row escaped file discovery').toEqual([false, 0])
        expect(send()).toBeDisabled()
        expect(review()).toBeNull()
        p.untouched()
      } finally {
        await p.release(view)
      }
      await p.ready(view)
      if (count) {
        await waitFor(() => expect(p.calls().slice(0, 2)).toEqual(p.pair(p.ids[0])), timeout)
        await waitFor(() => expect(retry()).toBeEnabled(), timeout)
      } else {
        expect(retry()).toBeNull()
        expect(review()).toBeEnabled()
      }
      p.untouched()
    }, 15000)
  }
}

it('offers separate text when the released file action cannot be read', async () => {
  const p = await reopen(1, true)
  p.controls.failNextReceiptRead(p.ids[0])
  await p.ready(await p.mount())
  await waitFor(() => expect(p.read).toHaveBeenCalled(), timeout)
  expect(p.calls().slice(0, 2), 'Missing paired read before unavailable status').toEqual(p.pair(p.ids[0]))
  await waitFor(() => expect(review()).toBeEnabled(), timeout)
  expect(retry()).toBeNull()
  expect(send()).toBeDisabled()
  p.untouched()
}, 15000)

it('blocks a released file retry when the fresh receipt is unavailable', async () => {
  const p = await reopen(1, true)
  const [id] = p.ids
  p.controls.readReceiptsAs('unknown')
  await p.ready(await p.mount())
  await waitFor(() => expect(retry()).toBeEnabled(), timeout)
  p.untouched()
  p.controls.failNextReceiptRead(id)
  const at = p.read.mock.calls.length
  await p.person.click(screen.getByRole('button', { name: 'I checked; send anyway' }))
  await waitFor(() => expect(p.submit.mock.calls.length > 0 || review() !== null).toBe(true), timeout)
  expect(p.submit.mock.calls.length, 'Unavailable receipt replayed the file').toBe(0)
  expect(p.calls().slice(at)).toEqual(p.pair(id))
  expect(retry()).toBeNull()
  p.untouched()
}, 15000)

it('quotes the rechecked released Submit only on explicit retry', async () => {
  const p = await reopen(1, true)
  const [id] = p.ids
  p.controls.readReceiptsAs('unknown')
  await p.ready(await p.mount())
  await waitFor(() => expect(retry()).toBeEnabled(), timeout)
  expect(p.calls().slice(0, 2), 'File receipt skipped the proof read').toEqual(p.pair(id))
  p.untouched()
  const at = p.read.mock.calls.length
  await p.person.click(screen.getByRole('button', { name: 'I checked; send anyway' }))
  await waitFor(() => expect(p.submit).toHaveBeenCalledTimes(1), timeout)
  expect(p.calls().slice(at, at + 2)).toEqual(p.pair(id))
  expect(p.submit.mock.calls[0][0]).toMatchObject({ draft_id: p.saved.draftId, text: null })
  expect(p.submit.mock.calls[0][2]).toEqual({ action_id: id, revision: '1' })
  expect(p.queue).not.toHaveBeenCalled()
}, 15000)

it('uses the paired proof path for both released actions on the same file draft', async () => {
  const p = await reopen(2, true)
  p.controls.readReceiptsAs('unknown', 'unknown')
  await p.ready(await p.mount())
  await waitFor(() => expect(p.controls.readActions).toHaveLength(2), timeout)
  for (const id of p.ids) {
    expect(p.calls().filter(call => call[0] === id), 'Secondary action skipped the proof read').toEqual(p.pair(id))
  }
  p.untouched()
}, 15000)

it('withholds the old file action from a restricted opening', async () => {
  const p = await reopen(1, true, 'ready', true)
  await p.ready(await p.mount())
  expect(p.calls(), 'Restricted opening read the old action').toEqual([])
  expect(retry()).toBeNull()
  expect(review()).toBeNull()
  p.untouched()
}, 15000)

for (const count of [0, 1]) {
  it('retains ordinary text recovery ' + (count ? 'with an action' : 'without an action'), async () => {
    const p = await reopen(count, false)
    p.controls.readReceiptsAs('unknown')
    await p.ready(await p.mount())
    await waitFor(() => expect(retry()).toBeEnabled(), timeout)
    expect(review()).toBeNull()
    if (count) {
      await waitFor(() => expect(p.read).toHaveBeenCalled(), timeout)
      expect(p.calls()).toEqual([p.pair(p.ids[0])[1]])
    } else expect(p.calls()).toEqual([])
    p.untouched()
    await p.person.click(screen.getByRole('button', { name: 'I checked; send anyway' }))
    await waitFor(() => expect(p.submit).toHaveBeenCalledTimes(1), timeout)
    expect(p.submit.mock.calls[0][0]).toMatchObject({ draft_id: null, text: note })
    expect(p.submit.mock.calls[0][2]).toEqual(count ? { action_id: p.ids[0], revision: '1' } : undefined)
    expect(p.queue).not.toHaveBeenCalled()
  }, 15000)
}

it('keeps an interrupted file note while another Queue in the same session is pending', async () => {
  const p = await reopen(0, true)
  const { controls, person } = p
  controls.records.withoutCapability(session, 'agent.prompt')
  controls.records.setCapability(session, 'agent.prompt.queue', 'qualified_available')
  const rows = () => restore(deviceStore(localStorage)).submissions
  const [original] = rows()
  const write = async () => {
    await person.click(await screen.findByRole('button', { name: 'Review earlier prompt' }))
    const sheet = within(await screen.findByRole('dialog', { name: 'Review earlier prompt' }))
    expect(sheet.getByText('Your note and files stay on this draft.')).toBeVisible()
    await person.click(sheet.getByRole('button', { name: 'Write a new message' }))
    const field = await sheet.findByRole('textbox', { name: 'New message' })
    expect(sheet.queryByRole('button', { name: 'Send new message' })).toBeNull()
    return { sheet, field, queue: sheet.getByRole('button', { name: 'Queue new message' }) }
  }

  // The first message predates file labels and has no native marker or action ID.
  await p.ready(await p.mount())
  expect(retry()).toBeNull()
  const first = await write()
  const queued = 'Count the columns.'
  await person.type(first.field, queued)
  p.untouched()
  controls.holdSendsAsReceived()
  controls.readReceiptsAs('unknown')
  await person.click(first.queue)
  await waitFor(() => expect(rows()[1]?.actionId).toEqual(expect.any(String)), timeout)
  const id = rows()[1].actionId
  if (!id) throw new Error('Missing Queue action')
  await waitFor(() => expect(controls.readActions).toContain(id), timeout)
  cleanup()
  const saved = rows()
  expect(saved).toHaveLength(2)
  expect(saved[0]).toEqual(original)
  expect(saved[1]).toMatchObject({
    actionId: id, state: 'unknown', text: queued, shown: { files: false, queued: true }
  })
  const unchanged = () => {
    expect(p.queue).toHaveBeenCalledTimes(1)
    expect(controls.queuedParams).toMatchObject([{ draft_id: null, text: queued }])
    expect(p.submit).not.toHaveBeenCalled()
    expect(p.edit).not.toHaveBeenCalled()
    expect(controls.submissions).toBe(1)
    expect(controls.drafts.all().map(d => d.text)).toEqual([note])
    expect(p.files.kept(session)).toEqual(p.saved)
    expect(p.files.ended).toEqual([])
    expect(rows()).toEqual(saved)
    expect(p.read.mock.calls.every(([params, , purpose]) =>
      params.action_id === id && purpose !== 'pairedDraft')).toBe(true)
  }
  const wake = async (state: 'accepted' | 'dispatching' | 'unknown') => {
    const before = controls.readActions.length
    controls.readReceiptsAs(state)
    await act(async () => { document.dispatchEvent(new Event('visibilitychange')) })
    await waitFor(() => expect(controls.readActions.length).toBeGreaterThan(before), timeout)
  }
  const processing = 'The host is still processing the earlier prompt.'
  controls.readReceiptsAs('accepted')
  await p.ready(await p.mount())
  expect(await screen.findByText(processing)).toBeInTheDocument()
  expect(review()).toBeNull()
  expect(retry()).toBeNull()
  unchanged()

  await wake('unknown')
  const { field, queue, sheet } = await write()
  await person.type(field, queued)
  expect(queue).toBeDisabled()
  await person.clear(field)
  await person.type(field, 'Show the headers.')
  expect(queue).toBeEnabled()
  const touch = { button: 0, pointerId: 15, pointerType: 'touch', isPrimary: true, clientX: 0, clientY: 0 }
  fireEvent.pointerDown(queue, touch)
  await wake('dispatching')
  fireEvent.pointerUp(queue, touch)
  fireEvent.click(queue, { detail: 1 })
  expect(queue).toBeDisabled()
  expect(sheet.getByRole('status')).toHaveTextContent(processing)
  expect(field).toHaveFocus()
  await person.type(field, ' Include dates.')
  await wake('unknown')
  expect(queue).toBeDisabled()
  await person.click(await sheet.findByRole('button', { name: 'Review result' }))
  await waitFor(() => expect(queue).toBeEnabled(), timeout)
  unchanged()

  fireEvent.pointerDown(queue, touch)
  controls.records.restartAgent(session)
  await wake('unknown')
  await waitFor(() => expect(sheet.getByRole('status')).toHaveTextContent('This session changed.'), timeout)
  fireEvent.pointerUp(queue, touch)
  fireEvent.click(queue, { detail: 1 })
  fireEvent.click(queue, { detail: 0 })
  expect(queue).toBeDisabled()
  expect(field).toHaveFocus()
  expect(field).toHaveValue('Show the headers. Include dates.')
  unchanged()
}, 30000)
