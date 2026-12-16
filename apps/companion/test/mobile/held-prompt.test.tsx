import { createRef, useImperativeHandle, type Ref } from 'react'
import { afterEach, expect, it, vi } from 'vitest'
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'

import { AppProvider, useApp } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { MobileApp } from '../../src/mobile/MobileApp'
import { SETTLE_MS } from '../../src/mobile/session/settle'
import { openRow } from './open-row'

const session = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const transfer = 'af42bd2c-58a9-472e-86ae-71defbd970aa'
const note = 'Review the note'
const finger = { button: 0, pointerType: 'touch', isPrimary: true, pointerId: 7, clientX: 0, clientY: 0 }
type Stores = Pick<ReturnType<typeof useApp>, 'drafts' | 'uploads'>

afterEach(cleanup)

function Probe({ expose }: { expose: Ref<Stores> }) {
  const { drafts, uploads } = useApp()
  useImperativeHandle(expose, () => ({ drafts, uploads }), [drafts, uploads])
  return null
}

async function firstRead(withFile: boolean) {
  const { port, controls } = fakeHost()
  controls.reachAsPhone({ rights: ['session.view', 'files.upload', 'agent.prompt', 'terminal.input'] })
  if (withFile) {
    controls.pairedUploads.keep(session, {
      transfer_id: transfer,
      environment_id: (await port.connectionState()).environment_id!,
      session_id: session,
      byte_len: '9',
      content_digest: 'c'.repeat(64),
      declared_media_type: 'application/pdf',
      original_file_name: 'first.pdf',
      presented_as_image: false,
      preview: null,
      published_at_ms: '1',
      expires_at_ms: '4102444800000',
      submitted: false
    })
  }
  const kept = controls.pairedUploads.kept(session)
  let release = () => {}
  const pending = new Promise<void>((resolve) => { release = resolve })
  const create = port.draftCreate.bind(port)
  const read = vi.spyOn(port, 'draftCreate').mockImplementation(async (...args) => {
    await pending
    return create(...args)
  })
  const edit = vi.spyOn(port, 'draftSetText')
  const submit = vi.spyOn(port, 'composerSubmit')
  const queue = vi.spyOn(port, 'composerQueue')
  const stores = createRef<Stores>()
  render(
    <AppProvider port={port} uploadPollMs={10}>
      <Probe expose={stores} />
      <MobileApp surface="ios" storage={null} />
    </AppProvider>
  )
  const person = userEvent.setup()
  await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
  await openRow(person)
  await waitFor(() => expect(read).toHaveBeenCalled())
  const field = await screen.findByRole('textbox', { name: 'Message this session' })
  await person.type(field, note)
  const app = stores.current
  if (!app) throw new Error('missing composer stores')
  await act(async () => { await app.drafts.settled() })
  await act(async () => { await new Promise<void>((done) => setTimeout(done, SETTLE_MS + 30)) })
  expect(app.uploads.ready(session)).toBe(false)
  expect(field).toHaveValue(note)
  expect(screen.queryByTestId('m-upload')).toBeNull()
  const finish = async () => {
    await act(async () => { release() })
    await waitFor(() => expect(app.uploads.ready(session)).toBe(true))
    if (withFile) {
      expect(screen.getByTestId('upload-line')).toHaveTextContent('Added to this draft')
      expect(app.drafts.draft(session).attachments.map((file) => file.transferId)).toEqual([transfer])
    }
    expect(field).toHaveValue(note)
  }
  const button = async (choice: 'Send' | 'Queue') => {
    if (choice === 'Queue' && !screen.queryByRole('button', { name: choice })) {
      await person.click(screen.getByRole('button', { name: 'More ways to send' }))
    }
    const control = await screen.findByRole('button', { name: choice })
    expect(control).toBeEnabled()
    return control
  }
  const flush = async () => {
    await act(async () => {
      await app.drafts.settled()
      await new Promise<void>((done) => setTimeout(done, 0))
    })
  }
  return { button, finish, flush, field, kept, edit, submit, queue, controls }
}

function begin(button: HTMLElement, input: 'pointer' | 'Space') {
  if (input === 'pointer') fireEvent.pointerDown(button, finger)
  else {
    act(() => { button.focus() })
    fireEvent.keyDown(button, { key: ' ' })
  }
}

function end(button: HTMLElement, input: 'pointer' | 'Space') {
  if (input === 'pointer') {
    fireEvent.pointerUp(button, finger)
    fireEvent.click(button, { detail: 1 })
  } else {
    fireEvent.keyDown(button, { key: ' ', repeat: true })
    // A native button clicks after Space. CommitButton prevents that default.
    if (fireEvent.keyUp(button, { key: ' ' })) fireEvent.click(button, { detail: 0 })
  }
}

for (const choice of ['Send', 'Queue'] as const) {
  for (const input of ['pointer', 'Space'] as const) {
    it(`requires a fresh ${choice} after the first file returns during a ${input} press`, async () => {
      const { button, finish, flush, field, kept, edit, submit, queue, controls } = await firstRead(true)
      const control = await button(choice)
      begin(control, input)
      await finish()
      expect(control).toBeInTheDocument()
      expect(control).toBeEnabled()
      expect(edit).not.toHaveBeenCalled()
      end(control, input)
      await flush()
      const sent = { edits: edit.mock.calls.length, sends: submit.mock.calls.length, queues: queue.mock.calls.length }
      expect(sent, 'the held press must not take the restored file').toEqual({ edits: 0, sends: 0, queues: 0 })
      expect(field).toHaveValue(note)
      expect(controls.pairedUploads.kept(session)).toEqual(kept)
      const fresh = await button(choice)
      begin(fresh, input)
      end(fresh, input)
      const prompt = choice === 'Queue' ? queue : submit
      await waitFor(() => expect(prompt).toHaveBeenCalledTimes(1))
      expect(choice === 'Queue' ? submit : queue).not.toHaveBeenCalled()
      expect(edit).toHaveBeenCalledTimes(1)
      expect(edit.mock.calls[0]?.[2]).toEqual({
        text: note,
        expected: { draftId: kept.draftId, revision: kept.revision, transferIds: [transfer] }
      })
      expect(prompt.mock.calls[0]?.[0]).toMatchObject({
        draft_id: kept.draftId,
        text: null,
        expected: { draftId: kept.draftId, revision: '2', transferIds: [transfer] }
      })
    })
  }

  it(`accepts a standalone accessibility click on ${choice} for an ordinary prompt`, async () => {
    const { button, finish, edit, submit, queue } = await firstRead(false)
    await finish()
    const control = await button(choice)
    fireEvent.click(control, { detail: 0 })
    const prompt = choice === 'Queue' ? queue : submit
    await waitFor(() => expect(prompt).toHaveBeenCalledTimes(1))
    expect(prompt.mock.calls[0]?.[0]).toMatchObject({ text: note, draft_id: null })
    expect(choice === 'Queue' ? submit : queue).not.toHaveBeenCalled()
    expect(edit).not.toHaveBeenCalled()
  })
}
