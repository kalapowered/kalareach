import { act, cleanup, render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, expect, it, vi } from 'vitest'
import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { MobileApp } from '../../src/mobile/MobileApp'
import { deviceStore, SUBMISSIONS_KEY, writeRecord } from '../../src/mobile/model/store'
import { restore } from '../../src/mobile/model/lifecycle'
import { openRow } from './open-row'

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const NOTE = 'Check this report.'
const UNCONFIRMED = 'The earlier prompt is unconfirmed. Sending again could run it twice.'
const PENDING = 'The host is still processing the earlier prompt.'

afterEach(() => {
  cleanup()
  localStorage.removeItem(SUBMISSIONS_KEY)
  localStorage.removeItem('kr.mobile.run')
})

const field = () => screen.getByRole('textbox', { name: 'Message this session' })
const send = () => screen.getByRole('button', { name: 'Send' })
const retry = () => screen.queryByTestId('composer-send-anyway')
const again = () => screen.getByRole('button', { name: 'Check again' })

async function restart(storage: Storage | null = null) {
  const { controls, port } = fakeHost()
  controls.reachAsPhone({ rights: ['session.view', 'agent.prompt', 'files.upload'] })
  const person = userEvent.setup()
  const mount = async () => {
    render(<AppProvider port={port} uploadPollMs={10}><MobileApp surface="ios" storage={storage} /></AppProvider>)
    await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
    await openRow(person)
  }
  controls.pairedUploads.keep(SESSION, {
    transfer_id: '8a7b6c50-22bb-4c3d-8e4f-000000000801', environment_id: '3f1a2c40-11aa-4b2c-9d3e-000000000001',
    original_file_name: 'report.pdf', byte_len: '1024', content_digest: 'a'.repeat(43), session_id: SESSION,
    declared_media_type: 'application/pdf', presented_as_image: false, preview: null,
    published_at_ms: '1', expires_at_ms: '4102444800000', submitted: false
  })
  controls.leaveNextSendUnconfirmed()
  const submit = vi.spyOn(port, 'composerSubmit')
  const original = port.actionRead.bind(port)
  const read = vi.spyOn(port, 'actionRead')
  await mount()
  await waitFor(() => expect(screen.queryByTestId('upload-line')?.textContent).toBe('Added to this draft'), { timeout: 1800 })
  await person.type(field(), NOTE)
  await person.click(send())
  await waitFor(() => expect(read).toHaveBeenCalledTimes(1))
  const id = controls.pairedUploads.kept(SESSION).submittedActionId
  if (!id) throw new Error('Expected an action ID')
  await waitFor(() => expect(controls.drafts.all().map(d => d.text)).toContain(NOTE), { timeout: 1800 })
  cleanup()
  return { controls, original, person, mount, id, read, submit }
}

for (const state of ['failed', 'received', 'accepted', 'dispatching', 'unknown'] as const) {
  it(`keeps a restored prompt visible after a read returns ${state} until a later check`, async () => {
    const { controls, person, mount, read, id } = await restart()
    if (state === 'failed') read.mockRejectedValueOnce(new Error('Unavailable'))
    else controls.readReceiptsAs(state)
    await mount()
    await waitFor(() => expect(read).toHaveBeenCalledTimes(2))
    expect(read.mock.calls.at(-1)?.[0]).toEqual({ session_id: SESSION, action_id: id })
    const alert = screen.queryByText(state === 'unknown' || state === 'failed' ? UNCONFIRMED : PENDING)
    expect({ visible: !!alert, disabled: send().hasAttribute('disabled') }).toEqual({ visible: true, disabled: true })
    expect(alert).toHaveAttribute('role', 'status')
    expect(send()).toBeDisabled()
    expect(Boolean(retry())).toBe(state === 'unknown')
    await person.type(field(), ' More')
    expect(field()).toHaveValue(NOTE + ' More')
    controls.readReceiptsAs('applied')
    await person.click(again())
    await waitFor(() => expect(screen.queryByTestId('m-upload')).toBeNull())
    expect(alert).not.toBeInTheDocument()
    expect(field()).toHaveValue(NOTE + ' More')
    expect(controls.submissions).toBe(1)
    expect(controls.pairedUploads.ended).toEqual([])
  }, 20000)
}

it('quotes the recovered unknown prompt only after an explicit later press', async () => {
  const { controls, person, mount, submit, read, id } = await restart()
  await mount()
  await waitFor(() => expect(read).toHaveBeenCalledTimes(2), { timeout: 1800 })
  expect(Boolean(screen.queryByText(UNCONFIRMED))).toBe(true)
  expect(send()).toBeDisabled()
  controls.leaveNextSendUnconfirmed()
  await person.click(await screen.findByTestId('composer-send-anyway'))
  await waitFor(() => expect(submit).toHaveBeenCalledTimes(2))
  expect(submit.mock.calls[1]?.[2]).toEqual({ action_id: id, revision: '1' })
  const newer = controls.pairedUploads.kept(SESSION).submittedActionId
  expect(newer).toBeTruthy()
  expect(newer).not.toBe(id)
  expect(controls.submissions).toBe(2)
}, 20000)

it('does not send a restored prompt after a read returns another action', async () => {
  const { controls, person, mount, read, original, id } = await restart()
  await mount()
  await waitFor(() => expect(read).toHaveBeenCalledTimes(2), { timeout: 1800 })
  expect(Boolean(screen.queryByText(UNCONFIRMED))).toBe(true)
  read.mockImplementationOnce(async (...args) => {
    const reply = await original(...args)
    return { ...reply, receipt: { ...reply.receipt, action_id: '8a7b6c50-22bb-4c3d-8e4f-000000000999' } }
  })
  await person.click(await screen.findByTestId('composer-send-anyway'))
  await waitFor(() => expect(read).toHaveBeenCalledTimes(3), { timeout: 1800 })
  expect(controls.submissions).toBe(1)
  expect(controls.pairedUploads.kept(SESSION).submittedActionId).toBe(id)
  expect(send()).toBeDisabled()
  expect(field()).toHaveValue(NOTE)
  controls.readReceiptsAs('applied')
  act(() => { document.dispatchEvent(new Event('visibilitychange')) })
  await waitFor(() => expect(screen.queryByTestId('m-upload')).toBeNull())
  expect(controls.submissions).toBe(1)
}, 20000)

for (const shape of ['older', 'wrong identity', 'duplicates', 'unbounded revision', 'unbounded list', 'invalid draft'] as const) {
  it(`keeps the unresolved submission but ignores a projection with ${shape}`, () => {
    const store = deviceStore(null)
    const noteId = '00000000-0000-4000-8000-000000000100'
    const item = {
      draftId: SESSION, noteId, revision: '3', transferIds: [noteId]
    }
    const pairedDraft = shape === 'older' ? undefined : shape === 'wrong identity' ? { ...item, noteId: SESSION } :
      shape === 'duplicates' ? { ...item, transferIds: [noteId, noteId] } :
      shape === 'unbounded revision' ? { ...item, revision: '18446744073709551616' } :
      shape === 'unbounded list' ? { ...item, transferIds: Array<string>(4097).fill(noteId) } :
        { ...item, draftId: 'invalid' }
    const row = {
      localId: 'recovered', state: 'sent', actionId: noteId, storedDraftId: noteId,
      text: NOTE, shown: { files: true }, pairedDraft,
      sentTo: { applicationInstanceId: '8a7b6c50-22bb-4c3d-8e4f-000000000301', agentBindingRevision: '1' }
    }
    writeRecord(store, SUBMISSIONS_KEY, [row])
    const submissions = restore(store).submissions
    expect(submissions).toHaveLength(1)
    expect(submissions[0]?.pairedDraft).toBeUndefined()
    expect(submissions[0]?.text).toBe(NOTE)
  })
}

it('requires review after an upgrade when the old submission lacked the binding list', async () => {
  const { controls, mount, read, id } = await restart(localStorage)
  const store = deviceStore(localStorage)
  const original = restore(store).submissions[0]
  if (!original?.pairedDraft) throw new Error('No proof for the initial send')
  expect(original.actionId).toBe(id)
  expect(original.pairedDraft.noteId).toBe(original.storedDraftId)
  writeRecord(store, SUBMISSIONS_KEY, [{ ...original, pairedDraft: undefined }])
  const host = controls.pairedUploads
  host.keep(SESSION, {
    transfer_id: '8a7b6c50-22bb-4c3d-8e4f-000000000802', environment_id: '3f1a2c40-11aa-4b2c-9d3e-000000000001',
    original_file_name: 'next.pdf', byte_len: '2048', content_digest: 'b'.repeat(43), session_id: SESSION,
    declared_media_type: 'application/pdf', presented_as_image: false, preview: null,
    published_at_ms: '1', expires_at_ms: '4102444800000', submitted: false
  })
  host.setText(SESSION, NOTE)
  controls.readReceiptsAs('applied')
  await mount()
  await waitFor(() => expect(read).toHaveBeenCalledTimes(2), { timeout: 3000 })
  await waitFor(() => expect(screen.queryAllByTestId('m-upload')).toHaveLength(2), { timeout: 3000 })
  expect(field()).toHaveValue(NOTE)
  expect(send()).toBeDisabled()
  expect(screen.getByRole('button', { name: 'Check draft files' })).toBeEnabled()
  expect(controls.submissions).toBe(1)
  expect(host.ended).toEqual([])
}, 20000)

for (const state of ['received', 'accepted', 'dispatching', 'failed', 'unknown'] as const) {
  it(`holds a tracked prompt after restart when its receipt is ${state}`, async () => {
    const { controls, person, mount, read, id } = await restart(localStorage)
    expect(restore(deviceStore(localStorage)).submissions.map(row => row.actionId)).toEqual([id])
    if (state === 'failed') read.mockRejectedValueOnce(new Error('No current receipt'))
    else controls.readReceiptsAs(state)
    await mount()
    await waitFor(() => expect(read).toHaveBeenCalledTimes(2), { timeout: 2000 })
    expect(read.mock.calls[1]?.[0]).toEqual({ session_id: SESSION, action_id: id })
    const warning = state === 'failed' || state === 'unknown' ? UNCONFIRMED : PENDING
    await waitFor(() => expect({
      visible: !!screen.queryByText(warning), blocked: send().hasAttribute('disabled'), override: !!retry()
    }).toEqual({ visible: true, blocked: true, override: state === 'unknown' }), { timeout: 1200 })
    expect(screen.getByText(warning)).toHaveAttribute('role', 'status')
    expect(field()).toHaveValue(NOTE)
    await person.type(field(), ' More')
    controls.readReceiptsAs('applied')
    await person.click(again())
    await waitFor(() => expect(screen.queryByTestId('m-upload')).toBeNull(), { timeout: 3500 })
    expect(field()).toHaveValue(NOTE + ' More')
    expect(controls.submissions).toBe(1)
    expect(controls.pairedUploads.ended).toEqual([])
  }, 20000)
}

for (const result of ['failed', 'accepted', 'applied', 'unknown'] as const) {
  it(`checks the tracked receipt again before a later press when the host reports ${result}`, async () => {
    const { controls, mount, read, person, submit, id } = await restart(localStorage)
    await mount()
    await waitFor(() => expect(read).toHaveBeenCalledTimes(2), { timeout: 2000 })
    const release = await screen.findByTestId('composer-send-anyway', {}, { timeout: 2000 })
    if (result === 'failed') read.mockRejectedValueOnce(new Error('No fresh read'))
    else controls.readReceiptsAs(result)
    if (result === 'unknown') controls.leaveNextSendUnconfirmed()
    await person.click(release)
    await waitFor(() => expect(read.mock.calls.length).toBeGreaterThanOrEqual(3), { timeout: 2000 })
    expect(read.mock.calls[2]?.[0]).toEqual({ session_id: SESSION, action_id: id })
    if (result === 'unknown') {
      await waitFor(() => expect(submit).toHaveBeenCalledTimes(2), { timeout: 2000 })
      expect(submit.mock.calls[1]?.[2]).toEqual({ action_id: id, revision: '1' })
      const later = controls.pairedUploads.kept(SESSION).submittedActionId
      expect(later).toBeTruthy()
      expect(later).not.toBe(id)
    } else {
      if (result === 'applied') await waitFor(() => expect(field()).toHaveValue(''), { timeout: 3000 })
      else {
        expect(field()).toHaveValue(NOTE)
        expect(send()).toBeDisabled()
        expect(retry()).toBeNull()
      }
      expect(controls.pairedUploads.texts).toHaveLength(1)
      expect(controls.submissions).toBe(1)
    }
    expect(controls.pairedUploads.ended).toEqual([])
  }, 20000)
}
