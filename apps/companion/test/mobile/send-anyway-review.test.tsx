import { act, cleanup, fireEvent, render, screen, within } from '@testing-library/react'
import { afterEach, expect, it, vi } from 'vitest'

import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { MobileApp } from '../../src/mobile/MobileApp'
import { SETTLE_MS } from '../../src/mobile/session/settle'

const session = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const action = '00000000-0000-4000-8000-00000000abcd'
const mark = 'aa'
const finger = { pointerId: 7, button: 0, isPrimary: true, pointerType: 'touch', clientX: 0, clientY: 0 }
const retry = () => screen.getByRole('button', { name: 'I checked; send anyway' })

afterEach(() => {
  cleanup()
  vi.useRealTimers()
})

async function advance(ms = 0) {
  await act(async () => { await vi.advanceTimersByTimeAsync(ms) })
}

async function changedFiles() {
  vi.useFakeTimers()
  const { port, controls } = fakeHost()
  controls.account.set({
    state: 'signed_in', email: null, name: null, usage_readable: false, machines_readable: false,
    generation: 'g', mark, outcome: null
  })
  controls.reachAsPhone({ rights: ['session.view', 'files.upload', 'agent.prompt', 'terminal.input'], organisation: true })
  const uploads = controls.pairedUploads
  const bind = async (name: string, key: string) => {
    const pending = uploads.send({ name, bytes: new Uint8Array(9) }, session, key)
    uploads.finish(key)
    const id = (await pending).transfer_id
    uploads.bind({ session_id: session, text: '', transfer_id: id })
    return id
  }
  const first = await bind('first.pdf', 'f7000000-0000-4000-8000-000000000001')
  const draftId = uploads.kept(session).draftId
  const edit = vi.spyOn(port, 'draftSetText')
  const send = port.composerSubmit.bind(port)
  // Keep the real scripted admission and give its unconfirmed answer an action to read.
  controls.leaveNextSendUnconfirmed()
  const submit = vi.spyOn(port, 'composerSubmit').mockImplementationOnce(async (...args) => ({
    ...(await send(...args)), action_id: action
  }))
  let revision = '7'
  const reads = vi.spyOn(port, 'actionRead').mockImplementation(async () => ({
    result: null,
    receipt: {
      action_id: action, actor_id: 'owner:local', error: null, method: 'agent.prompt.submit',
      method_version: 1, payload_digest: '0'.repeat(64), reason: null, revision,
      state: 'unknown', updated_at_ms: '0', accepted_deadline_ms: null
    }
  }))
  render(<AppProvider port={port}><MobileApp surface="ios" storage={null} /></AppProvider>)
  await advance()
  fireEvent.click(within(screen.getByRole('navigation', { name: 'Sections' })).getByRole('button', { name: 'Sessions' }))
  await advance()
  fireEvent.click(screen.getByRole('button', { name: /Session 1\b/ }))
  await advance()
  fireEvent.click(screen.getByRole('tab', { name: 'Chat' }))
  await advance(SETTLE_MS + 1)
  const opening = controls.standings.tokenOf(session)
  expect(opening).toEqual(expect.any(String))
  expect(screen.getByTestId('upload-line')).toHaveTextContent('Added to this draft')
  fireEvent.click(screen.getByRole('button', { name: 'Send' }), { detail: 0 })
  await advance()
  expect(submit).toHaveBeenCalledTimes(1)
  expect(submit.mock.calls[0]).toMatchObject([
    { draft_id: draftId, text: null, expected: { draftId, revision: '3', transferIds: [first] } },
    opening, undefined, mark
  ])
  expect(reads).toHaveBeenCalledWith({ session_id: session, action_id: action }, opening)
  expect(retry()).toBeEnabled()

  // Another bind changes only the host's copy. The first explicit retry must open the review.
  const second = await bind('later.pdf', 'f7000000-0000-4000-8000-000000000002')
  fireEvent.click(retry(), { detail: 0 })
  await advance()
  const dialog = screen.getByRole('dialog', { name: 'Check files' })
  const list = within(dialog).getByRole('list', { name: 'Files on this draft' })
  expect(Array.from(list.querySelectorAll('bdi'), (item) => item.textContent)).toEqual(['first.pdf', 'later.pdf'])
  expect(edit).toHaveBeenCalledTimes(2)
  expect(edit.mock.calls[1][2].expected.transferIds).toEqual([first])
  expect(submit).toHaveBeenCalledTimes(1)
  await advance(SETTLE_MS + 1)
  const before = reads.mock.calls.length
  const dismissed = performance.now()
  fireEvent.click(within(dialog).getByRole('button', { name: 'Back to draft' }), { detail: 0 })
  await advance()
  // The page takes input as soon as the sheet closes, before its exit motion ends.
  expect(dialog).toHaveAttribute('data-open', 'false')
  expect(dialog).toHaveAttribute('aria-modal', 'false')
  expect(dialog).toHaveAttribute('inert')
  const button = retry()
  expect(button).toBeEnabled()
  expect(controls.standings.tokenOf(session)).toBe(opening)
  expect(performance.now()).toBe(dismissed)
  const quiet = () => {
    expect({
      reads: reads.mock.calls.length - before,
      edits: edit.mock.calls.length - 2,
      sends: submit.mock.calls.length - 1
    }, 'an early retry must not read, edit or submit').toEqual({ reads: 0, edits: 0, sends: 0 })
    expect(uploads.kept(session)).toMatchObject({ draftId, revision: '4' })
    expect(uploads.texts).toHaveLength(1)
    expect(controls.promptParams).toHaveLength(1)
    expect(button).toBeEnabled()
  }
  quiet()
  revision = '8'
  const sent = async () => {
    await advance()
    expect(reads).toHaveBeenCalledTimes(before + 1)
    expect(reads).toHaveBeenLastCalledWith({ session_id: session, action_id: action }, opening)
    const transferIds = [first, second]
    expect(edit).toHaveBeenCalledTimes(3)
    expect(edit.mock.calls[2][2]).toEqual({ text: '', expected: { draftId, revision: '4', transferIds } })
    expect(edit.mock.calls.map((call) => call[3])).toEqual([mark, mark, mark])
    expect(submit).toHaveBeenCalledTimes(2)
    expect(submit.mock.calls[1]).toEqual([
      { target: submit.mock.calls[0][0].target, draft_id: draftId, text: null, expected: { draftId, revision: '5', transferIds } },
      opening, { action_id: action, revision: '8' }, mark
    ])
    expect(controls.promptParams).toHaveLength(2)
    expect(controls.queuedParams).toEqual([])
  }
  return { button, dismissed, quiet, sent }
}

for (const input of ['pointer', 'Enter', 'Space', 'assistive click'] as const) {
  it(`requires a new ${input} on Send anyway after Check files closes`, async () => {
    const { button, dismissed, quiet, sent } = await changedFiles()
    const key = input === 'Enter' ? 'Enter' : ' '
    const down = () => {
      if (input === 'pointer') fireEvent.pointerDown(button, finger)
      else if (input !== 'assistive click') {
        act(() => { button.focus() })
        fireEvent.keyDown(button, { key })
      }
    }
    const up = () => {
      if (input === 'pointer') {
        fireEvent.pointerUp(button, finger)
        fireEvent.click(button, { detail: 1 })
      } else if (input === 'assistive click') fireEvent.click(button, { detail: 0 })
      else fireEvent.keyUp(button, { key })
    }
    // A quick Return and an assistive click finish early. The other presses cross the boundary.
    const held = input === 'pointer' || input === 'Space'
    if (input !== 'Enter') await advance(SETTLE_MS - 1)
    down()
    if (held) await advance(1)
    if (input === 'Space') fireEvent.keyDown(button, { key, repeat: true })
    up()
    await advance()
    quiet()
    if (!held) await advance(input === 'Enter' ? SETTLE_MS : 1)
    expect(performance.now()).toBe(dismissed + SETTLE_MS)
    quiet()
    down()
    up()
    await sent()
  })
}

it('accepts an assistive Send anyway at the boundary without an automatic retry', async () => {
  const { button, dismissed, quiet, sent } = await changedFiles()
  await advance(SETTLE_MS)
  expect(performance.now()).toBe(dismissed + SETTLE_MS)
  quiet()
  fireEvent.click(button, { detail: 0 })
  await sent()
})

it('requires a new press when an early pointer event reaches Send anyway late', async () => {
  const { button, dismissed, quiet, sent } = await changedFiles()
  await advance(SETTLE_MS)
  const down = new PointerEvent('pointerdown', { ...finger, bubbles: true, cancelable: true })
  Object.defineProperty(down, 'timeStamp', { value: dismissed + SETTLE_MS - 1 })
  fireEvent(button, down)
  fireEvent.pointerUp(button, finger)
  fireEvent.click(button, { detail: 1 })
  await advance()
  quiet()
  fireEvent.pointerDown(button, finger)
  fireEvent.pointerUp(button, finger)
  fireEvent.click(button, { detail: 1 })
  await sent()
})
