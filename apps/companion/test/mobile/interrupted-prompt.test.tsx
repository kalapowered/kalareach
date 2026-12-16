import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, expect, it, vi } from 'vitest'

import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { MobileApp } from '../../src/mobile/MobileApp'
import { restore } from '../../src/mobile/model/lifecycle'
import { deviceStore, readRecord, SUBMISSIONS_KEY } from '../../src/mobile/model/store'
import { type Submission, awaitsHost } from '../../src/model/receipts'
import { openRow } from './open-row'

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const FILE = '8a7b6c50-22bb-4c3d-8e4f-000000000801'
const STAGED = '8a7b6c50-22bb-4c3d-8e4f-000000000902'
const NOTE = 'Check this report.'
const WARNING = 'The earlier prompt is unconfirmed. Sending again could run it twice.'
const field = () => screen.getByRole('textbox', { name: 'Message this session' })
const send = () => screen.getByRole('button', { name: 'Send' })
const retry = () => screen.queryByTestId('composer-send-anyway')
const review = () => screen.queryByRole('button', { name: 'Review earlier prompt' })

afterEach(() => {
  cleanup()
  vi.restoreAllMocks()
  localStorage.removeItem(SUBMISSIONS_KEY)
  localStorage.removeItem('kr.mobile.run')
})

function saved() {
  const record = readRecord<Submission[]>(deviceStore(localStorage), SUBMISSIONS_KEY)
  if (record.kind !== 'read' || record.value.length !== 1) throw new Error('Expected one durable submission')
  return record.value[0]
}

type Boundary = 'before write' | 'after write' | 'known ID'

async function interrupt(boundary: Boundary, applied: boolean) {
  const { controls, port } = fakeHost()
  controls.reachAsPhone({ rights: ['session.view', 'agent.prompt', 'files.upload'] })
  const files = controls.pairedUploads
  files.keep(SESSION, {
    transfer_id: FILE, environment_id: '3f1a2c40-11aa-4b2c-9d3e-000000000001',
    original_file_name: 'report.pdf', byte_len: '1024', content_digest: 'a'.repeat(43), session_id: SESSION,
    declared_media_type: 'application/pdf', presented_as_image: false, preview: null,
    published_at_ms: '1', expires_at_ms: '4102444800000', submitted: false
  })
  const mount = async () => {
    const person = userEvent.setup()
    render(<AppProvider port={port} uploadPollMs={10}><MobileApp surface="ios" storage={localStorage} /></AppProvider>)
    await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
    await openRow(person)
    await waitFor(() => expect(screen.getByTestId('m-upload')).toHaveTextContent('report.pdf'))
    return person
  }
  const person = await mount()
  await waitFor(() => expect(screen.getByTestId('upload-line')).toHaveTextContent('Added to this draft'))
  await person.type(field(), NOTE)
  await waitFor(() => expect(send()).toBeEnabled())
  const submit = vi.spyOn(port, 'composerSubmit')
  const capture = vi.spyOn(files, 'capturePrompt')
  const writes = boundary === 'before write' ? 0 : 1
  const queue = vi.spyOn(port, 'composerQueue')

  if (!writes) {
    // Publish the real fixture marker, then stop before the fake worker receives anything.
    submit.mockImplementationOnce((request) => {
      if (!request.draft_id) throw new Error('Expected the paired file draft')
      files.checkPrompt(SESSION, request.draft_id, request.expected)
      files.capturePrompt(SESSION, request.draft_id, STAGED)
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
  expect(capture.mock.calls[0]).toEqual([SESSION, marker.draftId, id])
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
  return { controls, port, mount, preserved, id, opening }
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
    const { controls, port, mount, preserved, id, opening } = await interrupt(boundary, applied)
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
  const { controls, mount, preserved } = await interrupt('after write', false)
  const person = await mount()
  const { editor, submit, modal } = await openNew(person)
  await person.type(editor, 'Start a separate task.')
  controls.readReceiptsAs('applied')
  await person.click(submit)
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
