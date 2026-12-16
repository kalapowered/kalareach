import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import * as phoneLifecycle from '../../src/mobile/useLifecycle'
import { afterEach, expect, it, vi } from 'vitest'
import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { MobileApp } from '../../src/mobile/MobileApp'
import { restore } from '../../src/mobile/model/lifecycle'
import { deviceStore, PROCESSING_KEY, SUBMISSIONS_KEY, writeRecord } from '../../src/mobile/model/store'
import { openRow } from './open-row'

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const FIRST = 'Check this report.'
const NEXT = 'Compare the totals.'
const rows = () => restore(deviceStore(localStorage)).submissions

afterEach(() => {
  cleanup()
  vi.restoreAllMocks()
  localStorage.removeItem(SUBMISSIONS_KEY)
  localStorage.removeItem(PROCESSING_KEY)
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
  return { controls, person, editor, submit, dialog, queue, send, original, marker, port, mount }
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


const terminal = (state: 'applied' | 'refused' | 'rejected') =>
  state === 'applied' ? 'The host applied the earlier prompt.' : 'The host refused the earlier prompt.'

for (const surface of ['ios', 'android'] as const) {
  for (const state of ['applied', 'refused', 'rejected'] as const) {
    it(surface + ' shows the inline Queue result ' + state + ' in the open editor', async () => {
      const { person, controls, editor, submit, original, dialog, queue, send } =
        await restart(surface, false, state === 'rejected' ? 'no upload' : undefined)
      await person.type(editor, NEXT)
      const live = within(dialog).getByRole('status')
      expect(live).toBeEmptyDOMElement()
      const area = within(dialog).getByRole<HTMLTextAreaElement>('textbox', { name: 'New message' })
      area.setSelectionRange(2, 7, 'backward')
      const touch = { button: 0, pointerId: 15, pointerType: 'touch', isPrimary: true, clientX: 0, clientY: 0 }
      fireEvent.pointerDown(submit, touch)
      controls.readReceiptsAs(state)
      await act(async () => { document.dispatchEvent(new Event('visibilitychange')) })
      await waitFor(() => expect(rows()).toEqual([]))
      fireEvent.pointerUp(submit, touch)
      fireEvent.click(submit, { detail: 1 })
      await waitFor(() => expect(live).toHaveTextContent(terminal(state)))
      expect(within(dialog).getByRole('status')).toBe(live)
      expect(live).toBeVisible()
      expect(live).not.toHaveClass('visually-hidden')
      expect(live).not.toHaveTextContent(/unconfirmed|session changed/i)
      expect(editor).toHaveFocus()
      expect(editor).toHaveValue(NEXT)
      expect([area.selectionStart, area.selectionEnd, area.selectionDirection]).toEqual([2, 7, 'backward'])
      expect(submit).toBeDisabled()
      expect(controls.readActions.at(-1)).toBe(original.actionId)
      expect(queue).toHaveBeenCalledTimes(1)
      expect(send).not.toHaveBeenCalled()
      await person.click(within(dialog).getByRole('button', { name: 'Review result' }))
      await waitFor(() => expect(submit).toBeEnabled())
      expect(editor).toHaveFocus()
      expect(editor).toHaveValue(NEXT)
      expect(queue).toHaveBeenCalledTimes(1)
      await person.click(submit)
      await waitFor(() => expect(queue).toHaveBeenCalledTimes(2))
      expect(queue.mock.calls[1][0]).toMatchObject({ draft_id: null, text: NEXT })
      expect(send).not.toHaveBeenCalled()
    }, 30000)
  }
}

type QueueState = 'accepted' | 'applied' | 'rejected' | 'unknown'
async function twoQueues(surface: 'ios' | 'android') {
  const prior = await restart(surface, false)
  const { port, controls, queue, send, mount, original } = prior
  const script = new Map<string, { state: QueueState; revision: string }>()
  const lookup = port.actionRead.bind(port)
  vi.spyOn(port, 'actionRead').mockImplementation(async (...args) => {
    const next = script.get(args[0].action_id)
    // The host can fail before it consumes a scripted outcome. Set the state on this
    // action's actual reply so a failed read never advances the other action.
    const answer = await lookup(...args)
    return { ...answer, receipt: { ...answer.receipt, state: next?.state ?? 'unknown', revision: next?.revision ?? '1' } }
  })
  await prior.person.type(prior.editor, NEXT)
  await prior.person.click(prior.submit)
  await waitFor(() => expect(rows()[1]?.actionId).toEqual(expect.any(String)))
  const first = original.actionId
  const second = rows()[1].actionId
  if (!first || !second || first === second) throw new Error('Expected two independent Queue actions')
  await waitFor(() => expect(controls.readActions).toContain(second))
  cleanup()
  return { controls, first, second, queue, send, mount, script, port }
}

async function compete(surface: 'ios' | 'android') {
  const { controls, first, second, queue, send, mount, script } = await twoQueues(surface)
  const start = controls.readActions.length
  const person = await mount()
  await waitFor(() => expect(controls.readActions.slice(start)).toEqual([first, second]))
  await person.click(await screen.findByRole('button', { name: 'Review earlier prompt' }))
  const sheet = await screen.findByRole('dialog', { name: 'Review earlier prompt' })
  await person.click(within(sheet).getByRole('button', { name: 'Write a new message' }))
  const editor = await within(sheet).findByRole<HTMLTextAreaElement>('textbox', { name: 'New message' })
  const text = 'Count the tables.'
  await person.type(editor, text)
  editor.setSelectionRange(1, 5, 'backward')
  const live = within(sheet).getByRole('status')
  const button = (name: string) => within(sheet).getByRole('button', { name })
  const update = async (id: string, state: QueueState, revision: string) => {
    const at = controls.readActions.length
    script.set(id, { state, revision })
    await act(async () => { document.dispatchEvent(new Event('visibilitychange')) })
    await waitFor(() => expect(controls.readActions.slice(at)).toContain(id))
  }
  const preserved = () => {
    expect(controls.submissions).toBe(2)
    expect(queue).toHaveBeenCalledTimes(2)
    expect(send).not.toHaveBeenCalled()
    expect(within(sheet).getByRole('status')).toBe(live)
    expect(live).toBeVisible()
    expect(live).not.toHaveClass('visually-hidden')
    expect(live).not.toHaveTextContent(FIRST)
    expect(live).not.toHaveTextContent(NEXT)
    const area = within(sheet).getByRole<HTMLTextAreaElement>('textbox', { name: 'New message' })
    expect(area).toHaveFocus()
    expect(area).toHaveValue(text)
    expect([area.selectionStart, area.selectionEnd, area.selectionDirection]).toEqual([1, 5, 'backward'])
    expect(button('Queue new message')).toBeDisabled()
  }
  return { person, first, second, update, live, button, sheet, preserved }
}

for (const surface of ['ios', 'android'] as const) {
  it(surface + ' reviews the changed Queue across Keep editing and a later result', async () => {
    const { person, first, second, update, live, button, preserved } = await compete(surface)
    await person.click(button('Back to draft'))
    expect(button('Keep editing')).toHaveFocus()
    await update(second, 'rejected', '2')
    await waitFor(() => expect(live).toHaveTextContent('The host refused a queued message.'))
    await person.click(button('Keep editing'))
    await waitFor(() => expect(button('Review result')).toBeEnabled())
    preserved()
    const touch = { button: 0, pointerId: 17, pointerType: 'touch', isPrimary: true, clientX: 0, clientY: 0 }
    const review = button('Review result')
    fireEvent.pointerDown(review, touch)
    await update(first, 'applied', '3')
    // A session refresh can replace the pressed control. The browser delivers the
    // release to the connected element under the pointer in that case.
    const released = button('Review result')
    fireEvent.pointerUp(released, touch)
    fireEvent.click(released, { detail: 1 })
    await waitFor(() => expect(live).toHaveTextContent('The host applied a queued message.'))
    expect(live).not.toHaveTextContent(/refused|unconfirmed/i)
    preserved()
    const accept = button('Review result')
    expect(accept).toBeEnabled()
    await person.click(accept)
    await waitFor(() => expect(button('Queue new message')).toBeEnabled(), { timeout: 3000 })
  }, 30000)

  it(surface + ' keeps a competing Queue hold ahead of a late refusal', async () => {
    const { first, second, update, live, sheet, preserved } = await compete(surface)
    await update(second, 'accepted', '4')
    await update(first, 'rejected', '2')
    await waitFor(() => expect(rows().map(row => row.actionId)).toEqual([second]))
    expect(live).toHaveTextContent('The host is still processing the earlier prompt.')
    expect(within(sheet).queryByRole('button', { name: 'Review result' })).toBeNull()
    preserved()
    await update(second, 'applied', '5')
    await waitFor(() => expect(live).toHaveTextContent('The host applied a queued message.'))
    expect(live).not.toHaveTextContent(/refused|processing|unconfirmed/i)
    preserved()
  }, 30000)
}

it('offers no separate Queue without an earlier prompt', async () => {
  const { controls, port } = fakeHost()
  controls.records.withoutCapability(SESSION, 'agent.prompt')
  controls.records.setCapability(SESSION, 'agent.prompt.queue', 'qualified_available')
  controls.reachAsPhone({ rights: ['session.view', 'agent.prompt'] })
  const person = userEvent.setup()
  render(<AppProvider port={port}><MobileApp surface="ios" storage={localStorage} /></AppProvider>)
  await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
  await openRow(person)
  await person.type(screen.getByRole('textbox', { name: 'Message this session' }), FIRST)
  await person.click(await screen.findByRole('button', { name: 'More ways to send' }))
  await waitFor(() => expect(screen.getByRole('button', { name: 'Queue' })).toBeEnabled())
  await person.keyboard('{Escape}')
  await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
  expect(screen.queryByRole('button', { name: 'Review earlier prompt' })).toBeNull()
  expect(screen.queryByRole('button', { name: 'Write a new message' })).toBeNull()
  expect(controls.submissions).toBe(0)
  expect(controls.readActions).toEqual([])
  expect(rows()).toEqual([])
}, 30000)

it('retires the old result when a second Queue arrives during the edit', async () => {
  const { controls, first, second, mount, queue, send, script } = await twoQueues('android')
  const [one, two] = rows()
  expect(one.actionId).toBe(first)
  expect(two.actionId).toBe(second)
  expect(writeRecord(deviceStore(localStorage), SUBMISSIONS_KEY, [one])).toBe(true)
  const controller = vi.spyOn(phoneLifecycle, 'useLifecycle')
  const person = await mount()
  await person.click(await screen.findByRole('button', { name: 'Review earlier prompt' }))
  const dialog = await screen.findByRole('dialog', { name: 'Review earlier prompt' })
  const sheet = within(dialog)
  await person.click(sheet.getByRole('button', { name: 'Write a new message' }))
  const editor = await sheet.findByRole<HTMLTextAreaElement>('textbox', { name: 'New message' })
  await person.type(editor, 'List the rows.')
  editor.setSelectionRange(1, 4)
  const status = sheet.getByRole('status')
  const button = sheet.getByRole('button', { name: 'Queue new message' })
  script.set(first, { state: 'rejected', revision: '2' })
  await act(async () => { document.dispatchEvent(new Event('visibilitychange')) })
  await waitFor(() => expect(status).toHaveTextContent(terminal('rejected')), { timeout: 3000 })
  expect(rows()).toEqual([])
  const at = controls.readActions.length
  const lifecycle = controller.mock.results.at(-1)
  if (lifecycle?.type !== 'return') throw new Error('Session not mounted')
  act(() => { lifecycle.value.setSubmissions(all => [...all, two]) })
  await waitFor(() => expect(controls.readActions.slice(at)).toContain(second))
  expect(status).not.toHaveTextContent(/refused/i)
  expect(status).toHaveTextContent('The earlier prompt is unconfirmed.')
  expect(button).toBeDisabled()
  script.set(second, { state: 'applied', revision: '3' })
  await act(async () => { document.dispatchEvent(new Event('visibilitychange')) })
  await waitFor(() => expect(status).toHaveTextContent('The host applied a queued message.'), { timeout: 3000 })
  expect(sheet.getByRole('status')).toBe(status)
  expect(status).not.toHaveTextContent(/unconfirmed|refused/i)
  expect(editor).toHaveFocus()
  expect(editor).toHaveValue('List the rows.')
  expect([editor.selectionStart, editor.selectionEnd]).toEqual([1, 4])
  expect(button).toBeDisabled()
  expect(queue).toHaveBeenCalledTimes(2)
  expect(send).not.toHaveBeenCalled()
  expect(controls.submissions).toBe(2)
}, 30000)

it('does not present a restored Queue hold as a fresh result', async () => {
  const { first, second, controls, script, mount, queue, send } = await twoQueues('android')
  script.set(second, { state: 'accepted', revision: '4' })
  await mount()
  await waitFor(() => expect(screen.getByText('The host is still processing the earlier prompt.')).toBeVisible())
  expect(screen.queryByRole('button', { name: 'Review earlier prompt' })).toBeNull()
  expect(localStorage.getItem(PROCESSING_KEY)).toContain(second)
  cleanup()

  const at = controls.readActions.length
  controls.failNextReceiptRead(second)
  const person = await mount()
  await waitFor(() => expect(controls.readActions.slice(at)).toContain(second))
  expect(screen.queryByRole('button', { name: 'Review earlier prompt' })).toBeNull()
  expect(screen.getByText('The host is still processing the earlier prompt.')).toBeVisible()
  expect(rows().map(item => item.actionId)).toEqual([first, second])
  script.set(second, { state: 'unknown', revision: '5' })
  await act(async () => { document.dispatchEvent(new Event('visibilitychange')) })
  await person.click(await screen.findByRole('button', { name: 'Review earlier prompt' }))
  const sheet = within(await screen.findByRole('dialog', { name: 'Review earlier prompt' }))
  await person.click(sheet.getByRole('button', { name: 'Write a new message' }))
  const field = await sheet.findByRole('textbox', { name: 'New message' })
  const live = sheet.getByRole('status')
  expect(live).toBeEmptyDOMElement()
  await person.type(field, 'Count the tables.')
  const submit = sheet.getByRole('button', { name: 'Queue new message' })
  expect(submit).toBeEnabled()
  script.set(second, { state: 'rejected', revision: '4' })
  await act(async () => { document.dispatchEvent(new Event('visibilitychange')) })
  expect(live).toBeEmptyDOMElement()
  expect(submit).toBeEnabled()
  expect(rows().map(item => item.actionId)).toEqual([first, second])
  script.set(second, { state: 'rejected', revision: '6' })
  await act(async () => { document.dispatchEvent(new Event('visibilitychange')) })
  await waitFor(() => expect(live).toHaveTextContent('The host refused a queued message.'))
  expect(field).toHaveFocus()
  expect(field).toHaveValue('Count the tables.')
  expect(submit).toBeDisabled()
  expect(sheet.getByRole('status')).toBe(live)
  expect(rows().map(item => item.actionId)).toEqual([first])
  expect(queue).toHaveBeenCalledTimes(2)
  expect(send).not.toHaveBeenCalled()
}, 30000)

it('ignores an earlier terminal result in the processing store', async () => {
  const { first, second, controls, script, mount, queue, send } = await twoQueues('ios')
  const records = [first, second].map(actionId => ({
    actionId, state: 'applied', method: 'agent.prompt.queue', revision: '99'
  }))
  expect(writeRecord(deviceStore(localStorage), PROCESSING_KEY, records)).toBe(true)
  const person = await mount()
  await person.click(await screen.findByRole('button', { name: 'Review earlier prompt' }))
  const sheet = within(await screen.findByRole('dialog', { name: 'Review earlier prompt' }))
  await person.click(sheet.getByRole('button', { name: 'Write a new message' }))
  const field = await sheet.findByRole('textbox', { name: 'New message' })
  await person.type(field, 'Compare both.')
  const live = sheet.getByRole('status')
  expect(live).toBeEmptyDOMElement()
  script.set(first, { state: 'rejected', revision: '2' })
  await act(async () => { document.dispatchEvent(new Event('visibilitychange')) })
  await waitFor(() => expect(live).toHaveTextContent('The host refused a queued message.'))
  expect(live).not.toHaveTextContent(/applied/i)
  expect(controls.submissions).toBe(2)
  expect(queue).toHaveBeenCalledTimes(2)
  expect(send).not.toHaveBeenCalled()
}, 30000)
