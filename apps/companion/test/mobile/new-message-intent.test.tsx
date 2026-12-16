import { act, cleanup, fireEvent, render, screen, within } from '@testing-library/react'
import { afterEach, expect, it, vi } from 'vitest'
import { AGENT_READ_CADENCE_MS } from '../../src/app/agent'
import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { MobileApp } from '../../src/mobile/MobileApp'
import { restore } from '../../src/mobile/model/lifecycle'
import { deviceStore, PROCESSING_KEY, SUBMISSIONS_KEY, writeRecord } from '../../src/mobile/model/store'
import { SETTLE_MS } from '../../src/mobile/session/settle'

const session = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const original = 'Read the totals.'
const separate = 'Check  the headings.'
const review = 'Review earlier prompt'
const move = 'Move new message here'
const saved = () => restore(deviceStore(localStorage)).submissions
const field = () => screen.getByRole('textbox', { name: 'Message this session' })
const button = (name: string) => screen.getByRole('button', { name })
type Surface = 'ios' | 'android'

afterEach(() => {
  cleanup()
  vi.restoreAllMocks()
  vi.useRealTimers()
  for (const key of [SUBMISSIONS_KEY, PROCESSING_KEY, 'kr.mobile.run']) localStorage.removeItem(key)
})

async function tick(ms = 0) {
  await act(async () => { await vi.advanceTimersByTimeAsync(ms) })
}

async function press(element: HTMLElement) {
  expect(element).toBeEnabled()
  fireEvent.click(element, { detail: 0 })
  await tick()
  await tick(SETTLE_MS + 1)
}

function phone(surface: Surface, uploads: boolean) {
  vi.useFakeTimers()
  const { port, controls } = fakeHost()
  const { records, pairedUploads, drafts } = controls
  controls.reachAsPhone({ rights: uploads
    ? ['session.view', 'agent.prompt', 'files.upload']
    : ['session.view', 'agent.prompt'] })
  const target = () => ({
    subject: { session_id: session, application_instance_id: records.sessionAgents(session).instances.instances[0].application_instance_id },
    binding_revision: records.agentOf(session).binding.binding_revision
  })
  const offer = (queue: boolean) => {
    records.bindPlugin(session, 'kalareach/codex')
    records.withoutCapability(session, queue ? 'agent.prompt' : 'agent.prompt.queue')
    records.setCapability(session, queue ? 'agent.prompt.queue' : 'agent.prompt', 'qualified_available')
    return target()
  }
  const submit = vi.spyOn(port, 'composerSubmit')
  const queue = vi.spyOn(port, 'composerQueue')
  const edit = vi.spyOn(port, 'draftSetText')
  const retarget = vi.spyOn(port, 'deviceDraftRetarget')
  const discard = vi.spyOn(port, 'deviceDraftDiscard')
  const readOriginal = port.actionRead.bind(port)
  const read = vi.spyOn(port, 'actionRead')
  const mount = async () => {
    render(<AppProvider port={port}><MobileApp surface={surface} storage={localStorage} /></AppProvider>)
    await tick()
    await press(within(screen.getByRole('navigation', { name: 'Sections' })).getByRole('button', { name: 'Sessions' }))
    await press(screen.getByRole('button', { name: /Session 1\b/ }))
    const token = controls.standings.tokenOf(session)
    if (!token) throw new Error('Missing live opening')
    return token
  }
  const unchanged = () => {
    expect(retarget).not.toHaveBeenCalled()
    expect(discard).not.toHaveBeenCalled()
    expect(pairedUploads.ended).toEqual([])
    expect(controls.interrupts).toBe(0)
    expect(controls.launches).toHaveLength(0)
    expect(controls.terminalViews).toHaveLength(0)
  }
  return { port, controls, records, pairedUploads, drafts, offer, target, submit, queue, edit, read, readOriginal, mount, unchanged }
}

type Destination = ReturnType<ReturnType<typeof phone>['target']>
const sentTo = (target: Destination) => ({
  applicationInstanceId: target.subject.application_instance_id, agentBindingRevision: target.binding_revision
})

async function write() {
  await press(button(review))
  const sheet = within(screen.getByRole('dialog', { name: review }))
  await press(sheet.getByRole('button', { name: 'Write a new message' }))
  const editor = sheet.getByRole<HTMLTextAreaElement>('textbox', { name: 'New message' })
  expect(editor).toHaveValue('')
  expect(editor).toHaveFocus()
  fireEvent.change(editor, { target: { value: separate } })
  editor.setSelectionRange(2, 7, 'backward')
  await tick()
  return { sheet, editor }
}

function expectSeparate(p: ReturnType<typeof phone>, to: Destination, token: string, prior: ReturnType<typeof saved>[number]) {
  expect(p.controls.submissions).toBe(2)
  const [request, opening, quote] = p.submit.mock.calls.at(-1)!
  expect(request).toEqual({ target: to, text: separate, draft_id: null })
  expect(opening).toBe(token)
  expect(quote).toBeUndefined()
  const rows = saved()
  expect(rows).toHaveLength(2)
  expect(rows[0]).toEqual(prior)
  expect(rows[1].localId).not.toBe(prior.localId)
  expect(rows[1]).toMatchObject({
    opening: token, composerAction: 'submit', sentTo: sentTo(to), text: separate, shown: { files: false, queued: false }
  })
  expect(rows[1].pairedDraft).toBeUndefined()
  expect(rows[1].storedDraftId).toBeUndefined()
}

for (const surface of ['ios', 'android'] as const) {
  for (const uploads of [false, true]) {
    it(surface + ' changes only the separate text from Queue to Submit ' + (uploads ? 'with upload access' : 'without upload access'), async () => {
      const p = phone(surface, uploads)
      const to = p.offer(true)
      const old = 'bc611b42-3e3f-4c81-81e7-a256ecc02ca6'
      await p.port.openSession({ sessionId: session, grantId: null, opening: old })
      p.controls.holdSendsAsReceived()
      const response = await p.port.composerQueue({ target: to, draft_id: null, text: original }, old)
      await p.port.leaveSession(session, old)
      const actionId = response.action_id
      if (!actionId) throw new Error('Missing Queue action')
      localStorage.setItem('kr.mobile.run', '1')
      expect(writeRecord(deviceStore(localStorage), SUBMISSIONS_KEY, [{
        localId: 'local:' + session + ':e19d83cb-05af-4999-a438-dd9b1d8963a1', actionId, label: original, text: original,
        state: 'unknown', createdAtMs: 0, error: null, opening: old, grantId: null, sentTo: sentTo(to),
        shown: { after: null, files: false, queued: true }, composerAction: 'queue', revision: '1'
      }])).toBe(true)
      const [prior] = saved()
      p.controls.readReceiptsAs('unknown')
      const token = await p.mount()
      expect(token).not.toBe(old)
      expect(field()).toHaveValue('')
      expect(p.controls.readActions).toContain(actionId)
      const { sheet, editor } = await write()
      const queue = sheet.getByRole('button', { name: 'Queue new message' })
      expect(queue).toBeEnabled()
      const retained = () => {
        p.unchanged()
        expect(p.queue).toHaveBeenCalledTimes(1)
        expect(p.controls.queuedParams).toEqual([{ target: to, text: original, draft_id: null }])
        expect(p.edit).not.toHaveBeenCalled()
        expect(p.drafts.all()).toEqual([])
        expect(p.pairedUploads.kept(session).attachments).toHaveLength(0)
        expect(saved()[0]).toEqual(prior)
      }
      const unsent = () => {
        retained()
        expect(p.submit).not.toHaveBeenCalled()
        expect(p.controls.submissions).toBe(1)
        expect(saved()).toEqual([prior])
        expect(editor).toHaveValue(separate)
        expect(editor).toHaveFocus()
        expect([editor.selectionStart, editor.selectionEnd, editor.selectionDirection]).toEqual([2, 7, 'backward'])
      }
      unsent()
      expect(p.offer(false)).toEqual(to)
      await tick(AGENT_READ_CADENCE_MS + 1)
      expect(p.target()).toEqual(to)
      expect(sheet.getByRole('status')).toHaveTextContent('This session changed.')
      expect(queue).toBeDisabled()
      fireEvent.click(queue, { detail: 0 })
      await tick()
      unsent()
      const accept = sheet.queryByRole('button', { name: move })
      console.log('INTENT42 method', surface, uploads, actionId, !!accept, p.controls.submissions)
      expect(accept, 'text-only method change must offer Move').not.toBeNull()
      expect(accept).toHaveAccessibleDescription('Method changed. Send to Codex CLI')
      await tick(SETTLE_MS + 1)
      fireEvent.click(accept!, { detail: 0 })
      await tick()
      const send = sheet.getByRole('button', { name: 'Send new message' })
      expect(send).toBeDisabled()
      fireEvent.click(send, { detail: 0 })
      await tick(SETTLE_MS + 1)
      unsent()
      expect(send).toBeEnabled()
      expect(send).toHaveAccessibleDescription('Send to Codex CLI')
      expect(sheet.queryByRole('button', { name: move })).toBeNull()
      const delivery = p.controls.holdMutation()
      await press(send)
      expect(delivery.count).toBe(1)
      expect(p.submit).toHaveBeenCalledTimes(1)
      expectSeparate(p, to, token, prior)
      retained()
      await act(async () => { delivery.release() })
      await tick(SETTLE_MS + 1)
      expect(screen.queryByRole('dialog')).toBeNull()
      expect(field()).toHaveValue('')
      retained()
      expect(p.controls.submissions).toBe(2)
      expect(p.submit).toHaveBeenCalledTimes(1)
    })
  }
}

async function restoreFile(surface: Surface, conflict: boolean) {
  const p = phone(surface, true)
  const from = p.offer(false)
  const info = await p.port.sessionRead({ session_id: session })
  const file = await p.port.attachmentUpload('ledger.csv', { sessionId: session, sessionEpoch: info.session.session_epoch })
  p.pairedUploads.keep(session, file)
  p.drafts.save({
    id: null, expectedRevision: null, state: 'open', sessionId: session, ...sentTo(from),
    text: original, attachments: [file]
  })
  const old = await p.mount()
  expect(field()).toHaveValue(original)
  expect(screen.getByTestId('m-upload')).toHaveTextContent('ledger.csv')
  p.controls.leaveNextSendUnconfirmed()
  await press(button('Send'))
  const [prior] = saved()
  const files = structuredClone(p.pairedUploads.kept(session))
  const action = files.submittedActionId
  const proof = structuredClone(p.pairedUploads.delivery(session))
  if (!action || !files.revision || !files.draftId) throw new Error('Missing file prompt identity')
  const [note] = p.drafts.all()
  expect(prior).toMatchObject({
    actionId: action, opening: old, text: original, storedDraftId: note.id, sentTo: sentTo(from),
    shown: { files: true, queued: false }, state: 'unknown',
    pairedDraft: { draftId: files.draftId, revision: files.revision, noteId: note.id, transferIds: [file.transfer_id] }
  })
  expect(proof).toMatchObject({
    actionId: action, method: 'agent.prompt.submit', localId: prior.localId, draftId: files.draftId, files: [file.transfer_id]
  })
  expect(p.submit.mock.calls[0][0]).toMatchObject({ target: from, draft_id: files.draftId, text: null, localId: prior.localId })
  expect(p.controls.readActions).toContain(action)
  cleanup()
  if (conflict) {
    p.records.moveBinding(session)
    p.offer(false)
  }
  const to = p.target()
  expect(to.subject).toEqual(from.subject)
  expect(to.binding_revision === from.binding_revision).toBe(!conflict)
  const lookups = p.read.mock.calls.length
  const token = await p.mount()
  expect(token).not.toBe(old)
  const request = { action_id: action, session_id: session }
  expect(p.read.mock.calls.length).toBeGreaterThan(lookups)
  expect(p.read.mock.calls.at(-1)).toEqual([request, token, 'pairedDraft'])
  const stored = structuredClone(p.drafts.all())
  expect(stored).toMatchObject([{
    id: note.id, ...sentTo(from), state: conflict ? 'conflicted' : 'open',
    text: original, attachments: [{ transfer_id: file.transfer_id }]
  }])
  const visible = () => {
    expect(field()).toHaveValue(original)
    expect(screen.getByTestId('m-upload')).toHaveTextContent('ledger.csv')
    expect(button('Send')).toBeDisabled()
  }
  const retained = () => {
    p.unchanged()
    expect(p.queue).not.toHaveBeenCalled()
    expect(p.edit).toHaveBeenCalledTimes(1)
    expect(p.drafts.all()).toEqual(stored)
    expect(p.pairedUploads.kept(session)).toEqual(files)
    expect(p.pairedUploads.delivery(session)).toEqual(proof)
    expect(saved()[0]).toEqual(prior)
    expect(p.controls.standings.tokenOf(session)).toBe(token)
  }
  const unsent = () => {
    retained()
    expect(saved()).toEqual([prior])
    expect(p.submit).toHaveBeenCalledTimes(1)
    expect(p.controls.submissions).toBe(1)
  }
  visible()
  unsent()
  const retry = screen.getByTestId('composer-send-anyway')
  const check = async (control: HTMLElement) => {
    let release = () => {}
    const pending = new Promise<void>(resolve => { release = resolve })
    const calls = p.read.mock.calls.length
    p.read.mockImplementationOnce(async (...args) => {
      await pending
      return await p.readOriginal(...args)
    })
    fireEvent.click(control, { detail: 0 })
    await tick()
    expect(p.read.mock.calls).toHaveLength(calls + 1)
    expect(p.read.mock.calls[calls]).toEqual([request, token, 'pairedDraft'])
    unsent()
    await act(async () => { release(); await pending })
    await tick()
  }
  return { p, to, token, action, files, prior, retry, visible, retained, unsent, check }
}

for (const surface of ['ios', 'android'] as const) {
  it(surface + ' reviews a known unknown file Submit without moving the conflicted note', async () => {
    const { p, to, token, action, prior, retry, visible, retained, unsent, check } = await restoreFile(surface, true)
    expect(retry).toBeDisabled()
    expect(button('Move draft here')).toBeEnabled()
    fireEvent.click(retry, { detail: 0 })
    await tick()
    unsent()
    const choice = screen.queryByRole('button', { name: review })
    console.log('INTENT42 conflict', surface, action, !!choice, p.controls.submissions)
    expect(choice, 'known action with a conflicted note must offer Review').not.toBeNull()
    await press(choice!)
    const notice = within(screen.getByRole('dialog', { name: review }))
    expect(notice.getByText('Your note and files stay on this draft.')).toBeVisible()
    await press(notice.getByRole('button', { name: 'Back to draft' }))
    visible()
    unsent()
    const { editor, sheet } = await write()
    const send = sheet.getByRole('button', { name: 'Send new message' })
    expect(sheet.queryByRole('button', { name: move })).toBeNull()
    fireEvent.change(editor, { target: { value: original } })
    await tick()
    expect(send).toBeDisabled()
    expect(sheet.getByText('Write a different message.')).toBeVisible()
    unsent()
    fireEvent.change(editor, { target: { value: separate } })
    await tick()
    expect(send).toBeEnabled()
    unsent()
    const delivery = p.controls.holdMutation()
    await check(send)
    expect(delivery.count).toBe(1)
    expect(p.submit).toHaveBeenCalledTimes(2)
    expectSeparate(p, to, token, prior)
    retained()
    await act(async () => { delivery.release() })
    await tick(SETTLE_MS + 1)
    expect(screen.queryByRole('dialog')).toBeNull()
    expect(button('Move draft here')).toBeEnabled()
    expect(screen.getByTestId('composer-send-anyway')).toBeDisabled()
    visible()
    retained()
    expect(p.controls.submissions).toBe(2)
    expect(p.submit).toHaveBeenCalledTimes(2)
  })

  it(surface + ' retries only the original file Submit on its unchanged binding', async () => {
    const { p, to, token, action, files, prior, retry, check } = await restoreFile(surface, false)
    expect(screen.queryByRole('button', { name: review })).toBeNull()
    expect(screen.queryByRole('button', { name: 'Move draft here' })).toBeNull()
    expect(retry).toBeEnabled()
    p.controls.leaveNextSendUnconfirmed()
    await check(retry)
    expect(p.submit).toHaveBeenCalledTimes(2)
    expect(p.controls.submissions).toBe(2)
    const [request, opening, quote] = p.submit.mock.calls[1]
    expect(opening).toBe(token)
    expect(request).toMatchObject({
      target: to, draft_id: files.draftId, text: null,
      expected: { draftId: files.draftId, transferIds: prior.pairedDraft?.transferIds }
    })
    expect(quote).toEqual({ action_id: action, revision: '1' })
    expect(p.edit).toHaveBeenCalledTimes(2)
    expect(p.queue).not.toHaveBeenCalled()
    const updated = p.pairedUploads.kept(session)
    expect(updated.submittedActionId).toBeTruthy()
    expect(updated.submittedActionId).not.toBe(action)
    expect(updated.draftId).toBe(files.draftId)
    expect(updated.attachments).toEqual(files.attachments)
    expect(field()).toHaveValue(original)
    p.unchanged()
  })
}
