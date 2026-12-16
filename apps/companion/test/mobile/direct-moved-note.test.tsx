import { act, cleanup, fireEvent, render, screen, within } from '@testing-library/react'
import { createRef, useImperativeHandle, type Ref } from 'react'
import { afterEach, expect, it, vi } from 'vitest'
import { AGENT_READ_CADENCE_MS } from '../../src/app/agent'
import { AppProvider, useApp } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { MobileApp } from '../../src/mobile/MobileApp'
import { SETTLE_MS } from '../../src/mobile/session/settle'

const sessionId = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const text = 'Check this report.'
const field = () => screen.getByLabelText('Message this session')
type Book = ReturnType<typeof useApp>['drafts']

function Probe({ book }: { book: Ref<Book> }) {
  const { drafts } = useApp()
  useImperativeHandle(book, () => drafts, [drafts])
  return null
}

afterEach(() => {
  cleanup()
  vi.restoreAllMocks()
  vi.useRealTimers()
})

async function advance(ms = 0) {
  await act(async () => { await vi.advanceTimersByTimeAsync(ms) })
}

async function exercise(action: 'Submit' | 'Queue', change: 'instance' | 'binding' | 'unchanged' | 'edit', files: boolean) {
  vi.useFakeTimers()
  const { controls, port } = fakeHost()
  controls.reachAsPairedDevice()
  const { records, drafts, pairedUploads } = controls
  const target = () => ({
    sessionId,
    applicationInstanceId: records.sessionAgents(sessionId).instances.instances[0].application_instance_id,
    agentBindingRevision: records.agentOf(sessionId).binding.binding_revision
  })
  const original = target()
  const attachments: Awaited<ReturnType<typeof port.attachmentUpload>>[] = []
  if (files) {
    const info = await port.sessionRead({ session_id: sessionId })
    const file = await port.attachmentUpload('draft.png', { sessionId, sessionEpoch: info.session.session_epoch })
    pairedUploads.keep(sessionId, file)
    attachments.push(file)
  }
  drafts.save({ id: null, expectedRevision: null, state: 'open', ...original, text, attachments })

  async function open() {
    const book = createRef<Book>()
    render(<AppProvider port={port}><Probe book={book} /><MobileApp surface="ios" storage={null} /></AppProvider>)
    await advance()
    fireEvent.click(within(screen.getByRole('navigation', { name: 'Sections' })).getByRole('button', { name: 'Sessions' }))
    await advance()
    const row = screen.getByRole('button', { name: /Session 1\b/ })
    expect(row).toHaveAttribute('data-session', sessionId)
    fireEvent.click(row)
    await advance(SETTLE_MS + 1)
    if (!book.current) throw new Error('Missing draft book')
    await act(async () => { await book.current?.settled() })
    return book.current
  }

  const book = await open()
  expect(field()).toHaveValue(text)
  const before = book.draft(sessionId)
  expect(before.target).toEqual(original)
  expect(before.attachments).toHaveLength(files ? 1 : 0)
  const moved = change === 'binding' || change === 'instance'
  const hold = controls.holdMutation()
  const end = vi.spyOn(book, 'endSend')
  const move = vi.spyOn(book, 'retarget')
  const payload = () => action === 'Submit' ? controls.promptParams : controls.queuedParams
  const expected = change === 'unchanged' ? '' : change === 'edit' ? text + ' Later.' : text
  try {
    if (action === 'Queue') {
      fireEvent.click(screen.getByRole('button', { name: 'More ways to send' }))
      await advance(SETTLE_MS + 1)
    }
    const send = screen.getByRole('button', { name: action === 'Queue' ? 'Queue' : 'Send' })
    expect(send).toBeEnabled()
    fireEvent.click(send)
    await advance()
    expect(hold.count).toBe(1)
    expect(end).not.toHaveBeenCalled()
    expect(payload()).toMatchObject([{
      target: {
        subject: { session_id: sessionId, application_instance_id: original.applicationInstanceId },
        binding_revision: original.agentBindingRevision
      },
      text: files ? null : text,
      draft_id: files ? pairedUploads.kept(sessionId).draftId : null
    }])
    if (files) expect(payload()[0].draft_id).toBeTruthy()
    if (change === 'instance') {
      records.restartAgent(sessionId)
      records.forget(sessionId, 1)
      records.startTurn(sessionId)
    } else if (change === 'binding') records.moveBinding(sessionId)
    else if (change === 'edit') fireEvent.change(field(), { target: { value: expected } })
    if (moved) {
      await advance(AGENT_READ_CADENCE_MS)
      const destination = target()
      expect(destination.applicationInstanceId !== original.applicationInstanceId).toBe(change === 'instance')
      expect(destination.agentBindingRevision !== original.agentBindingRevision).toBe(change === 'binding')
      const button = screen.getByRole('button', { name: 'Move draft here' })
      expect(button).toBeEnabled()
      fireEvent.click(button)
      await advance()
      expect(move).toHaveBeenCalledWith(sessionId, destination)
      expect(screen.queryByTestId('composer-retarget')).toBeNull()
      expect(book.draft(sessionId)).toMatchObject({
        draftId: before.draftId, revision: before.revision, target: destination, text
      })
      expect(field()).toHaveValue(text)
    }
    await act(async () => { await book.settled() })
    expect(hold.count).toBe(1)
    expect(controls.submissions).toBe(1)
    expect(end).not.toHaveBeenCalled()
  } finally {
    await act(async () => { hold.release() })
  }
  await advance()
  await act(async () => { await book.settled() })
  expect(end).toHaveBeenCalledTimes(1)
  expect(end.mock.calls[0][1]).toBe('taken')
  expect(move).toHaveBeenCalledTimes(moved ? 1 : 0)
  expect(book.draft(sessionId).attachments).toHaveLength(0)
  expect(pairedUploads.kept(sessionId).attachments).toHaveLength(0)
  expect(screen.queryAllByTestId('m-upload')).toHaveLength(0)
  expect(pairedUploads.ended).toEqual([])
  expect(field()).toHaveValue(expected)
  const saved = structuredClone(drafts.all())
  expect(saved).toMatchObject(expected ? [{ ...target(), text: expected, attachments: [] }] : [])
  if (moved) expect(book.draft(sessionId).revision).toBe(before.revision)

  cleanup()
  const reopened = await open()
  expect(field()).toHaveValue(expected)
  expect(reopened.draft(sessionId).text).toBe(expected)
  if (expected) {
    expect(reopened.draft(sessionId).target).toEqual(target())
    expect(reopened.draft(sessionId).stored?.id).toBe(saved[0].id)
  }
  expect(drafts.all()).toEqual(saved)
  expect(controls.submissions).toBe(1)
  expect(payload()).toHaveLength(1)
  expect(action === 'Submit' ? controls.queuedParams : controls.promptParams).toHaveLength(0)
  expect(controls.terminalViews).toEqual([])
  expect(controls.launches).toEqual([])
}

for (const action of ['Submit', 'Queue'] as const) {
  for (const change of ['instance', 'binding', 'unchanged', 'edit'] as const) {
    for (const files of [false, true]) {
      it(`direct ${action} after ${change} with ${files ? 'confirmed files' : 'inline text'}`, async () => {
        await exercise(action, change, files)
      })
    }
  }
}
