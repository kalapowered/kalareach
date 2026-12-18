import { act, cleanup, fireEvent, render, screen, within } from '@testing-library/react'
import { afterEach, expect, it, vi } from 'vitest'

import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { MobileApp } from '../../src/mobile/MobileApp'
import { SETTLE_MS } from '../../src/mobile/session/settle'

const session = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const transfer = '8a7b6c50-22bb-4c3d-8e4f-000000000801'
const note = 'Check this report.'
const channelAdvice = 'Queue accepts text only. Tap Remove. If offered, choose Remove from phone.'
const advice = 'The file prompt failed. To send text only, tap Remove. If offered, choose Remove from phone.'
const file = {
  transfer_id: transfer, environment_id: '3f1a2c40-11aa-4b2c-9d3e-000000000001',
  original_file_name: 'report.pdf', byte_len: '1024', content_digest: 'a'.repeat(43), session_id: session,
  declared_media_type: 'application/pdf', presented_as_image: false, preview: null,
  published_at_ms: '1', expires_at_ms: '4102444800000', submitted: false
}
const button = (name: string | RegExp) => screen.getByRole('button', { name })
const remove = () => button(/^Remove report[.]pdf/)
const review = () => screen.getByRole('dialog', { name: 'Review draft files' })
const local = () => button('Remove from phone')
const back = () => within(review()).getByRole('button', { name: 'Back to draft' })
const click = (target: HTMLElement) => fireEvent.click(target, { detail: 0 })

afterEach(() => {
  cleanup()
  vi.useRealTimers()
})

async function advance(ms = 0) {
  await act(async () => { await vi.advanceTimersByTimeAsync(ms) })
}

async function composer(withFile: boolean, queueOnly: boolean) {
  vi.useFakeTimers()
  const { port, controls } = fakeHost()
  controls.reachAsPhone({ rights: ['session.view', 'agent.prompt', 'files.upload'] })
  if (queueOnly) {
    for (const id of ['agent.prompt', 'agent.cancel', 'agent.steer']) controls.records.withoutCapability(session, id)
    controls.records.setCapability(session, 'agent.prompt.queue', 'qualified_available')
  }
  const files = controls.pairedUploads
  if (withFile) files.keep(session, file)
  const draftId = files.kept(session).draftId
  if (withFile && !draftId) throw new Error('Missing fixture draft')
  const calls = {
    edit: vi.spyOn(port, 'draftSetText'),
    Send: vi.spyOn(port, 'composerSubmit'),
    Queue: vi.spyOn(port, 'composerQueue'),
    receipts: vi.spyOn(port, 'actionRead')
  }
  const end = vi.spyOn(port, 'draftEnd')
  const read = vi.spyOn(port, 'draftRead')
  const removeLocal = vi.spyOn(port, 'draftRemoveLocal')
  render(<AppProvider port={port}><MobileApp surface="android" storage={null} /></AppProvider>)
  await advance()
  click(within(screen.getByRole('navigation', { name: 'Sections' })).getByRole('button', { name: 'Sessions' }))
  await advance()
  click(button(/Session 1\b/))
  await advance()
  click(screen.getByRole('tab', { name: 'Chat' }))
  await advance(SETTLE_MS + 1)
  const field = screen.getByRole('textbox', { name: 'Message this session' })
  if (withFile) expect(screen.getByTestId('upload-line')).toHaveTextContent('Added to this draft')
  fireEvent.change(field, { target: { value: note } })
  await advance(SETTLE_MS + 1)
  expect(field).toHaveValue(note)
  const submit = async (action: 'Send' | 'Queue') => {
    if (action === 'Queue' && !screen.queryByRole('button', { name: action })) {
      click(button('More ways to send'))
      await advance(SETTLE_MS + 1)
    }
    expect(button(action)).toBeEnabled()
    click(button(action))
    await advance()
    await advance(SETTLE_MS + 1)
    expect(controls.submissions).toBe(1)
    expect((action === 'Send' ? controls.promptParams : controls.queuedParams)[0]).toMatchObject({
      draft_id: draftId, text: null
    })
    expect(field).toHaveValue(note)
    expect(remove()).toBeEnabled()
  }
  return { controls, files, draftId, field, end, read, removeLocal, submit, calls }
}

for (const action of ['Send', 'Queue'] as const) {
  it('offers file recovery after a rejected ' + action + ' after the host records the file draft', async () => {
    const { controls, files, draftId, field, end, read, removeLocal, submit, calls } = await composer(true, false)
    if (!draftId) throw new Error('Missing file draft')
    const [noteBefore] = controls.drafts.all()
    files.rejectNextFilePrompt()
    await submit(action)
    const call = calls[action].mock.results[0]
    if (call.type !== 'return') throw new Error('Expected the command to return a promise')
    // A rejected command gives the page no action ID, value or receipt.
    const expectedError = {
      code: 'INVALID_ARGUMENT',
      message: 'INVALID_ARGUMENT: the host could not complete this request (the request was refused); the detail is not sent to a paired device',
      retry: 'configuration_change',
      line: 'the host could not complete this request (the request was refused); the detail is not sent to a paired device. Update this app or the host: their versions do not agree.'
    }
    await expect(call.value).rejects.toStrictEqual(expectedError)
    expect(document.querySelector('.toast .toast-text')?.textContent).toBe(advice)
    expect(screen.queryByText(expectedError.line)).toBeNull()
    expect(document.querySelector('.m-own-reason')?.textContent).toBe('The computer may still have a record of these files.')
    expect(screen.getAllByText(advice).filter(node => node.closest('.toast'))).toHaveLength(1)
    expect(screen.getByTestId('send-state')).toHaveAttribute('data-state', 'refused')
    expect(screen.queryByTestId('composer-send-anyway')).toBeNull()
    expect(screen.queryByRole('button', { name: 'Check again' })).toBeNull()
    const before = files.kept(session)
    expect(before).toMatchObject({
      draftId, made: true, submittedActionId: null, submittedLocalId: null,
      discardPending: false, discardUnknown: false, attachments: [{ handle: { transfer_id: transfer } }]
    })
    expect(before.revision).not.toBeNull()
    const expected = { draftId, revision: before.revision, transferIds: [transfer] }
    const unchanged = () => {
      expect(files.rejectedDraft()).toEqual({ ...expected, text: note })
      expect(files.recorded(draftId)).toBe(true)
      expect(files.ended).toEqual([])
      expect(calls.receipts).not.toHaveBeenCalled()
      expect(controls.readActions).toEqual([])
      expect(files.texts).toEqual([{ sessionId: session, text: note }])
    }
    unchanged()
    expect(files.rejectionSteps).toEqual(['record'])
    expect(controls.drafts.all()).toMatchObject([{ id: noteBefore.id, sessionId: session, text: note }])
    const press = { opening: controls.standings.tokenOf(session), expected }
    click(remove())
    await advance()
    await advance(SETTLE_MS + 1)
    expect(end).toHaveBeenCalledTimes(1)
    expect(end.mock.calls[0][2]).toStrictEqual(press)
    expect(read).toHaveBeenCalledTimes(1)
    expect(read.mock.calls[0][2]).toStrictEqual(press)
    const offer = read.mock.settledResults[0]
    if (offer.type !== 'fulfilled' || !offer.value) throw new Error('Missing review')
    expect(offer.value).not.toHaveProperty('localRelease')
    expect(files.rejectionSteps).toEqual(['record', 'discard', 'review'])
    expect(files.kept(session)).toEqual(before)
    expect(review()).toHaveTextContent('report.pdf')
    // The review is for the host's Clear alone: the way off the phone is a separate press.
    expect(within(review()).getByRole('button', { name: 'Clear draft files' })).toBeEnabled()
    expect(within(review()).queryByRole('button', { name: 'Remove from phone' })).toBeNull()
    unchanged()

    click(back())
    await advance()
    await advance(SETTLE_MS + 1)
    expect(local()).toBeEnabled()
    click(local())
    await advance()
    await advance(SETTLE_MS + 1)
    expect(removeLocal).toHaveBeenCalledTimes(1)
    expect(removeLocal.mock.calls[0]).toEqual([session, expected, null, end.mock.calls[0][3]])
    // Remove from phone sends no Clear and no read.
    expect(end).toHaveBeenCalledTimes(1)
    expect(read).toHaveBeenCalledTimes(1)
    expect(files.kept(session)).toMatchObject({
      draftId: null, made: false, attachments: [], submittedActionId: null, submittedLocalId: null
    })
    expect(controls.drafts.all()).toMatchObject([{ id: noteBefore.id, sessionId: session, text: note }])
    expect(controls.submissions).toBe(1)
    expect(screen.queryByTestId('m-upload')).toBeNull()
    expect(field).toHaveValue(note)
    expect(field).not.toHaveFocus()
    expect(button('Send')).toBeEnabled()
    unchanged()

    click(button('Send'))
    await advance()
    await advance(SETTLE_MS + 1)
    expect(controls.submissions).toBe(2)
    expect(calls.Send).toHaveBeenCalledTimes(action === 'Send' ? 2 : 1)
    expect(calls.Queue).toHaveBeenCalledTimes(action === 'Queue' ? 1 : 0)
    const inline = calls.Send.mock.calls.at(-1)
    expect(inline?.[0]).toMatchObject({ draft_id: null, text: note })
    expect(inline?.[0]).not.toHaveProperty('expected')
    expect(inline?.[0]).not.toHaveProperty('localId')
    expect(inline?.[2]).toBeUndefined()
    expect(files.rejectionSteps).toEqual(['record', 'discard', 'review', 'remove'])
    expect(end).toHaveBeenCalledTimes(1)
    expect(read).toHaveBeenCalledTimes(1)
    unchanged()
  })
}


// Only the confirmed file command may replace the generic update instruction.
for (const boundary of ['inline', 'edit', 'other code', 'unknown', 'missing category', 'different detail'] as const) {
  it('keeps the refusal guidance scoped at ' + boundary, async () => {
    const { calls, controls, field } = await composer(boundary !== 'inline', false)
    const line = boundary === 'other code' ? 'Sign in to your account.'
      : boundary === 'unknown' ? 'Check whether this went through before trying it again.'
      : 'Update this app or the host: their versions do not agree.'
    const failure = {
      code: boundary === 'other code' ? 'PERMISSION_DENIED'
        : boundary === 'unknown' ? 'OUTCOME_UNKNOWN' : 'INVALID_ARGUMENT',
      retry: boundary === 'unknown' ? 'outcome_unknown' : boundary === 'missing category' ? undefined : 'configuration_change',
      message: 'The test host declined this request.',
      line
    }
    if (boundary === 'edit') calls.edit.mockRejectedValueOnce(failure)
    else calls.Send.mockRejectedValueOnce(failure)
    expect(button('Send')).toBeEnabled()
    click(button('Send'))
    await advance()
    await advance(SETTLE_MS + 1)
    expect(calls.edit).toHaveBeenCalledTimes(boundary === 'inline' ? 0 : 1)
    expect(calls.Send).toHaveBeenCalledTimes(boundary === 'edit' ? 0 : 1)
    expect(document.querySelector('.toast .toast-text')?.textContent).toBe(
      boundary === 'different detail' ? advice : line
    )
    expect(field).toHaveValue(note)
    if (boundary === 'different detail') {
      expect(document.querySelector('.m-own-reason')?.textContent).toBe('The computer may still have a record of these files.')
    } else if (boundary !== 'unknown') {
      expect(document.querySelector('.m-own-reason')?.textContent).toBe(line)
    }
    expect(controls.submissions).toBe(0)
    expect(controls.pairedUploads.ended).toEqual([])
  })
}

async function queue() {
  if (!screen.queryByRole('button', { name: 'Queue' })) {
    click(button('More ways to send'))
    await advance()
    await advance(SETTLE_MS + 1)
  }
  expect(button('Queue')).toBeEnabled()
  click(button('Queue'))
  await advance()
  await advance(SETTLE_MS + 1)
}

it('keeps a rejected channel file on the computer and queues the note separately', async () => {
  const { files, controls, calls, field, draftId, submit, end, read, removeLocal } = await composer(true, true)
  files.rejectNextChannelDraft()
  await submit('Queue')
  const failure = calls.Queue.mock.results[0]
  if (failure.type !== 'return') throw new Error('Missing Queue reply')
  await expect(failure.value).rejects.toMatchObject({
    code: 'UNSUPPORTED_CAPABILITY', retry: 'configuration_change',
    message: 'UNSUPPORTED_CAPABILITY: This channel accepts text only. It cannot send a draft or attachments.'
  })
  expect(document.querySelector('.toast .toast-text')?.textContent).toBe(channelAdvice)
  expect(document.querySelector('.m-own-reason')?.textContent).toBe('The computer may still have a record of these files.')
  expect(screen.queryByText(/Update this app or the host/)).toBeNull()
  expect(screen.getByTestId('send-state')).toHaveAttribute('data-state', 'refused')
  const recorded = files.rejectedDraft()
  expect(recorded).toMatchObject({ draftId, transferIds: [transfer], text: note })
  expect(files.kept(session)).toMatchObject({ draftId, submittedActionId: null, submittedLocalId: null })
  expect(calls.receipts).not.toHaveBeenCalled()
  click(remove())
  await advance()
  await advance(SETTLE_MS + 1)
  expect(review()).toHaveTextContent('report.pdf')
  expect(within(review()).queryByRole('button', { name: 'Remove from phone' })).toBeNull()
  expect(read).toHaveBeenCalledTimes(1)
  click(back())
  await advance()
  await advance(SETTLE_MS + 1)
  click(local())
  await advance()
  await advance(SETTLE_MS + 1)
  expect(removeLocal).toHaveBeenCalledTimes(1)
  expect(end).toHaveBeenCalledTimes(1)
  expect(read).toHaveBeenCalledTimes(1)
  expect(files.kept(session).made).toBe(false)
  expect(files.rejectedDraft()).toEqual(recorded)
  expect(field).toHaveValue(note)
  expect(controls.submissions).toBe(1)
  controls.leaveNextSendUnconfirmed()
  await queue()
  expect(calls.Queue).toHaveBeenCalledTimes(2)
  expect(calls.Send).not.toHaveBeenCalled()
  const [text] = calls.Queue.mock.calls[1]
  expect(text).toMatchObject({ draft_id: null, text: note })
  expect(text).not.toHaveProperty('expected')
  expect(text).not.toHaveProperty('localId')
  expect(files.rejectionSteps).toEqual(['record', 'discard', 'review', 'remove'])
  expect(files.ended).toEqual([])
  expect(files.rejectedDraft()).toEqual(recorded)
  expect(controls.submissions).toBe(2)
})

for (const scope of ['older host', 'ordinary agent', 'inline', 'edit', 'other retry'] as const) {
  it('keeps the original advice on Queue for ' + scope, async () => {
    const { calls, controls, field } = await composer(scope !== 'inline', scope !== 'ordinary agent')
    const line = scope === 'older host' ? 'Update the host before sending a draft.' : 'Check this capability.'
    const error = {
      code: scope === 'older host' ? 'RESOURCE_UNAVAILABLE' : 'UNSUPPORTED_CAPABILITY',
      retry: scope === 'older host' || scope === 'other retry' ? 'transient' : 'configuration_change',
      message: line, line
    }
    if (scope === 'edit') calls.edit.mockRejectedValueOnce(error)
    else calls.Queue.mockRejectedValueOnce(error)
    await queue()
    expect(calls.Queue).toHaveBeenCalledTimes(scope === 'edit' ? 0 : 1)
    expect(document.querySelector('.toast .toast-text')?.textContent).toBe(line)
    expect(document.querySelector('.m-own-reason')?.textContent).toBe(line)
    expect(screen.queryByText(channelAdvice)).toBeNull()
    expect(field).toHaveValue(note)
    expect(calls.Send).not.toHaveBeenCalled()
    expect(controls.pairedUploads.ended).toEqual([])
  })
}
