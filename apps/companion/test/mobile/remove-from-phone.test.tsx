import { act, cleanup, fireEvent, render, screen, within } from '@testing-library/react'
import { afterEach, expect, it, vi } from 'vitest'

import { RECEIPT_READ_FIRST_MS } from '../../src/app/receipts'
import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { receivedFailure } from '../../src/host/tauri'
import { MobileApp } from '../../src/mobile/MobileApp'
import { removedWords } from '../../src/mobile/usePairedFiles'
import { SETTLE_MS } from '../../src/mobile/session/settle'
import { CHANGED_BEFORE_REMOVE } from '../../src/model/transfer-words'

const session = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const transfer = '8a7b6c50-22bb-4c3d-8e4f-000000000801'
const note = 'Check this report.'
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
const click = (target: HTMLElement) => fireEvent.click(target, { detail: 0 })
const REMOVED_WORDS = 'Removed from this phone. The computer keeps its copy.'
const WAITING_WORDS = 'Removed from this phone. The computer keeps its copy, and the prompt can still run.'
const CLEAR_OPEN_WORDS = 'Removed from this phone. This sent nothing to the computer, and the earlier Clear may have worked.'
const CLEAR_OPEN_WAITING_WORDS =
  'Removed from this phone. This sent nothing to the computer. The earlier Clear may have worked, and the prompt can still run.'
const RECONNECT_WORDS = 'Reconnect to the computer to remove this draft.'
const UNREAD_WORDS = 'This device could not keep the draft: Input/output error (os error 5)'

afterEach(() => {
  cleanup()
  vi.useRealTimers()
  localStorage.removeItem('kr.mobile.submissions')
  localStorage.removeItem('kr.mobile.processing')
  localStorage.removeItem('kr.mobile.run')
})

// The press sends nothing, so while a Clear that was sent earlier is pending or unconfirmed it cannot say that the
// computer still has the draft: that Clear may have ended it.
it('keeps the uncertainty of an earlier Clear in what a removal says', () => {
  expect(removedWords(false, false)).toBe(REMOVED_WORDS)
  expect(removedWords(false, true)).toBe(WAITING_WORDS)
  expect(removedWords(true, false)).toBe(CLEAR_OPEN_WORDS)
  expect(removedWords(true, true)).toBe(CLEAR_OPEN_WAITING_WORDS)
  for (const waits of [false, true]) expect(removedWords(true, waits)).not.toMatch(/keeps its copy/)
})

async function advance(ms = 0) {
  await act(async () => { await vi.advanceTimersByTimeAsync(ms) })
}

// A press that lets a marker go needs the device to keep the rows that hold its action, so the cases that do
// that run on the device's own storage.
async function composer(storage: Storage | null = null) {
  vi.useFakeTimers()
  const { port, controls } = fakeHost()
  controls.reachAsPhone({ rights: ['session.view', 'agent.prompt', 'files.upload'] })
  const files = controls.pairedUploads
  files.keep(session, file)
  const draftId = files.kept(session).draftId
  if (!draftId) throw new Error('Missing fixture draft')
  const end = vi.spyOn(port, 'draftEnd')
  const read = vi.spyOn(port, 'draftRead')
  const removeLocal = vi.spyOn(port, 'draftRemoveLocal')
  render(<AppProvider port={port}><MobileApp surface="android" storage={storage} /></AppProvider>)
  await advance()
  click(within(screen.getByRole('navigation', { name: 'Sections' })).getByRole('button', { name: 'Sessions' }))
  await advance()
  click(button(/Session 1\b/))
  await advance()
  click(screen.getByRole('tab', { name: 'Chat' }))
  await advance(SETTLE_MS + 1)
  const field = screen.getByRole('textbox', { name: 'Message this session' })
  expect(screen.getByTestId('upload-line')).toHaveTextContent('Added to this draft')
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
  return { controls, files, draftId, field, end, read, removeLocal, submit }
}

// The host's Clear is refused here because a prompt recorded the draft. The phone never settles that
// by its own reads: Clear is its own request, and Remove from phone is a separate press that asks the
// host for nothing.
for (const action of ['Send', 'Queue'] as const) {
  it('removes only the phone copy after a recorded refusal of ' + action, async () => {
    const { files, controls, draftId, field, end, read, removeLocal, submit } = await composer()
    files.refuseNextPrompt()
    await submit(action)
    expect(files.recorded(draftId)).toBe(true)
    const before = structuredClone(files.kept(session))
    expect(before.submittedActionId).toBeNull()
    const expected = { draftId, revision: before.revision, transferIds: [transfer] }
    const press = { opening: controls.standings.tokenOf(session), expected }
    click(remove())
    await advance()
    await advance(SETTLE_MS + 1)
    expect(end.mock.calls[0][2]).toStrictEqual(press)
    expect(read.mock.calls[0][2]).toStrictEqual(press)
    expect(review()).toHaveTextContent('report.pdf')
    // The review is for the host's Clear alone.
    expect(within(review()).getByRole('button', { name: 'Clear draft files' })).toBeEnabled()
    expect(within(review()).queryByRole('button', { name: 'Remove from phone' })).toBeNull()
    click(button('Back to draft'))
    await advance(SETTLE_MS + 1)
    expect(files.kept(session)).toEqual(before)
    expect(files.ended).toEqual([])
    expect(removeLocal).not.toHaveBeenCalled()

    const edited = action === 'Send' ? note : 'My later edit.'
    fireEvent.change(field, { target: { value: edited } })
    await advance(SETTLE_MS + 1)
    const choice = local()
    expect(choice).toBeEnabled()
    fireEvent.keyDown(choice, { key: ' ' })
    fireEvent.keyUp(choice, { key: ' ' })
    await advance()
    await advance(SETTLE_MS + 1)
    expect(removeLocal).toHaveBeenCalledTimes(1)
    expect(removeLocal.mock.calls[0]).toEqual([session, expected, null, end.mock.calls[0][3]])
    expect(end).toHaveBeenCalledTimes(1)
    expect(read).toHaveBeenCalledTimes(1)
    expect(files.kept(session).made).toBe(false)
    expect(files.recorded(draftId)).toBe(true)
    expect(files.ended).toEqual([])
    expect(screen.queryByTestId('m-upload')).toBeNull()
    expect(screen.queryByRole('button', { name: 'Remove from phone' })).toBeNull()
    expect(field).not.toHaveFocus()
    expect(field).toHaveValue(edited)
    expect(controls.submissions).toBe(1)
    // The prompt was refused: the press says only that the host keeps its copy.
    expect(screen.getAllByText(REMOVED_WORDS).length).toBeGreaterThan(0)
    expect(screen.queryByText(WAITING_WORDS)).toBeNull()
    expect(button('Send')).toBeEnabled()
    click(button('Send'))
    await advance()
    expect(controls.submissions).toBe(2)
    expect(controls.promptParams.at(-1)).toMatchObject({ draft_id: null, text: edited })
    expect(files.recorded(draftId)).toBe(true)
    expect(files.ended).toEqual([])
  })
}

it('keeps an ordinary unchanged conflict on the Clear path', async () => {
  const { controls, files, field, end, removeLocal } = await composer()
  const before = structuredClone(files.kept(session))
  const conflict = { code: 'DRAFT_CONFLICT', message: CHANGED_BEFORE_REMOVE }
  files.refuseNextEnd(conflict)
  click(remove())
  await advance()
  await advance(SETTLE_MS + 1)
  expect(within(review()).queryByRole('button', { name: 'Remove from phone' })).toBeNull()
  files.refuseNextEnd(conflict)
  click(button('Clear draft files'))
  await advance()
  expect(end).toHaveBeenCalledTimes(2)
  expect(removeLocal).not.toHaveBeenCalled()
  expect(files.kept(session)).toEqual(before)
  expect(field).toHaveValue(note)
  expect(controls.submissions).toBe(0)
})

it('keeps later files when the press goes stale before the phone copy is removed', async () => {
  const { files, submit, end, read, removeLocal, controls, field, draftId } = await composer()
  files.refuseNextPrompt()
  await submit('Send')
  click(remove())
  await advance()
  await advance(SETTLE_MS + 1)
  click(button('Back to draft'))
  await advance(SETTLE_MS + 1)
  const choice = local()
  fireEvent.keyDown(choice, { key: 'Enter' })
  files.keep(session, { ...file, transfer_id: '8a7b6c50-22bb-4c3d-8e4f-000000000802', original_file_name: 'later.pdf' })
  const changed = structuredClone(files.kept(session))
  fireEvent.keyUp(choice, { key: 'Enter' })
  await advance()
  expect(removeLocal).toHaveBeenCalledTimes(1)
  expect(end).toHaveBeenCalledTimes(1)
  expect(read).toHaveBeenCalledTimes(1)
  expect(files.kept(session)).toEqual(changed)
  expect(files.ended).toEqual([])
  expect(files.recorded(draftId)).toBe(true)
  expect(controls.submissions).toBe(1)
  expect(field).toHaveValue(note)
})

it('offers Remove from phone while a submitted prompt is unconfirmed, and asks the host nothing', async () => {
  const { files, submit, controls, end, read, removeLocal, field } = await composer(localStorage)
  controls.holdSendsAsReceived()
  await submit('Send')
  const before = structuredClone(files.kept(session))
  expect(before.submittedActionId).toBeTruthy()
  // The first press follows the send: the page has read the device's record of the prompt, so the press names the
  // marker, the native compare passes and the draft is gone. No earlier press and no reconnect is needed.
  expect(local()).toBeEnabled()
  click(local())
  await advance()
  await advance(SETTLE_MS + 1)
  expect(removeLocal).toHaveBeenCalledTimes(1)
  expect(removeLocal.mock.calls[0][2]).toBe(before.submittedActionId)
  expect(end).not.toHaveBeenCalled()
  expect(read).not.toHaveBeenCalled()
  expect(files.kept(session).made).toBe(false)
  expect(files.ended).toEqual([])
  expect(controls.submissions).toBe(1)
  expect(field).toHaveValue(note)
  // The prompt still waits on the host: the press says the host keeps its copy and the prompt can still run.
  expect(screen.getAllByText(WAITING_WORDS).length).toBeGreaterThan(0)
})

it('stays offered and says nothing is refused when the receipt of an unconfirmed prompt cannot be read', async () => {
  const { files, submit, controls, end, read, removeLocal, field } = await composer(localStorage)
  controls.leaveNextSendUnconfirmed()
  await submit('Send')
  const id = files.kept(session).submittedActionId
  if (!id) throw new Error('Missing unconfirmed prompt')
  controls.failNextReceiptRead(id)
  const reads = controls.readActions.length
  await advance(RECEIPT_READ_FIRST_MS * 4 + 1)
  expect(controls.readActions.length).toBeGreaterThan(reads)
  // A read that fails or is lost is not the host's word: no refusal is shown or implied.
  expect(screen.queryByText(/the host refused|refused by the host|^(one )?refused[.]/i)).toBeNull()
  expect(screen.queryByTestId('send-state')?.getAttribute('data-state')).not.toBe('refused')
  expect(field).toHaveValue(note)
  expect(local()).toBeEnabled()
  click(local())
  await advance()
  await advance(SETTLE_MS + 1)
  expect(removeLocal).toHaveBeenCalledTimes(1)
  expect(removeLocal.mock.calls[0][2]).toBe(id)
  expect(end).not.toHaveBeenCalled()
  expect(read).not.toHaveBeenCalled()
  expect(files.kept(session).made).toBe(false)
  expect(files.ended).toEqual([])
  expect(controls.submissions).toBe(1)
  expect(field).toHaveValue(note)
})

// A Clear whose answer was lost may have worked, and the removal sends nothing: through the page, the words of a
// removal that follows such a Clear say so and keep the waiting prompt's words.
it('says the earlier Clear may have worked when a removal follows a Clear whose answer was lost', async () => {
  const { files, submit, controls, end, removeLocal } = await composer(localStorage)
  controls.holdSendsAsReceived()
  await submit('Send')
  end.mockRejectedValueOnce(receivedFailure({
    code: 'OUTCOME_UNKNOWN', retry: 'outcome_unknown', user_action: 'none', message: 'private failure'
  }))
  click(remove())
  await advance()
  await advance(SETTLE_MS + 1)
  expect(end).toHaveBeenCalledTimes(1)
  expect(local()).toBeEnabled()
  click(local())
  await advance()
  await advance(SETTLE_MS + 1)
  expect(removeLocal).toHaveBeenCalledTimes(1)
  expect(files.kept(session).made).toBe(false)
  expect(screen.getAllByText(CLEAR_OPEN_WAITING_WORDS).length).toBeGreaterThan(0)
  expect(screen.queryByText(WAITING_WORDS)).toBeNull()
  expect(screen.queryByText(REMOVED_WORDS)).toBeNull()
})

// The offer comes from the row that names the draft: the host keeps such a draft and refuses to clear it, so no
// Clear press, review or refused answer comes first.
it('offers Remove from phone at once for a draft that a refused prompt named', async () => {
  const { files, submit, end, read, removeLocal, controls, field, draftId } = await composer()
  files.refuseNextPrompt()
  await submit('Send')
  expect(files.recorded(draftId)).toBe(true)
  expect(local()).toBeEnabled()
  expect(end).not.toHaveBeenCalled()
  expect(read).not.toHaveBeenCalled()
  click(local())
  await advance()
  await advance(SETTLE_MS + 1)
  expect(removeLocal).toHaveBeenCalledTimes(1)
  expect(end).not.toHaveBeenCalled()
  expect(read).not.toHaveBeenCalled()
  expect(files.kept(session).made).toBe(false)
  expect(files.recorded(draftId)).toBe(true)
  expect(files.ended).toEqual([])
  expect(controls.submissions).toBe(1)
  expect(field).toHaveValue(note)
})

// A prompt that the host performed at once leaves no draft of its own on the host: the row that names the draft ties
// nothing, so no offer stands and no press can say that something was removed.
it('offers no Remove from phone after the host performed a file prompt at once', async () => {
  const { files, controls, end, read, removeLocal, draftId } = await composer()
  expect(button('Send')).toBeEnabled()
  click(button('Send'))
  await advance()
  await advance(SETTLE_MS + 1)
  expect(controls.submissions).toBe(1)
  expect(controls.promptParams[0]).toMatchObject({ draft_id: draftId, text: null })
  expect(files.recorded(draftId)).toBe(true)
  expect(files.kept(session).made).toBe(false)
  expect(screen.queryByRole('button', { name: 'Remove from phone' })).toBeNull()
  expect(screen.queryByText(REMOVED_WORDS)).toBeNull()
  expect(removeLocal).not.toHaveBeenCalled()
  expect(end).not.toHaveBeenCalled()
  expect(read).not.toHaveBeenCalled()
})

it('says why a Remove from phone press does nothing while the computer is out of contact', async () => {
  const { files, submit, end, read, removeLocal, controls } = await composer()
  controls.holdSendsAsReceived()
  await submit('Send')
  expect(local()).toBeEnabled()
  // The page read the marker's action after the send, so the draft's own state gives the offer and it stays when
  // contact is lost.
  act(() => { controls.setConnected(false) })
  await advance(SETTLE_MS + 1)
  expect(local()).toBeEnabled()
  click(local())
  await advance()
  expect(screen.getAllByText(RECONNECT_WORDS).length).toBeGreaterThan(0)
  expect(removeLocal).not.toHaveBeenCalled()
  expect(end).not.toHaveBeenCalled()
  expect(read).not.toHaveBeenCalled()
  expect(files.kept(session).made).toBe(true)
})

// An offer that only a prompt of the phone gives needs the host as one the phone is paired with: out of contact it
// goes, and it returns with contact.
it('withdraws an offer that only a refused prompt gives while the computer is out of contact', async () => {
  const { files, submit, controls } = await composer()
  files.refuseNextPrompt()
  await submit('Send')
  expect(local()).toBeEnabled()
  act(() => { controls.setConnected(false) })
  await advance(SETTLE_MS + 1)
  expect(screen.queryByRole('button', { name: 'Remove from phone' })).toBeNull()
  act(() => { controls.setConnected(true) })
  await advance(SETTLE_MS + 1)
  await advance(SETTLE_MS + 1)
  expect(local()).toBeEnabled()
})

it('says nothing of the answer to a Remove from phone press that an account change overtakes', async () => {
  const { files, submit, controls, end, read, removeLocal } = await composer(localStorage)
  controls.holdSendsAsReceived()
  await submit('Send')
  let answer: () => void = () => undefined
  removeLocal.mockImplementationOnce(() => new Promise<void>((resolve) => { answer = resolve }))
  click(local())
  await advance()
  expect(removeLocal).toHaveBeenCalledTimes(1)
  act(() => {
    controls.account.set({
      state: 'signed_in', email: null, name: null, usage_readable: false, machines_readable: false,
      generation: 'next', mark: 'other', outcome: null
    })
  })
  await act(async () => {
    answer()
    await vi.advanceTimersByTimeAsync(SETTLE_MS + 1)
  })
  // The answer belongs to the earlier account: the page says nothing about it and asks nothing more.
  expect(screen.queryByText(CHANGED_BEFORE_REMOVE)).toBeNull()
  expect(screen.queryByText('Could not remove the draft from this phone.')).toBeNull()
  expect(screen.queryByText(REMOVED_WORDS)).toBeNull()
  expect(screen.queryByText(WAITING_WORDS)).toBeNull()
  expect(removeLocal).toHaveBeenCalledTimes(1)
  expect(end).not.toHaveBeenCalled()
  expect(read).not.toHaveBeenCalled()
  expect(controls.submissions).toBe(1)
  expect(files.ended).toEqual([])
})

// The application fails the press where it cannot read a record of the draft, because the file may still be on the
// phone: the page keeps the cards and the offer, and says the failure instead of that the draft was removed.
it('keeps the cards and says the failure when the application cannot remove the phone copy', async () => {
  const { files, submit, controls, end, read, removeLocal, field, draftId } = await composer()
  files.refuseNextPrompt()
  await submit('Send')
  expect(local()).toBeEnabled()
  const before = structuredClone(files.kept(session))
  removeLocal.mockRejectedValueOnce(receivedFailure({
    code: 'RESOURCE_UNAVAILABLE', retry: 'transient', user_action: 'none',
    message: 'this device could not keep the draft: Input/output error (os error 5)'
  }))
  click(local())
  await advance()
  await advance(SETTLE_MS + 1)
  expect(removeLocal).toHaveBeenCalledTimes(1)
  expect(screen.getAllByText(UNREAD_WORDS).length).toBeGreaterThan(0)
  expect(screen.queryByText(REMOVED_WORDS)).toBeNull()
  expect(screen.queryByText(WAITING_WORDS)).toBeNull()
  expect(screen.getAllByTestId('m-upload')).toHaveLength(1)
  expect(remove()).toBeEnabled()
  expect(local()).toBeEnabled()
  expect(files.kept(session)).toEqual(before)
  expect(files.kept(session).made).toBe(true)
  expect(files.recorded(draftId)).toBe(true)
  expect(files.ended).toEqual([])
  expect(end).not.toHaveBeenCalled()
  expect(read).not.toHaveBeenCalled()
  expect(controls.submissions).toBe(1)
  expect(field).toHaveValue(note)
})
