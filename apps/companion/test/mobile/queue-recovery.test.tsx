import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, expect, it, vi } from 'vitest'
import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { MobileApp } from '../../src/mobile/MobileApp'
import { restore } from '../../src/mobile/model/lifecycle'
import { deviceStore, SUBMISSIONS_KEY } from '../../src/mobile/model/store'
import { openRow } from './open-row'

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const FIRST = 'Check this report.'
const NEXT = 'Compare the totals.'
const rows = () => restore(deviceStore(localStorage)).submissions

afterEach(() => {
  cleanup()
  vi.restoreAllMocks()
  localStorage.removeItem(SUBMISSIONS_KEY)
  localStorage.removeItem('kr.mobile.run')
})

async function restart(surface: 'ios' | 'android', file: boolean, mode?: 'no upload' | 'marker only') {
  const { controls, port } = fakeHost()
  controls.records.withoutCapability(SESSION, 'agent.prompt')
  controls.records.setCapability(SESSION, 'agent.prompt.queue', 'qualified_available')
  controls.reachAsPhone({ rights: mode === 'no upload' ? ['session.view', 'agent.prompt']
    : ['session.view', 'agent.prompt', 'files.upload'] })
  const queue = vi.spyOn(port, 'composerQueue')
  const send = vi.spyOn(port, 'composerSubmit')
  if (file) controls.pairedUploads.keep(SESSION, {
    transfer_id: '8a7b6c50-22bb-4c3d-8e4f-000000000801', environment_id: '3f1a2c40-11aa-4b2c-9d3e-000000000001',
    original_file_name: 'report.pdf', byte_len: '1024', content_digest: 'a'.repeat(43), session_id: SESSION,
    declared_media_type: 'application/pdf', presented_as_image: false, preview: null,
    published_at_ms: '1', expires_at_ms: '4102444800000', submitted: false
  })
  const mount = async () => {
    const person = userEvent.setup()
    render(<AppProvider port={port} uploadPollMs={10}><MobileApp surface={surface} storage={localStorage} /></AppProvider>)
    await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
    await openRow(person)
    if (file) await waitFor(() => expect(screen.getByTestId('m-upload')).toHaveTextContent('report.pdf'))
    return person
  }
  const first = await mount()
  if (file) await waitFor(() => expect(screen.getByTestId('upload-line')).toHaveTextContent('Added to this draft'))
  await first.type(screen.getByRole('textbox', { name: 'Message this session' }), FIRST)
  await first.click(await screen.findByRole('button', { name: 'More ways to send' }))
  const action = await screen.findByRole('button', { name: 'Queue' })
  await waitFor(() => expect(action).toBeEnabled())
  // A file Queue reached the host but its reply never reached this WebView.
  const reply = file ? controls.holdMutation() : null
  if (file) controls.leaveNextSendUnconfirmed()
  else {
    controls.holdSendsAsReceived()
    controls.readReceiptsAs('unknown')
  }
  await first.click(action)
  await waitFor(() => expect(controls.submissions).toBe(1))
  if (reply) expect(reply.count).toBe(1)
  else await waitFor(() => expect(controls.readActions.length).toBeGreaterThan(0))
  await waitFor(() => expect(rows()).toMatchObject([{ text: FIRST, state: 'unknown', shown: { files: file, queued: true } }]))
  const [original] = rows()
  const marker = controls.pairedUploads.kept(SESSION)
  const actionId = file ? marker.submittedActionId : original.actionId
  if (!actionId) throw new Error('Missing Queue action')
  if (file) expect(original.actionId).toBeNull()
  cleanup()
  if (mode === 'marker only') localStorage.removeItem(SUBMISSIONS_KEY)
  const reads = controls.readActions.length
  const person = await mount()
  await waitFor(() => expect(controls.readActions.slice(reads)).toContain(actionId))
  expect(screen.queryByTestId('composer-send-anyway')?.hasAttribute('disabled') ?? true).toBe(true)
  const review = await screen.findByRole('button', { name: 'Review earlier prompt' })
  await person.click(review)
  const dialog = await screen.findByRole('dialog', { name: 'Review earlier prompt' })
  await person.click(within(dialog).getByRole('button', { name: 'Write a new message' }))
  const editor = await within(dialog).findByRole('textbox', { name: 'New message' })
  const submit = within(dialog).getByRole('button', { name: 'Queue new message' })
  expect(within(dialog).queryByRole('button', { name: 'Send new message' })).toBeNull()
  return { controls, person, editor, submit, dialog, queue, send, original, marker, port }
}

for (const surface of ['ios', 'android'] as const) {
  for (const file of [false, true]) {
    it(surface + ' queues distinct text after an unconfirmed ' + (file ? 'file' : 'inline') + ' Queue', async () => {
      const { controls, person, editor, submit, dialog, queue, send, original, marker } = await restart(surface, file)
      await person.type(editor, ' ' + FIRST + ' ')
      expect(submit).toBeDisabled()
      await person.clear(editor)
      await person.type(editor, NEXT)
      expect(submit).toBeEnabled()
      expect(controls.submissions).toBe(1)
      controls.holdSendsAsReceived()
      // The older file receipt is checked again before the new Queue.
      if (file) controls.readReceiptsAs('unknown')
      controls.readReceiptsAs('unknown')
      // Keep the old reply in the stopped WebView. Only release the new one.
      const fresh = controls.holdMutation()
      fireEvent.click(submit, { detail: 0 })
      fireEvent.click(submit, { detail: 0 })
      await waitFor(() => expect(fresh.count).toBe(1))
      await act(async () => { fresh.release() })
      await waitFor(() => expect(dialog).not.toBeInTheDocument())
      await waitFor(() => expect(rows()[1]?.actionId).toEqual(expect.any(String)))
      expect(rows()).toMatchObject([original, { text: NEXT, state: 'unknown', shown: { files: false, queued: true } }])
      expect(rows()[1].pairedDraft).toBeUndefined()
      expect(rows()[1].storedDraftId).toBeUndefined()
      expect(queue).toHaveBeenCalledTimes(2)
      expect(send).not.toHaveBeenCalled()
      expect(controls.queuedParams).toMatchObject([
        { text: file ? null : FIRST, draft_id: file ? marker.draftId : null }, { text: NEXT, draft_id: null }
      ])
      expect(controls.submissions).toBe(2)
      expect(controls.pairedUploads.kept(SESSION)).toEqual(marker)
      expect(controls.pairedUploads.ended).toEqual([])
    }, 30000)
  }
}

for (const change of ['agent', 'method', 'rights', 'result'] as const) {
  it('cancels the Queue press when the ' + change + ' changes', async () => {
    const { controls, person, editor, submit, queue, send, original, dialog } = await restart('android', false)
    await person.type(editor, NEXT)
    expect(submit).toBeEnabled()
    const touch = { button: 0, pointerId: 9, pointerType: 'touch', isPrimary: true, clientX: 0, clientY: 0 }
    fireEvent.pointerDown(submit, touch)
    await act(async () => {
      if (change === 'agent') controls.records.restartAgent(SESSION)
      if (change === 'method') {
        controls.records.withoutCapability(SESSION, 'agent.prompt.queue')
        controls.records.setCapability(SESSION, 'agent.prompt', 'qualified_available')
      }
      if (change === 'rights') controls.setRights(['session.view', 'files.upload'])
      if (change === 'result') controls.readReceiptsAs('accepted')
      document.dispatchEvent(new Event('visibilitychange'))
    })
    await waitFor(() => expect(submit).toBeDisabled(), { timeout: 4000 })
    fireEvent.pointerUp(submit, touch)
    fireEvent.click(submit, { detail: 1 })
    fireEvent.click(submit, { detail: 0 })
    expect(editor).toHaveFocus()
    expect(editor).toHaveValue(NEXT)
    expect(submit).toHaveTextContent('Queue new message')
    expect(within(dialog).queryByRole('button', { name: 'Send new message' })).toBeNull()
    expect(within(dialog).queryByRole('button', { name: 'Review result' })).toBeNull()
    expect(within(dialog).getByRole('status')).toHaveTextContent(change === 'result'
      ? 'The host is still processing the earlier prompt.' : 'This session changed.')
    expect(rows()).toEqual([original])
    expect(controls.submissions).toBe(1)
    expect(queue).toHaveBeenCalledTimes(1)
    expect(send).not.toHaveBeenCalled()
  }, 30000)
}

it('rechecks the Queue route after the explicit file receipt read', async () => {
  const { controls, port, person, editor, submit, queue, send, original } = await restart('ios', true)
  await person.type(editor, NEXT)
  let release = () => {}
  const held = new Promise<void>(resolve => { release = resolve })
  const lookup = port.actionRead.bind(port)
  const read = vi.spyOn(port, 'actionRead').mockImplementationOnce(async (...args) => {
    const result = await lookup(...args)
    await held
    return result
  })
  fireEvent.click(submit, { detail: 0 })
  await waitFor(() => expect(read).toHaveBeenCalled())
  await act(async () => {
    controls.records.withoutCapability(SESSION, 'agent.prompt.queue')
    controls.records.setCapability(SESSION, 'agent.prompt', 'qualified_available')
    document.dispatchEvent(new Event('visibilitychange'))
  })
  await waitFor(() => expect(submit).toBeDisabled(), { timeout: 4000 })
  await act(async () => { release(); await held })
  expect(editor).toHaveFocus()
  expect(editor).toHaveValue(NEXT)
  expect(rows()).toEqual([original])
  expect(controls.submissions).toBe(1)
  expect(queue).toHaveBeenCalledTimes(1)
  expect(send).not.toHaveBeenCalled()
}, 30000)

for (const mode of ['no upload', 'marker only'] as const) {
  it('queues separate text with ' + mode, async () => {
    const file = mode === 'marker only'
    const { controls, person, editor, submit, queue, send, marker, original } = await restart('android', file, mode)
    expect(rows()).toEqual(file ? [] : [original])
    await person.type(editor, FIRST)
    expect(submit).toBeDisabled()
    await person.clear(editor)
    await person.type(editor, NEXT)
    expect(submit).toBeEnabled()
    const fresh = controls.holdMutation()
    await person.click(submit)
    await waitFor(() => expect(fresh.count).toBe(1))
    expect(queue).toHaveBeenCalledTimes(2)
    expect(send).not.toHaveBeenCalled()
    expect(controls.queuedParams[1]).toMatchObject({ text: NEXT, draft_id: null })
    expect(controls.submissions).toBe(2)
    expect(controls.pairedUploads.kept(SESSION)).toEqual(marker)
    expect(controls.pairedUploads.ended).toEqual([])
    expect(controls.pairedUploads.texts).toEqual(file ? [{ sessionId: SESSION, text: FIRST }] : [])
  }, 30000)
}

it('withdraws text Queue when only session.view remains', async () => {
  const { controls, person, editor, submit, queue, send, original, dialog } = await restart('ios', false, 'no upload')
  await person.type(editor, NEXT)
  expect(submit).toBeEnabled()
  await act(async () => {
    controls.setRights(['session.view'])
    document.dispatchEvent(new Event('visibilitychange'))
  })
  await waitFor(() => expect(submit).toBeDisabled(), { timeout: 4000 })
  fireEvent.click(submit, { detail: 0 })
  expect(editor).toHaveValue(NEXT)
  expect(within(dialog).getByRole('status')).toHaveTextContent('This session changed.')
  await person.clear(editor)
  await person.click(within(dialog).getByRole('button', { name: 'Back to draft' }))
  await waitFor(() => expect(dialog).not.toBeInTheDocument())
  expect(screen.queryByRole('button', { name: 'Review earlier prompt' })).toBeNull()
  expect(rows()).toEqual([original])
  expect(queue).toHaveBeenCalledTimes(1)
  expect(send).not.toHaveBeenCalled()
  expect(controls.submissions).toBe(1)
}, 30000)
