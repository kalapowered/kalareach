import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, expect, it, vi } from 'vitest'
import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { MobileApp } from '../../src/mobile/MobileApp'
import { SUBMISSIONS_KEY } from '../../src/mobile/model/store'
import { openRow } from './open-row'

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const NOTE = 'Check this report.'
const NEW = 'A different request'

afterEach(() => {
  cleanup()
  vi.restoreAllMocks()
  localStorage.removeItem(SUBMISSIONS_KEY)
  localStorage.removeItem('kr.mobile.run')
})

async function writing() {
  const { controls, port } = fakeHost()
  controls.reachAsPhone({ rights: ['session.view', 'agent.prompt', 'files.upload'] })
  controls.pairedUploads.keep(SESSION, {
    transfer_id: '8a7b6c50-22bb-4c3d-8e4f-000000000801', environment_id: '3f1a2c40-11aa-4b2c-9d3e-000000000001',
    original_file_name: 'report.pdf', byte_len: '1024', content_digest: 'a'.repeat(43), session_id: SESSION,
    declared_media_type: 'application/pdf', presented_as_image: false, preview: null,
    published_at_ms: '1', expires_at_ms: '4102444800000', submitted: false
  })
  const person = userEvent.setup()
  const mount = async () => {
    render(<AppProvider port={port} uploadPollMs={10}><MobileApp surface="ios" storage={localStorage} /></AppProvider>)
    await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
    await openRow(person)
  }
  const original = port.actionRead.bind(port)
  const read = vi.spyOn(port, 'actionRead')
  const send = vi.spyOn(port, 'composerSubmit')
  controls.leaveNextSendUnconfirmed()
  await mount()
  await waitFor(() => expect(screen.getByTestId('upload-line')).toHaveTextContent('Added to this draft'))
  await person.type(screen.getByRole('textbox', { name: 'Message this session' }), NOTE)
  await person.click(screen.getByRole('button', { name: 'Send' }))
  await waitFor(() => expect(read).toHaveBeenCalledTimes(1))
  const id = controls.pairedUploads.kept(SESSION).submittedActionId
  if (!id) throw new Error('Missing paired prompt')
  await waitFor(() => expect(controls.drafts.all().map(d => d.text)).toEqual([NOTE]))
  cleanup()
  read.mockRejectedValueOnce(new Error('Receipt unavailable'))
  await mount()
  await person.click(await screen.findByRole('button', { name: 'Review earlier prompt' }))
  const dialog = await screen.findByRole('dialog', { name: 'Review earlier prompt' })
  await person.click(within(dialog).getByRole('button', { name: 'Write a new message' }))
  const field = await within(dialog).findByRole('textbox', { name: 'New message' })
  const submit = within(dialog).getByRole('button', { name: 'Send new message' })
  await person.type(field, NEW)
  expect(field).toHaveFocus()
  expect(submit).toBeEnabled()
  expect(read).toHaveBeenCalledTimes(2)
  const wake = async () => {
    const calls = read.mock.calls.length
    await act(async () => { document.dispatchEvent(new Event('visibilitychange')) })
    await waitFor(() => expect(read.mock.calls.length).toBeGreaterThan(calls))
    expect(read.mock.calls.at(-1)?.[0]).toEqual({ session_id: SESSION, action_id: id })
  }
  const kept = (value: string) => {
    expect(send).toHaveBeenCalledTimes(1)
    expect(controls.submissions).toBe(1)
    expect(controls.queuedParams).toEqual([])
    expect(controls.pairedUploads.ended).toEqual([])
    expect(dialog).toHaveAttribute('data-open', 'true')
    expect(field).toHaveFocus()
    expect(field).toHaveValue(value)
  }
  return { controls, person, read, original, send, field, submit, dialog, wake, kept }
}

for (const state of ['accepted', 'applied', 'refused', 'unknown'] as const) {
  it(`keeps a new message when a background check returns ${state}`, async () => {
    const { controls, person, field, submit, dialog, wake, kept } = await writing()
    controls.readReceiptsAs(state)
    await wake()
    kept(NEW)
    expect(submit).toBeDisabled()
    await person.type(field, ' here')
    kept(NEW + ' here')
    expect(submit).toBeDisabled()
    const outcome = state === 'accepted' ? 'The host is still processing the earlier prompt.'
      : state === 'applied' ? 'The host applied the earlier prompt.'
      : state === 'refused' ? 'The host refused the earlier prompt.'
      : 'The earlier prompt is unconfirmed. Sending again could run it twice.'
    expect(await within(dialog).findByText(outcome)).toBeVisible()
    if (state === 'applied' || state === 'refused') {
      expect(within(dialog).queryByText(/The earlier prompt may still run/)).toBeNull()
      expect(within(dialog).queryByText('Your note and files stay on this draft.')).toBeNull()
    }
    if (state === 'accepted') {
      expect(within(dialog).queryByRole('button', { name: 'Review result' })).toBeNull()
    } else {
      const review = await within(dialog).findByRole('button', { name: 'Review result' })
      await person.click(review)
      await waitFor(() => expect(submit).toBeEnabled())
      expect(field).toHaveValue(NEW + ' here')
      expect(controls.submissions).toBe(1)
    }
  }, 20000)
}

it('keeps a new edit made while a background check is pending', async () => {
  const { controls, person, field, submit, read, original, wake, kept } = await writing()
  let finish = () => {}
  const paused = new Promise<void>(resolve => { finish = resolve })
  read.mockImplementationOnce(async (...args) => {
    await paused
    return await original(...args)
  })
  controls.readReceiptsAs('accepted')
  await wake()
  await person.type(field, ' revised')
  await act(async () => { finish(); await paused })
  kept(NEW + ' revised')
  expect(submit).toBeDisabled()
}, 20000)

it('requires a new press if the explicit check changes from unavailable to unknown', async () => {
  const { controls, person, field, submit, dialog, send } = await writing()
  controls.readReceiptsAs('unknown')
  await person.click(submit)
  const review = await within(dialog).findByRole('button', { name: 'Review result' })
  expect(field).toHaveValue(NEW)
  expect(submit).toBeDisabled()
  expect(send).toHaveBeenCalledTimes(1)
  await person.click(review)
  await waitFor(() => expect(submit).toBeEnabled())
  expect(send).toHaveBeenCalledTimes(1)
  controls.readReceiptsAs('unknown')
  await person.click(submit)
  await waitFor(() => expect(send).toHaveBeenCalledTimes(2))
  expect(send.mock.calls[1][0]).toMatchObject({ draft_id: null, text: NEW })
  expect(send.mock.calls[1][2]).toMatchObject({ action_id: controls.readActions[0], revision: '1' })
}, 20000)

it('cancels a press already down when the result changes', async () => {
  const { controls, submit, wake, field, send } = await writing()
  const finger = { button: 0, pointerId: 17, pointerType: 'touch', isPrimary: true, clientX: 0, clientY: 0 }
  fireEvent.pointerDown(submit, finger)
  controls.readReceiptsAs('unknown')
  await wake()
  fireEvent.pointerUp(submit, finger)
  fireEvent.click(submit, { detail: 1 })
  expect(send).toHaveBeenCalledTimes(1)
  expect(field).toHaveValue(NEW)
  expect(submit).toBeDisabled()
}, 20000)

it('does not interrupt an edit on a repeated unavailable lookup', async () => {
  const { read, wake, kept, submit } = await writing()
  read.mockRejectedValueOnce(new Error('Still unavailable'))
  await wake()
  kept(NEW)
  expect(submit).toBeEnabled()
}, 20000)

it('never redirects the new text when another agent takes the session', async () => {
  const { controls, field, submit, read, send } = await writing()
  read.mockRejectedValue(new Error('Unavailable'))
  await act(async () => {
    controls.records.restartAgent(SESSION)
    document.dispatchEvent(new Event('visibilitychange'))
  })
  await waitFor(() => expect(submit).toBeDisabled())
  expect(field).toHaveValue(NEW)
  expect(field).toHaveFocus()
  fireEvent.click(submit, { detail: 0 })
  expect(send).toHaveBeenCalledTimes(1)
}, 20000)

it('withdraws a result acknowledgement already down when a newer check returns pending', async () => {
  const { controls, dialog, wake, field, send, submit } = await writing()
  controls.readReceiptsAs('unknown')
  await wake()
  const review = await within(dialog).findByRole('button', { name: 'Review result' })
  const finger = { button: 0, pointerId: 25, pointerType: 'touch', isPrimary: true, clientX: 0, clientY: 0 }
  fireEvent.pointerDown(review, finger)
  controls.readReceiptsAs('accepted')
  await wake()
  fireEvent.pointerUp(review, finger)
  fireEvent.click(review, { detail: 1 })
  expect(field).toHaveFocus()
  expect(field).toHaveValue(NEW)
  expect(submit).toBeDisabled()
  expect(within(dialog).queryByRole('button', { name: 'Review result' })).toBeNull()
  expect(send).toHaveBeenCalledTimes(1)
}, 20000)

for (const outcome of ['applied', 'refused'] as const) {
  it('keeps the destination warning after an agent switch if the earlier prompt was ' + outcome, async () => {
    const { controls, read, original, wake, field, kept, submit, dialog, send } = await writing()
    let release = () => {}
    const gate = new Promise<void>(resolve => { release = resolve })
    controls.readReceiptsAs(outcome)
    read.mockImplementationOnce(async (...args) => {
      const response = await original(...args)
      await gate
      return response
    })
    await wake()
    await act(async () => {
      controls.records.restartAgent(SESSION)
      document.dispatchEvent(new Event('visibilitychange'))
    })
    await waitFor(() => expect(submit).toBeDisabled())
    await act(async () => { release(); await gate })
    const status = within(dialog).getByRole('status')
    await waitFor(() => expect(status).toHaveTextContent('The host ' + outcome + ' the earlier prompt.'))
    expect(status).toHaveTextContent('This session changed. Check where to send your message.')
    expect(within(dialog).queryByRole('button', { name: 'Review result' })).toBeNull()
    expect(submit).toBeDisabled()
    fireEvent.click(submit, { detail: 0 })
    expect(send).toHaveBeenCalledTimes(1)
    expect(field).toHaveFocus()
    kept(NEW)
  }, 20000)
}

it('keeps the review target under the finger through the compatibility click', async () => {
  const { controls, dialog, wake, field, send, submit } = await writing()
  controls.readReceiptsAs('unknown')
  await wake()
  const review = await within(dialog).findByRole('button', { name: 'Review result' })
  const touch = { button: 0, pointerId: 37, pointerType: 'touch', isPrimary: true, clientX: 0, clientY: 0 }
  fireEvent.pointerDown(review, touch)
  fireEvent.pointerUp(review, touch)
  fireEvent.touchEnd(review)
  expect(review).toBeInTheDocument()
  expect(submit).toBeDisabled()
  expect(fireEvent.mouseDown(review, { button: 0 })).toBe(false)
  fireEvent.mouseUp(review, { button: 0 })
  fireEvent.click(review, { detail: 1 })
  await waitFor(() => expect(submit).toBeEnabled())
  expect(field).toHaveFocus()
  expect(field).toHaveValue(NEW)
  expect(send).toHaveBeenCalledTimes(1)
  fireEvent.click(submit, { detail: 0 })
  await waitFor(() => expect(send).toHaveBeenCalledTimes(2))
  expect(send.mock.calls[1][0]).toMatchObject({ text: NEW, draft_id: null })
}, 20000)
