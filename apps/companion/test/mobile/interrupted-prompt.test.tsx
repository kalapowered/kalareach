import type { Receipt } from '@kalareach/protocol'
import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, expect, it, vi } from 'vitest'

import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { MobileApp } from '../../src/mobile/MobileApp'
import { restore } from '../../src/mobile/model/lifecycle'
import { deviceStore, readRecord, SUBMISSIONS_KEY, writeRecord } from '../../src/mobile/model/store'
import { type Submission, awaitsHost } from '../../src/model/receipts'
import { openRow } from './open-row'

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const FILE = '8a7b6c50-22bb-4c3d-8e4f-000000000801'
const STAGED = '8a7b6c50-22bb-4c3d-8e4f-000000000902'
const NOTE = 'Check this report.'
const WARNING = 'The earlier prompt is unconfirmed. Sending again could run it twice.'
const UNCONFIRMED_WORDS = 'The computer has not answered the earlier prompt. The draft stays on this phone.'
const NOT_SAVED_WORDS = 'This phone could not save the earlier prompt. The draft stays on this phone.'
const field = () => screen.getByRole('textbox', { name: 'Message this session' })
const send = () => screen.getByRole('button', { name: 'Send' })
const retry = () => screen.queryByTestId('composer-send-anyway')
const review = () => screen.queryByRole('button', { name: 'Review earlier prompt' })

afterEach(() => {
  cleanup()
  vi.restoreAllMocks()
  localStorage.removeItem(SUBMISSIONS_KEY)
  localStorage.removeItem('kr.mobile.processing')
  localStorage.removeItem('kr.mobile.run')
})

function saved() {
  const record = readRecord<Submission[]>(deviceStore(localStorage), SUBMISSIONS_KEY)
  if (record.kind !== 'read' || record.value.length !== 1) throw new Error('Expected one durable submission')
  return record.value[0]
}

type Boundary = 'before write' | 'after write' | 'known ID'

async function interrupt(boundary: Boundary, applied: boolean, legacy = false) {
  const { controls, port } = fakeHost()
  controls.reachAsPhone({ rights: ['session.view', 'agent.prompt', 'files.upload'] })
  const files = controls.pairedUploads
  files.keep(SESSION, {
    transfer_id: FILE, environment_id: '3f1a2c40-11aa-4b2c-9d3e-000000000001',
    original_file_name: 'report.pdf', byte_len: '1024', content_digest: 'a'.repeat(43), session_id: SESSION,
    declared_media_type: 'application/pdf', presented_as_image: false, preview: null,
    published_at_ms: '1', expires_at_ms: '4102444800000', submitted: false
  })
  const mount = async (expectFile = true) => {
    const person = userEvent.setup()
    render(<AppProvider port={port} uploadPollMs={10}><MobileApp surface="ios" storage={localStorage} /></AppProvider>)
    await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
    await openRow(person)
    if (expectFile) await waitFor(() => expect(screen.getByTestId('m-upload')).toHaveTextContent('report.pdf'))
    return person
  }
  const person = await mount()
  await waitFor(() => expect(screen.getByTestId('upload-line')).toHaveTextContent('Added to this draft'))
  await person.type(field(), NOTE)
  await waitFor(() => expect(send()).toBeEnabled())
  const submit = vi.spyOn(port, 'composerSubmit')
  const record = files.capturePrompt.bind(files)
  const capture = vi.spyOn(files, 'capturePrompt')
  // An earlier release did not record the local press ID alongside the action.
  if (legacy) capture.mockImplementationOnce((session, draft, action) => record(session, draft, action))
  const writes = boundary === 'before write' ? 0 : 1
  const queue = vi.spyOn(port, 'composerQueue')

  if (!writes) {
    // Publish the real fixture marker, then stop before the fake worker receives anything.
    submit.mockImplementationOnce((request) => {
      if (!request.draft_id) throw new Error('Expected the paired file draft')
      files.checkPrompt(SESSION, request.draft_id, request.expected)
      files.capturePrompt(SESSION, request.draft_id, STAGED, request.localId)
      return new Promise<never>(() => undefined)
    })
  } else if (!applied) {
    // An applied send uses the worker's normal answer. The other sends leave an unknown receipt.
    controls.leaveNextSendUnconfirmed()
  }
  const held = boundary === 'after write' ? controls.holdMutation() : null
  await person.click(send())
  await waitFor(() => expect(capture).toHaveBeenCalledTimes(1))
  const marker = files.kept(SESSION)
  const id = marker.submittedActionId
  if (!id) throw new Error('Missing native action ID')
  const pressed = submit.mock.calls[0]?.[0].localId
  expect(pressed).toMatch('local:' + SESSION + ':')
  expect(capture.mock.calls[0]).toEqual([SESSION, marker.draftId, id, pressed])
  expect(marker.submittedLocalId).toBe(legacy ? null : pressed)
  expect(marker.attachments).toMatchObject([{ handle: { transfer_id: FILE } }])
  if (!writes) expect(id).toBe(STAGED)
  if (held) expect(held.count).toBe(1)
  const known = boundary === 'known ID'
  if (known) await waitFor(() => expect(controls.readActions).toContain(id))
  else expect(controls.readActions).toEqual([])
  const [note] = controls.drafts.all()
  const identity = {
    text: NOTE, actionId: known ? id : null, storedDraftId: note.id, shown: { files: true, queued: false },
    pairedDraft: { noteId: note.id, draftId: marker.draftId, revision: marker.revision, transferIds: [FILE] }
  }
  await waitFor(() => expect(saved()).toMatchObject({ ...identity, state: known ? 'unknown' : 'queued' }))
  const row = saved()
  expect(row.localId).toBe(pressed)
  const opening = controls.standings.tokenOf(SESSION)
  expect(row.opening).toBe(opening)
  cleanup()

  // Never manufacture a WebView record or release a reply into the old app.
  const preserved = (retired = false) => {
    const submissions = restore(deviceStore(localStorage)).submissions
    expect(submissions).toMatchObject([{ ...identity, localId: row.localId, state: 'unknown' }])
    expect(awaitsHost(submissions[0])).toBe(true)
    expect(controls.drafts.all()).toMatchObject([{ id: note.id, sessionId: SESSION, text: NOTE }])
    if (retired) {
      expect(files.kept(SESSION)).toMatchObject({ made: false, submittedActionId: null, attachments: [] })
    } else expect(files.kept(SESSION)).toEqual(marker)
    expect(files.ended).toEqual([])
    expect(files.texts).toEqual([{ sessionId: SESSION, text: NOTE }])
    expect(submit).toHaveBeenCalledTimes(1)
    expect(queue).not.toHaveBeenCalled()
    expect(capture).toHaveBeenCalledTimes(1)
    expect(controls.submissions).toBe(writes)
    expect(controls.promptParams).toHaveLength(writes)
    expect(controls.queuedParams).toEqual([])
    expect(controls.interrupts).toBe(0)
    expect(controls.terminalViews).toEqual([])
    expect(controls.launches).toEqual([])
  }
  preserved()
  return { controls, port, mount, preserved, id, opening, submit, queue, capture }
}

for (const [boundary, lookup] of [
  ['before write', 'missing'],
  ['after write', 'failed'],
  ['after write', 'unknown'],
  ['known ID', 'failed'],
  ['known ID', 'unknown'],
  ['before write', 'missing twice'],
  ['after write', 'applied']
] as const) {
  it('restores the file prompt (' + boundary + ', lookup ' + lookup + ')', async () => {
    const applied = lookup === 'applied'
    const repeat = lookup === 'missing twice'
    const { controls, port, mount, preserved, id, opening } = await interrupt(boundary, applied, applied)
    const original = port.actionRead.bind(port)
    const retire = vi.spyOn(controls.pairedUploads, 'settlePrompt')
    // Let the restored WebView see the original marker before the worker retires its files.
    let resume = () => {}
    const gate = new Promise<void>(resolve => { resume = resolve })
    const outcomes: string[] = []
    const errors: unknown[] = []
    const read = vi.spyOn(port, 'actionRead').mockImplementation(async (...args) => {
      if (lookup === 'failed') {
        outcomes.push('failed')
        throw new Error('Receipt unavailable')
      }
      try {
        if (applied) await gate
        const result = await original(...args)
        outcomes.push(result.receipt.state)
        return result
      } catch (error) {
        errors.push(error)
        outcomes.push('missing')
        throw error
      }
    })
    const person = await mount()
    const current = controls.standings.tokenOf(SESSION)
    expect(current).toBeTruthy()
    expect(current).not.toBe(opening)
    if (applied) {
      await waitFor(() => expect(read).toHaveBeenCalledTimes(1))
      preserved()
      await act(async () => { resume(); await gate })
      await waitFor(() => expect(retire).toHaveBeenCalledWith(SESSION, id, true))
      await waitFor(() => expect(screen.queryByTestId('m-upload')).toBeNull())
      expect(controls.readActions).toEqual([id])
    }
    const result = repeat ? 'missing' : lookup
    await waitFor(() => expect(outcomes).toContain(result))
    await act(async () => { await Promise.resolve() })
    if (repeat) {
      expect(outcomes).toEqual(['missing'])
      expect(send()).toBeDisabled()
      expect(retry()).toBeNull()
      preserved()
      await person.click(screen.getByRole('button', { name: 'Check again' }))
      await waitFor(() => expect(outcomes).toEqual(['missing', 'missing']))
      expect(controls.readActions).toEqual([id, id])
      expect(errors).toMatchObject([{ code: 'INVALID_ARGUMENT' }, { code: 'INVALID_ARGUMENT' }])
      expect(screen.getByRole('button', { name: 'Check again' })).toBeEnabled()
    }
    if (lookup === 'missing') expect(errors[0]).toMatchObject({ code: 'INVALID_ARGUMENT' })
    expect(outcomes.every(outcome => outcome === result)).toBe(true)
    for (const [params, token] of read.mock.calls) {
      expect(params).toEqual({ session_id: SESSION, action_id: id })
      expect(token).toBe(current)
    }
    expect(field()).toHaveValue(NOTE)
    preserved(applied)
    const release = retry()
    const enabledRetry = release !== null && !release.hasAttribute('disabled')
    const button = review()
    const available = !!button && !button.hasAttribute('disabled')
    const warning = repeat ? screen.queryAllByRole('status').find(item => item.textContent === WARNING) : undefined
    console.log('INTERRUPTED8649', JSON.stringify({
      boundary, lookup, outcomes, writes: controls.submissions, review: available, enabledRetry,
      check: !!screen.queryByRole('button', { name: 'Check again' }),
      ...(applied || repeat ? {
        retired: retire.mock.calls.length, retryOffered: !!release, sendEnabled: !send().hasAttribute('disabled'),
        warning: !!warning
      } : {})
    }))
    expect(send(), 'The original note must stay on hold').toBeDisabled()
    if (boundary === 'known ID') {
      expect(enabledRetry, 'Retry needs a verified unknown receipt').toBe(lookup === 'unknown')
      if (lookup === 'unknown') expect(button).toBeNull()
    } else {
      expect(enabledRetry, 'An interrupted row has no verified action ID').toBe(false)
      if (applied || repeat) {
        expect(release, 'An unlinked action must not offer retry').toBeNull()
        expect(screen.queryByRole('button', { name: /I checked.*send anyway/i })).toBeNull()
      }
      expect(available, 'Missing Review earlier prompt for the interrupted row').toBe(true)
      if (repeat) expect(warning).toBeVisible()
      if (!button) throw new Error('Missing review button')
      await person.click(button)
      const dialog = await screen.findByRole('dialog', { name: 'Review earlier prompt' })
      const back = within(dialog).getByRole('button', { name: 'Back to draft' })
      preserved(applied)
      await person.click(back)
      await waitFor(() => expect(dialog).not.toBeInTheDocument())
      expect(field()).toHaveValue(NOTE)
      if (applied) expect(screen.queryByTestId('m-upload')).toBeNull()
      else expect(screen.getByTestId('m-upload')).toHaveTextContent('report.pdf')
      expect(send()).toBeDisabled()
      preserved(applied)
    }
  }, 20_000)
}

async function confirmDiscard(person?: ReturnType<typeof userEvent.setup>) {
  const question = screen.getByRole('alertdialog', { name: 'Discard new message?' })
  const discard = within(question).getByRole('button', { name: 'Discard' })
  await waitFor(() => expect(discard).toBeEnabled(), { timeout: 2500 })
  if (person) await person.click(discard)
  else fireEvent.click(discard, { detail: 0 })
}

async function openNew(person: ReturnType<typeof userEvent.setup>) {
  await person.click(await screen.findByRole('button', { name: 'Review earlier prompt' }, { timeout: 2500 }))
  const modal = await screen.findByRole('dialog', { name: 'Review earlier prompt' })
  await person.click(within(modal).getByRole('button', { name: 'Write a new message' }))
  const editor = await within(modal).findByRole('textbox', { name: 'New message' })
  expect(editor).toHaveFocus()
  const submit = within(modal).getByRole('button', { name: 'Send new message' })
  expect(editor).toHaveValue('')
  expect(submit).toBeDisabled()
  return { modal, editor, submit }
}

it('starts only the distinct inline request after a review with no receipt', async () => {
  const { controls, mount, id, preserved } = await interrupt('before write', false)
  const person = await mount()
  const [original] = restore(deviceStore(localStorage)).submissions
  const { editor, submit, modal } = await openNew(person)
  await person.type(editor, ' ' + NOTE + ' ')
  expect(submit).toBeDisabled()
  await person.click(submit)
  preserved(false)
  await person.clear(editor)
  await person.type(editor, 'Read the log.')
  expect(submit).toBeEnabled()
  await person.click(submit)
  await waitFor(() => expect(controls.submissions).toBe(1), { timeout: 2500 })
  expect(controls.promptParams).toMatchObject([{ draft_id: null, text: 'Read the log.' }])
  expect(controls.queuedParams).toEqual([])
  expect(controls.pairedUploads.texts).toHaveLength(1)
  expect(controls.pairedUploads.ended).toEqual([])
  expect(controls.pairedUploads.kept(SESSION).submittedActionId).toBe(id)
  await waitFor(() => expect(restore(deviceStore(localStorage)).submissions).toHaveLength(1))
  expect(restore(deviceStore(localStorage)).submissions).toEqual([original])
  expect(saved()).toMatchObject({ localId: original.localId, actionId: null, state: 'unknown' })
  await waitFor(() => expect(screen.getByTestId('send-state')).toHaveTextContent('Applied'))
  expect(field()).toHaveValue(NOTE)
  expect(controls.drafts.all().map(note => note.text)).toEqual([NOTE])
  expect(send()).toBeDisabled()
  await waitFor(() => expect(modal).not.toBeInTheDocument())
  const second = await openNew(person)
  await person.type(second.editor, 'Read the log.')
  expect(second.submit).toBeEnabled()
  expect(controls.submissions).toBe(1)
}, 20000)

it('keeps the old note on Back, departure and restart from the new message', async () => {
  const { mount, preserved } = await interrupt('before write', false)
  const person = await mount()
  const { modal, editor } = await openNew(person)
  await person.type(editor, 'A separate draft')
  await person.click(within(modal).getByRole('button', { name: 'Back to draft' }))
  await confirmDiscard(person)
  await waitFor(() => expect(modal).not.toBeInTheDocument())
  expect(field()).toHaveValue(NOTE)
  preserved(false)
  await person.click(screen.getByRole('button', { name: /^Back to sessions/ }))
  await openRow(person)
  const reopened = await openNew(person)
  await person.type(reopened.editor, 'Not sent')
  cleanup()
  const next = await mount()
  expect(field()).toHaveValue(NOTE)
  await openNew(next)
  preserved(false)
}, 30000)

it('withdraws the new message when the explicit receipt check returns pending', async () => {
  const { controls, mount, preserved } = await interrupt('after write', false)
  controls.readReceiptsAs('unknown')
  const person = await mount()
  const { editor, submit, modal } = await openNew(person)
  await person.type(editor, 'Read the log.')
  expect(submit).toBeEnabled()
  controls.readReceiptsAs('accepted')
  await person.click(submit)
  expect(await within(modal).findByText('The host is still processing the earlier prompt.')).toBeVisible()
  expect(editor).toHaveValue('Read the log.')
  expect(submit).toBeDisabled()
  await person.click(within(modal).getByRole('button', { name: 'Back to draft' }))
  await confirmDiscard(person)
  await waitFor(() => expect(modal).not.toBeInTheDocument(), { timeout: 3000 })
  expect(screen.getByText('The host is still processing the earlier prompt.')).toBeVisible()
  expect(review()).toBeNull()
  expect(send()).toBeDisabled()
  preserved(false)
}, 20000)

it('does not send an edited new message from an earlier press during the lookup', async () => {
  const { port, mount, preserved } = await interrupt('before write', false)
  const person = await mount()
  const { editor, submit } = await openNew(person)
  await person.type(editor, 'First request')
  let finish = () => {}
  const pause = new Promise<void>(resolve => { finish = resolve })
  const lookup = vi.spyOn(port, 'actionRead').mockImplementationOnce(async () => {
    await pause
    throw new Error('Receipt unavailable')
  })
  await person.click(submit)
  await waitFor(() => expect(lookup).toHaveBeenCalled(), { timeout: 2500 })
  await person.type(editor, ' changed')
  await act(async () => { finish(); await pause })
  expect(editor).toHaveValue('First request changed')
  expect(screen.getByText('The message changed. Nothing was sent.')).toBeVisible()
  expect(submit).toBeEnabled()
  preserved(false)
}, 20000)

it('keeps the interrupted note when the earlier action is applied during review', async () => {
  const { controls, mount, preserved } = await interrupt('after write', false, true)
  const person = await mount()
  const { editor, submit, modal } = await openNew(person)
  await person.type(editor, 'Start a separate task.')
  controls.readReceiptsAs('applied')
  await person.click(submit)
  expect(await within(modal).findByText('The host applied the earlier prompt.')).toBeVisible()
  expect(editor).toHaveValue('Start a separate task.')
  expect(submit).toBeDisabled()
  await person.click(within(modal).getByRole('button', { name: 'Back to draft' }))
  await confirmDiscard(person)
  await waitFor(() => expect(modal).not.toBeInTheDocument(), { timeout: 3000 })
  await waitFor(() => expect(screen.queryByTestId('m-upload')).toBeNull())
  expect(field()).toHaveValue(NOTE)
  expect(send()).toBeDisabled()
  expect(retry()).toBeNull()
  preserved(true)
}, 20000)

it('keeps internal spaces and a refused new message separate from the original', async () => {
  const { controls, mount, port, id } = await interrupt('before write', false)
  const person = await mount()
  const { editor, submit } = await openNew(person)
  await person.type(editor, NOTE + '{Enter}')
  expect(submit).toBeDisabled()
  await person.clear(editor)
  const text = 'Check  this report.'
  await person.type(editor, text)
  expect(submit).toBeEnabled()
  const newSubmit = vi.spyOn(port, 'composerSubmit')
  newSubmit.mockRejectedValueOnce(new Error('The new request was refused.'))
  await person.click(submit)
  await waitFor(() => expect(screen.getByTestId('send-state')).toHaveTextContent('Refused by the host'))
  expect(screen.getByText('The new request was refused.', { selector: '.m-own-reason' })).toBeVisible()
  expect(newSubmit.mock.calls.at(-1)?.[0]).toMatchObject({ draft_id: null, text })
  expect(controls.pairedUploads.kept(SESSION).submittedActionId).toBe(id)
  expect(controls.submissions).toBe(0)
  expect(field()).toHaveValue(NOTE)
  expect(send()).toBeDisabled()
  expect(saved().actionId).toBeNull()
}, 20000)

it('requires another new-message press after an edit and undo during the read', async () => {
  const { port, mount, preserved } = await interrupt('before write', false)
  const person = await mount()
  const { editor, submit } = await openNew(person)
  await person.type(editor, 'First request')
  let finish = () => {}
  const gate = new Promise<void>(resolve => { finish = resolve })
  const lookup = vi.spyOn(port, 'actionRead').mockImplementationOnce(async () => {
    await gate
    throw new Error('No result')
  })
  await person.click(submit)
  await waitFor(() => expect(lookup).toHaveBeenCalled())
  await person.type(editor, 'x{Backspace}')
  await act(async () => { finish(); await gate })
  expect(editor).toHaveValue('First request')
  expect(screen.getByText('The message changed. Nothing was sent.')).toBeVisible()
  expect(submit).toBeEnabled()
  preserved(false)
}, 20000)

it('ignores a failed check after Back and a new review of the same text', async () => {
  const { port, mount, preserved } = await interrupt('before write', false)
  const person = await mount()
  const { modal, editor, submit } = await openNew(person)
  await person.type(editor, 'First request')
  let finish = () => {}
  const gate = new Promise<void>(resolve => { finish = resolve })
  const lookup = vi.spyOn(port, 'actionRead').mockImplementationOnce(async () => {
    await gate
    throw new Error('No result')
  })
  await person.click(submit)
  await waitFor(() => expect(lookup).toHaveBeenCalled())
  await person.click(within(modal).getByRole('button', { name: 'Back to draft' }))
  await confirmDiscard(person)
  await waitFor(() => expect(modal).not.toBeInTheDocument())
  preserved(false)
  const next = await openNew(person)
  await person.type(next.editor, 'First request')
  await act(async () => { finish(); await gate })
  preserved(false)
  expect(next.editor).toHaveValue('First request')
  expect(next.submit).toBeEnabled()
  expect(screen.queryByText('The message changed. Nothing was sent.')).toBeNull()
}, 20000)

it('opens and closes the review editor with assistive clicks and keeps text input native', async () => {
  const { mount, preserved } = await interrupt('before write', false)
  const person = await mount()
  const earlier = await screen.findByRole('button', { name: 'Review earlier prompt' }, { timeout: 2500 })
  fireEvent.click(earlier, { detail: 0 })
  const modal = await screen.findByRole('dialog', { name: 'Review earlier prompt' })
  const back = within(modal).getByRole('button', { name: 'Back to draft' })
  expect(back).toHaveFocus()
  const write = within(modal).getByRole('button', { name: 'Write a new message' })
  fireEvent.click(write, { detail: 0 })
  const editor = await within(modal).findByRole('textbox', { name: 'New message' })
  expect(editor).toHaveFocus()
  expect(fireEvent.mouseDown(editor, { button: 0 })).toBe(true)
  fireEvent.mouseUp(editor, { button: 0 })
  await person.type(editor, 'A separate note')
  expect(editor).toHaveValue('A separate note')
  expect(within(modal).getByRole('button', { name: 'Send new message' })).toBeEnabled()
  fireEvent.click(back, { detail: 0 })
  await confirmDiscard()
  await waitFor(() => expect(modal).not.toBeInTheDocument())
  expect(document.querySelector('.ms-composer-line')).toHaveFocus()
  expect(field()).toHaveValue(NOTE)
  preserved(false)
}, 20000)

it('keeps Back focused through a cancelled Write and opens only after the next tap', async () => {
  const { mount, preserved } = await interrupt('before write', false)
  const person = await mount()
  await person.click(await screen.findByRole('button', { name: 'Review earlier prompt' }, { timeout: 2500 }))
  const modal = await screen.findByRole('dialog', { name: 'Review earlier prompt' })
  const back = within(modal).getByRole('button', { name: 'Back to draft' })
  const write = within(modal).getByRole('button', { name: 'Write a new message' })
  const editor = () => within(modal).queryByRole('textbox', { name: 'New message' })
  const touch = { pointerId: 7, button: 0, isPrimary: true, pointerType: 'touch', clientX: 0, clientY: 0 }
  fireEvent.pointerDown(write, touch)
  fireEvent.pointerCancel(write, touch)
  fireEvent.pointerUp(write, touch)
  fireEvent.click(write, { detail: 1 })
  expect(back).toHaveFocus()
  expect(editor()).toBeNull()
  fireEvent.pointerDown(write, touch)
  fireEvent.pointerUp(write, touch)
  expect(editor()).toBeNull()
  expect(fireEvent.mouseDown(write, { button: 0 })).toBe(false)
  fireEvent.mouseUp(write, { button: 0 })
  expect(back).toHaveFocus()
  fireEvent.click(write, { detail: 1 })
  await waitFor(() => expect(editor()).toHaveFocus())
  expect(fireEvent.mouseDown(back, { button: 0 })).toBe(false)
  fireEvent.mouseUp(back, { button: 0 })
  fireEvent.click(back, { detail: 1 })
  await waitFor(() => expect(modal).not.toBeInTheDocument())
  expect(document.querySelector('.ms-composer-line')).toHaveFocus()
  preserved(false)
}, 20000)

for (const outcome of ['applied', 'refused'] as const) {
  it('recognises the original press on an interrupted ' + outcome + ' prompt', async () => {
    const { id, controls, mount } = await interrupt('after write', false)
    const [old] = restore(deviceStore(localStorage)).submissions
    expect(old.actionId).toBeNull()
    expect(controls.pairedUploads.kept(SESSION).submittedLocalId).toBe(old.localId)
    controls.readReceiptsAs(outcome)
    await mount(outcome !== 'applied')
    await waitFor(() => expect(controls.readActions).toContain(id), { timeout: 4000 })
    await waitFor(() => expect(restore(deviceStore(localStorage)).submissions).toHaveLength(0), { timeout: 4000 })
    expect(screen.getByTestId('send-state')).toHaveTextContent(outcome === 'applied' ? 'Applied' : 'Refused by the host')
    expect(review()).toBeNull()
    expect(retry()).toBeNull()
    expect(controls.submissions).toBe(1)
    expect(controls.queuedParams).toEqual([])
    expect(controls.pairedUploads.ended).toEqual([])
    if (outcome === 'applied') {
      await waitFor(() => expect(field()).toHaveValue(''), { timeout: 4000 })
      expect(controls.pairedUploads.kept(SESSION).made).toBe(false)
    } else {
      expect(field()).toHaveValue(NOTE)
      await waitFor(() => expect(send()).toBeEnabled(), { timeout: 4000 })
    }
  }, 20000)
}

for (const result of ['applied', 'refused', 'unknown'] as const) {
  it('learns a released row outcome without claiming the note on ' + result, async () => {
    const { controls, mount, port, id } = await interrupt('known ID', false)
    const files = controls.pairedUploads
    files.settlePrompt(SESSION, id, false)
    const store = deviceStore(localStorage)
    const old = saved()
    writeRecord(store, SUBMISSIONS_KEY, [{ ...old, shown: undefined, pairedDraft: undefined }])
    controls.readReceiptsAs(result)
    const read = vi.spyOn(port, 'actionRead')
    await mount()
    await waitFor(() => expect(read.mock.calls.some(call => call[2] === undefined)).toBe(true))
    expect(read.mock.calls[0]?.[2]).toBe('pairedDraft')
    expect(read.mock.calls.every(([params]) => params.action_id === id)).toBe(true)
    if (result === 'unknown') {
      await waitFor(() => expect(retry()).toBeEnabled())
    } else {
      await waitFor(() => expect(restore(store).submissions).toHaveLength(0))
      expect(screen.getByTestId('send-state')).toHaveTextContent(result === 'applied' ? 'Applied' : 'Refused by the host')
    }
    expect(field()).toHaveValue(NOTE)
    expect(controls.drafts.all().map(note => [note.id, note.text])).toEqual([[old.storedDraftId, NOTE]])
    expect(files.ended).toEqual([])
    expect(controls.submissions).toBe(1)
    expect(controls.queuedParams).toEqual([])
  }, 20000)
}

for (const mismatch of ['press', 'ambiguous press', 'revision', 'file', 'target'] as const) {
  it('keeps an interrupted row separate when the proof mismatches its ' + mismatch, async () => {
    const { controls, mount, id } = await interrupt('after write', false)
    const store = deviceStore(localStorage)
    const row = saved()
    if (!row.pairedDraft || !row.sentTo) throw new Error('Missing original prompt')
    const other = '8a7b6c50-22bb-4c3d-8e4f-000000000998'
    const changed = mismatch === 'press' ? { ...row, localId: 'local:' + SESSION + ':' + other }
      : mismatch === 'revision' ? { ...row, pairedDraft: { ...row.pairedDraft, revision: '99' } }
      : mismatch === 'file' ? { ...row, pairedDraft: { ...row.pairedDraft, transferIds: [other] } }
      : mismatch === 'target' ? { ...row, sentTo: { ...row.sentTo, applicationInstanceId: other } }
      : row
    writeRecord(store, SUBMISSIONS_KEY, mismatch === 'ambiguous press' ? [row, row] : [changed])
    const retained = restore(store).submissions
    controls.readReceiptsAs('applied')
    await mount(false)
    await waitFor(() => expect(controls.readActions).toContain(id))
    await waitFor(() => expect(review()).toBeEnabled(), { timeout: 4000 })
    expect(restore(store).submissions).toEqual(retained)
    expect(controls.drafts.all().map(d => d.text)).toEqual([NOTE])
    expect(field()).toHaveValue(NOTE)
    expect(send()).toBeDisabled()
    expect(retry()).toBeNull()
    expect(controls.submissions).toBe(1)
    expect(controls.queuedParams).toEqual([])
  }, 20000)
}

it('does not fall back to an ordinary read when the paired proof cannot be read', async () => {
  const { port, controls, mount, preserved } = await interrupt('known ID', false)
  const read = vi.spyOn(port, 'actionRead').mockRejectedValueOnce({
    code: 'OUTCOME_UNKNOWN', message: 'Cannot read local proof', retry: 'outcome_unknown'
  })
  await mount()
  await waitFor(() => expect(review()).toBeEnabled(), { timeout: 4000 })
  expect(read).toHaveBeenCalledTimes(1)
  expect(read.mock.calls[0][2]).toBe('pairedDraft')
  expect(controls.submissions).toBe(1)
  expect(retry()).toBeNull()
  expect(send()).toBeDisabled()
  preserved()
}, 20000)

it('withholds supersession after an ordinary receipt goes backwards', async () => {
  const { port, controls, mount, id } = await interrupt('known ID', false)
  controls.pairedUploads.settlePrompt(SESSION, id, false)
  const original = port.actionRead.bind(port)
  const read = vi.spyOn(port, 'actionRead')
  const person = await mount()
  const button = await screen.findByTestId('composer-send-anyway')
  await waitFor(() => expect(button).toBeEnabled())
  const previous = read.mock.calls.length
  read.mockImplementation(async (...args) => {
    const answer = await original(...args)
    return { ...answer, receipt: { ...answer.receipt, revision: '0' } }
  })
  await person.click(button)
  await waitFor(() => expect(review()).toBeEnabled(), { timeout: 4000 })
  expect(read.mock.calls.slice(previous).map(call => call[2])).toEqual(['pairedDraft', undefined])
  expect(retry()).toBeNull()
  expect(send()).toBeDisabled()
  expect(field()).toHaveValue(NOTE)
  expect(controls.submissions).toBe(1)
  expect(controls.pairedUploads.texts).toHaveLength(1)
}, 20000)

it('offers a blank new message after a refusal and a new visit', async () => {
  const { controls, port, mount } = await interrupt('before write', false)
  const person = await mount()
  const { modal, editor, submit } = await openNew(person)
  await person.type(editor, 'Ask once')
  const second = vi.spyOn(port, 'composerSubmit')
  second.mockRejectedValueOnce(new Error('The host refused this request.'))
  fireEvent.click(submit, { detail: 0 })
  await waitFor(() => expect(screen.getByTestId('send-state')).toHaveTextContent('Refused by the host'))
  await waitFor(() => expect(modal).not.toBeInTheDocument())
  const next = await openNew(person)
  await person.click(within(next.modal).getByRole('button', { name: 'Back to draft' }))
  await waitFor(() => expect(next.modal).not.toBeInTheDocument())
  await person.click(screen.getByRole('button', { name: /^Back to sessions/ }))
  await openRow(person)
  const reopened = await openNew(person)
  await person.type(reopened.editor, 'Ask again')
  expect(reopened.submit).toBeEnabled()
  expect(controls.submissions).toBe(0)
  expect(controls.queuedParams).toEqual([])
  expect(saved().actionId).toBeNull()
  expect(controls.pairedUploads.ended).toEqual([])
  expect(field()).toHaveValue(NOTE)
}, 30000)

for (const boundary of ['before write', 'after write'] as const) {
  it('recovers both interrupted messages without replay (' + boundary + ')', async () => {
    const { controls, mount, preserved, id, submit: sendCall, queue, capture } = await interrupt('before write', false)
    const person = await mount()
    const files = controls.pairedUploads
    const marker = files.kept(SESSION)
    const store = deviceStore(localStorage)
    const [original] = restore(store).submissions
    const inline = 'Read the log.'
    const distinct = 'Compare the totals.'
    const { editor, submit } = await openNew(person)
    await person.type(editor, inline)
    preserved()

    // Stop at the port, or let the fake host write once and keep its answer out of the old app.
    const lost = boundary === 'after write' ? controls.holdMutation() : null
    if (!lost) sendCall.mockImplementationOnce(() => new Promise<never>(() => undefined))
    await person.click(submit)
    await waitFor(() => expect(sendCall).toHaveBeenCalledTimes(2))
    expect(sendCall.mock.calls[1][0]).toMatchObject({ draft_id: null, text: inline })
    expect(sendCall.mock.calls[1][2]).toBeUndefined()
    if (lost) expect(lost.count).toBe(1)
    const written = lost ? [{ draft_id: null, text: inline }] : []
    await waitFor(() => {
      const rows = readRecord<Submission[]>(store, SUBMISSIONS_KEY)
      expect(rows).toMatchObject({ kind: 'read', value: [
        { localId: original.localId, text: NOTE, actionId: null },
        { state: 'queued', text: inline, actionId: null, shown: { files: false, queued: false } }
      ] })
    })
    cleanup()

    const both = restore(store).submissions
    expect(both).toHaveLength(2)
    expect(both[0]).toEqual(original)
    expect(both[0]).toMatchObject({ state: 'unknown', actionId: null, shown: { files: true } })
    expect(both[1]).toMatchObject({ text: inline, state: 'unknown', actionId: null, shown: { files: false } })
    expect(both[1].localId).not.toBe(original.localId)
    expect(both[1].pairedDraft).toBeUndefined()
    expect(both[1].storedDraftId).toBeUndefined()
    expect(both.every(awaitsHost)).toBe(true)

    const unchanged = (sent = false) => {
      expect(restore(store).submissions).toEqual(both)
      expect(controls.drafts.all()).toMatchObject([{ id: original.storedDraftId, sessionId: SESSION, text: NOTE }])
      expect(files.kept(SESSION)).toEqual(marker)
      expect(files.ended).toEqual([])
      expect(files.texts).toEqual([{ sessionId: SESSION, text: NOTE }])
      expect(capture).toHaveBeenCalledTimes(1)
      expect(sendCall).toHaveBeenCalledTimes(sent ? 3 : 2)
      expect(queue).not.toHaveBeenCalled()
      expect(controls.queuedParams).toEqual([])
      expect(controls.promptParams).toMatchObject(sent ? [...written, { draft_id: null, text: distinct }] : written)
      expect(controls.submissions).toBe(written.length + Number(sent))
      expect(controls.readActions.every(action => action === id)).toBe(true)
      expect(field()).toHaveValue(NOTE)
      expect(send()).toBeDisabled()
      expect(retry()).toBeNull()
    }

    const first = await mount()
    const earlier = await screen.findByRole('button', { name: 'Review earlier prompt' }, { timeout: 2500 })
    unchanged()
    await first.click(earlier)
    const sheet = await screen.findByRole('dialog', { name: 'Review earlier prompt' })
    await first.click(within(sheet).getByRole('button', { name: 'Back to draft' }))
    await waitFor(() => expect(sheet).not.toBeInTheDocument())
    unchanged()
    cleanup()

    const again = await mount()
    await screen.findByRole('button', { name: 'Review earlier prompt' }, { timeout: 2500 })
    unchanged()
    const next = await openNew(again)
    for (const duplicate of [NOTE, inline]) {
      await again.type(next.editor, ' ' + duplicate + ' ')
      expect(next.submit).toBeDisabled()
      await again.click(next.submit)
      expect(sendCall).toHaveBeenCalledTimes(2)
      await again.clear(next.editor)
    }
    await again.type(next.editor, distinct)
    expect(next.submit).toBeEnabled()
    expect(restore(store).submissions).toEqual(both)
    const reads = controls.readActions.length
    // Only the new app receives an answer. The interrupted send stays unresolved.
    const fresh = controls.holdMutation()
    await again.click(next.submit)
    await waitFor(() => expect(fresh.count).toBe(1))
    expect(controls.readActions.length).toBeGreaterThan(reads)
    expect(sendCall.mock.calls[2][2]).toBeUndefined()
    await act(async () => { fresh.release() })
    await waitFor(() => expect(next.modal).not.toBeInTheDocument())
    await waitFor(() => expect(restore(store).submissions).toEqual(both))
    unchanged(true)
  }, 30000)
}

async function withSecondAction() {
  const { controls, port, mount, id, submit: sent } = await interrupt('before write', false)
  const person = await mount()
  const { editor, submit, modal } = await openNew(person)
  controls.holdSendsAsReceived()
  controls.readReceiptsAs('unknown')
  await person.type(editor, 'Read the log.')
  await person.click(submit)
  const rows = () => restore(deviceStore(localStorage)).submissions
  await waitFor(() => expect(modal).not.toBeInTheDocument())
  await waitFor(() => expect(rows()[1]?.actionId).toEqual(expect.any(String)))
  const inline = rows()[1].actionId
  if (!inline) throw new Error('Missing second action')
  expect(inline).not.toBe(id)
  await waitFor(() => expect(controls.readActions).toContain(inline))
  cleanup()
  const savedRows = rows()
  expect(savedRows).toMatchObject([
    { actionId: null, state: 'unknown', text: NOTE },
    { actionId: inline, state: 'unknown', text: 'Read the log.' }
  ])
  const reads = () => controls.readActions.filter(action => action === inline).length
  const first = reads()
  const again = await mount()
  await waitFor(() => expect(reads()).toBeGreaterThan(first))
  const wake = async (state: 'received' | 'accepted' | 'dispatching' | 'unknown') => {
    const count = reads()
    controls.readReceiptsAs(state)
    await act(async () => { document.dispatchEvent(new Event('visibilitychange')) })
    await waitFor(() => expect(reads()).toBeGreaterThan(count))
  }
  const unchanged = () => {
    expect(rows()).toEqual(savedRows)
    expect(controls.submissions).toBe(1)
    expect(sent).toHaveBeenCalledTimes(2)
    expect(controls.queuedParams).toEqual([])
    expect(controls.pairedUploads.kept(SESSION).submittedActionId).toBe(id)
    expect(controls.drafts.all().map(draft => draft.text)).toEqual([NOTE])
  }
  return { again, wake, unchanged, port, id, inline, mount, controls, reads }
}

const touch = { button: 0, pointerId: 31, pointerType: 'touch', isPrimary: true, clientX: 0, clientY: 0 }

for (const state of ['received', 'accepted', 'dispatching'] as const) {
  it('holds a distinct message while the second action is ' + state, async () => {
    const { again, wake, unchanged } = await withSecondAction()
    const { modal, editor, submit } = await openNew(again)
    await again.type(editor, 'Compare the totals.')
    expect(submit).toBeEnabled()
    fireEvent.pointerDown(submit, touch)
    await wake(state)
    fireEvent.pointerUp(submit, touch)
    fireEvent.click(submit, { detail: 1 })
    fireEvent.click(submit, { detail: 0 })
    await act(async () => { await Promise.resolve() })
    unchanged()
    expect(submit).toBeDisabled()
    expect(editor).toHaveFocus()
    expect(editor).toHaveValue('Compare the totals.')
    expect(within(modal).getByRole('status')).toHaveTextContent('The host is still processing the earlier prompt.')
    expect(within(modal).queryByRole('button', { name: 'Review result' })).toBeNull()
    await again.type(editor, ' Check both.')
    await wake('unknown')
    expect(submit).toBeDisabled()
    const review = await within(modal).findByRole('button', { name: 'Review result' })
    await again.click(review)
    await waitFor(() => expect(submit).toBeEnabled())
    expect(editor).toHaveValue('Compare the totals. Check both.')
    unchanged()
  }, 30000)
}

it('holds Review on a secondary pending result through a stale answer and a failed read', async () => {
  const { wake, unchanged, port, id } = await withSecondAction()
  await wake('accepted')
  const held = () => {
    expect(review()).toBeNull()
    expect(retry()).toBeNull()
    expect(send()).toBeDisabled()
    expect(screen.getByText('The host is still processing the earlier prompt.')).toBeVisible()
    unchanged()
  }
  held()
  const original = port.actionRead.bind(port)
  const read = vi.spyOn(port, 'actionRead').mockImplementation(async (...args) => {
    const result = await original(...args)
    return { ...result, receipt: { ...result.receipt, revision: '0' } }
  })
  await wake('unknown')
  held()
  read.mockImplementation(async (...args) => {
    const result = await original(...args)
    if (args[0].action_id !== id) throw new Error('Receipt unavailable')
    return result
  })
  await wake('unknown')
  held()
  read.mockRestore()
  await wake('unknown')
  await waitFor(() => expect(review()).toBeEnabled())
  unchanged()
}, 30000)

it('cancels a new request if the second receipt changes during the first lookup', async () => {
  const { again, wake, unchanged, port, id } = await withSecondAction()
  const { modal, editor, submit } = await openNew(again)
  const live = within(modal).getByRole('status')
  await again.type(editor, 'Compare the totals.')
  let release = () => {}
  const held = new Promise<void>(resolve => { release = resolve })
  const read = vi.spyOn(port, 'actionRead').mockImplementationOnce(async () => {
    await held
    throw new Error('Unavailable')
  })
  fireEvent.click(submit, { detail: 0 })
  await waitFor(() => expect(read.mock.calls[0]?.[0].action_id).toBe(id))
  await wake('dispatching')
  expect(live).toHaveTextContent('The host is still processing the earlier prompt.')
  expect(submit).toBeDisabled()
  await wake('unknown')
  await act(async () => { release(); await held })
  expect(within(modal).getByRole('status')).toBe(live)
  expect(submit).toBeDisabled()
  expect(editor).toHaveFocus()
  expect(editor).toHaveValue('Compare the totals.')
  expect(within(modal).getByRole('button', { name: 'Review result' })).toBeEnabled()
  unchanged()
}, 30000)

it('does not show a refusal as the result of another interrupted prompt', async () => {
  const { controls, mount, id } = await interrupt('after write', false)
  const first = saved()
  const other = { ...first, localId: 'local:' + SESSION + ':8a7b6c50-22bb-4c3d-8e4f-000000000998' }
  writeRecord(deviceStore(localStorage), SUBMISSIONS_KEY, [first, other])
  controls.readReceiptsAs('refused')
  const person = await mount()
  await waitFor(() => expect(controls.readActions).toContain(id))
  await waitFor(() => expect(restore(deviceStore(localStorage)).submissions).toMatchObject([{ localId: other.localId }]))
  const { modal, editor } = await openNew(person)
  expect(within(modal).getByRole('status')).toBeEmptyDOMElement()
  expect(within(modal).getByText(/The earlier prompt may still run/)).toBeVisible()
  expect(within(modal).getByText('Your note and files stay on this draft.')).toBeVisible()
  expect(editor).toHaveFocus()
  expect(controls.submissions).toBe(1)
}, 30000)

it('keeps the hold when a stale final read follows a newer pending receipt', async () => {
  const { port, wake, unchanged } = await withSecondAction()
  const original = port.actionRead.bind(port)
  let stale = false
  vi.spyOn(port, 'actionRead').mockImplementation(async (...args) => {
    const answer = await original(...args)
    const receipt = stale ? { ...answer.receipt, revision: '2', state: 'refused' as const }
      : { ...answer.receipt, revision: '3' }
    return { ...answer, receipt }
  })
  await wake('accepted')
  stale = true
  await wake('unknown')
  expect(review()).toBeNull()
  expect(send()).toBeDisabled()
  expect(screen.getByText('The host is still processing the earlier prompt.')).toBeVisible()
  unchanged()
}, 30000)

for (const pending of ['received', 'accepted', 'dispatching'] as const) {
  it('retains the second ' + pending + ' action through restart and a failed lookup', async () => {
    const { controls, port, inline, mount, reads, unchanged, wake } = await withSecondAction()
    const lookup = port.actionRead.bind(port)
    let revision = '7'
    let outage = false
    let failed = 0
    vi.spyOn(port, 'actionRead').mockImplementation(async (...args) => {
      const answer = await lookup(...args)
      // Loading the file list can start the ordinary reader again. Hold the whole outage.
      if (outage && args[0].action_id === inline) {
        failed++
        throw new Error('Receipt unavailable')
      }
      return { ...answer, receipt: { ...answer.receipt, revision } }
    })
    await wake(pending)
    expect(review()).toBeNull()
    cleanup()

    const before = reads()
    outage = true
    const person = await mount()
    await waitFor(() => expect(failed).toBeGreaterThan(0))
    await waitFor(() => expect(review() ?? screen.queryByText('The host is still processing the earlier prompt.')).toBeInTheDocument())
    expect(failed).toBe(reads() - before)
    const held = () => {
      expect(review()).toBeNull()
      expect(retry()).toBeNull()
      expect(send()).toBeDisabled()
      expect(screen.getByText('The host is still processing the earlier prompt.')).toBeVisible()
      unchanged()
    }
    held()
    outage = false
    revision = '6'
    await wake('unknown')
    held()
    revision = '8'
    await wake('unknown')
    await waitFor(() => expect(review()).toBeEnabled())
    unchanged()
    const { editor, submit } = await openNew(person)
    await person.type(editor, 'Compare the totals.')
    expect(submit).toBeEnabled()
    unchanged()
    await person.click(submit)
    await waitFor(() => expect(controls.submissions).toBe(2))
    expect(controls.promptParams[1]).toMatchObject({ text: 'Compare the totals.', draft_id: null })
    expect(controls.queuedParams).toEqual([])
  }, 30000)
}

// The marker holds the action of a press that stopped before its row learnt it, and Remove from phone deletes
// the marker. The row takes the action first, and the device keeps it.
it('gives the interrupted row its action before Remove from phone deletes the marker', async () => {
  const { controls, port, mount, id } = await interrupt('before write', false)
  const files = controls.pairedUploads
  const end = vi.spyOn(port, 'draftEnd')
  const read = vi.spyOn(port, 'draftRead')
  const real = port.draftRemoveLocal.bind(port)
  const held: (string | null)[] = []
  const removeLocal = vi.spyOn(port, 'draftRemoveLocal').mockImplementation((...args) => {
    // What the row store holds at the moment the native record goes.
    held.push(saved().actionId)
    return real(...args)
  })
  expect(saved().actionId).toBeNull()
  const person = await mount()
  // The press waits for the host's current conversation, which the check of the marker's action also needs.
  await waitFor(() => expect(controls.readActions).toContain(id))
  await person.click(await screen.findByRole('button', { name: 'Remove from phone' }))
  await waitFor(() => expect(files.kept(SESSION).made).toBe(false))
  expect(removeLocal).toHaveBeenCalledTimes(1)
  expect(held).toEqual([id])
  // The press asks the host nothing. Any read of the host is the earlier prompt's own check, by its action.
  expect(controls.readActions.every((action) => action === id)).toBe(true)
  // The device keeps the row with a mark that it took its action from the marker, not from the host's answer.
  expect(saved()).toMatchObject({ actionId: id, state: 'unknown', fromMarker: true })
  expect(end).not.toHaveBeenCalled()
  expect(read).not.toHaveBeenCalled()
  expect(files.ended).toEqual([])
  expect(field()).toHaveValue(NOTE)
  expect(controls.submissions).toBe(0)
}, 20000)

// A row that took the marker's action before any read of that action names the method of its own press only. A
// final receipt of another method belongs to another action, and the row stays as it was.
it('keeps a row that took its action from the marker when a receipt names another method', async () => {
  const { controls, port, mount, id } = await interrupt('before write', false)
  const files = controls.pairedUploads
  let answering = false
  const final: Receipt = {
    accepted_deadline_ms: '4102444800000', action_id: id, actor_id: 'device-1', error: null,
    method: 'agent.prompt.queue', method_version: 1, payload_digest: 'f'.repeat(64), reason: null,
    revision: '1', state: 'applied', updated_at_ms: '1'
  }
  // No read of the action succeeds before the press, so the row takes the action with no method to compare.
  const lookup = vi.spyOn(port, 'actionRead').mockImplementation(() =>
    answering ? Promise.resolve({ receipt: final, result: null }) : Promise.reject(new Error('Receipt unavailable')))
  const person = await mount()
  await waitFor(() => expect(lookup).toHaveBeenCalled())
  await person.click(await screen.findByRole('button', { name: 'Remove from phone' }))
  await waitFor(() => expect(files.kept(SESSION).made).toBe(false))
  expect(saved()).toMatchObject({ actionId: id, state: 'unknown', fromMarker: true })
  answering = true
  const count = lookup.mock.calls.length
  await act(async () => { document.dispatchEvent(new Event('visibilitychange')) })
  await waitFor(() => expect(lookup.mock.calls.length).toBeGreaterThan(count))
  await act(async () => { await new Promise((resolve) => setTimeout(resolve, 50)) })
  expect(saved()).toMatchObject({ actionId: id, state: 'unknown', fromMarker: true })
  expect(controls.submissions).toBe(0)
}, 20000)

// No row holds the marker's action: removing the marker would delete the only copy of it. The press stops, the
// marker stays and says why. The host answers that it holds no record of the action, and that is not its word that
// the action is settled: a request still in flight could arrive later. The draft stays on the phone.
it('keeps the marker when no row of the phone can hold its action', async () => {
  const { controls, port, mount, id } = await interrupt('before write', false)
  const files = controls.pairedUploads
  const marker = structuredClone(files.kept(SESSION))
  writeRecord(deviceStore(localStorage), SUBMISSIONS_KEY, [])
  const removeLocal = vi.spyOn(port, 'draftRemoveLocal')
  const person = await mount()
  await waitFor(() => expect(controls.readActions).toContain(id))
  await person.click(await screen.findByRole('button', { name: 'Remove from phone' }))
  await waitFor(() => expect(screen.getAllByText(UNCONFIRMED_WORDS).length).toBeGreaterThan(0))
  expect(removeLocal).not.toHaveBeenCalled()
  expect(files.kept(SESSION)).toEqual(marker)
  expect(files.kept(SESSION).submittedActionId).toBe(id)
  expect(field()).toHaveValue(NOTE)
  expect(controls.submissions).toBe(0)
}, 20000)

// A row takes the marker's action before the marker goes only under the checks that name it as the marker's press.
// A row that fails one of them is not given the action, and the press stops with the marker in place.
for (const mismatch of ['press', 'ambiguous press', 'revision', 'file', 'target', 'method'] as const) {
  it('keeps the marker when Remove from phone finds a row that is not its press: ' + mismatch, async () => {
    const { controls, port, mount, id } = await interrupt('after write', false)
    const store = deviceStore(localStorage)
    const row = saved()
    if (!row.pairedDraft || !row.sentTo || !row.shown) throw new Error('Missing original prompt')
    const other = '8a7b6c50-22bb-4c3d-8e4f-000000000998'
    const changed = mismatch === 'press' ? { ...row, localId: 'local:' + SESSION + ':' + other }
      : mismatch === 'revision' ? { ...row, pairedDraft: { ...row.pairedDraft, revision: '99' } }
      : mismatch === 'file' ? { ...row, pairedDraft: { ...row.pairedDraft, transferIds: [other] } }
      : mismatch === 'target' ? { ...row, sentTo: { ...row.sentTo, applicationInstanceId: other } }
      : mismatch === 'method' ? { ...row, shown: { ...row.shown, queued: true } }
      : row
    writeRecord(store, SUBMISSIONS_KEY, mismatch === 'ambiguous press' ? [row, row] : [changed])
    const retained = restore(store).submissions
    const files = controls.pairedUploads
    const marker = structuredClone(files.kept(SESSION))
    // A read that the host answers as unknown names the method of the marker's action.
    controls.readReceiptsAs('unknown')
    const removeLocal = vi.spyOn(port, 'draftRemoveLocal')
    const person = await mount(false)
    await waitFor(() => expect(controls.readActions).toContain(id))
    if (mismatch === 'method') await waitFor(() => expect(screen.getAllByText(WARNING).length).toBeGreaterThan(0))
    await person.click(await screen.findByRole('button', { name: 'Remove from phone' }))
    await waitFor(() => expect(screen.getAllByText(UNCONFIRMED_WORDS).length).toBeGreaterThan(0))
    expect(removeLocal).not.toHaveBeenCalled()
    expect(files.kept(SESSION)).toEqual(marker)
    expect(restore(store).submissions).toEqual(retained)
    expect(field()).toHaveValue(NOTE)
    expect(controls.submissions).toBe(1)
  }, 20000)
}

// The row that holds the action must survive a restart before the marker goes: a save the device refused
// leaves the marker where it is.
it('keeps the marker when the device does not keep the row that holds its action', async () => {
  const { controls, port, mount, id } = await interrupt('before write', false)
  const files = controls.pairedUploads
  const marker = structuredClone(files.kept(SESSION))
  const removeLocal = vi.spyOn(port, 'draftRemoveLocal')
  const person = await mount()
  await waitFor(() => expect(controls.readActions).toContain(id))
  const choice = await screen.findByRole('button', { name: 'Remove from phone' })
  // The device is full from here on: every write is refused.
  vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => {
    throw new Error('The storage is full.')
  })
  await person.click(choice)
  await waitFor(() => expect(screen.getAllByText(NOT_SAVED_WORDS).length).toBeGreaterThan(0))
  expect(removeLocal).not.toHaveBeenCalled()
  expect(files.kept(SESSION)).toEqual(marker)
  expect(files.kept(SESSION).submittedActionId).toBe(id)
  expect(field()).toHaveValue(NOTE)
  expect(controls.submissions).toBe(0)
}, 20000)
