import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, expect, it, vi } from 'vitest'

import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { MobileApp } from '../../src/mobile/MobileApp'
import { openRow } from './open-row'

const session = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const note = 'Check this report.'
const warning = 'Clear failed. The files are still on this draft.'
const conflict = { code: 'DRAFT_CONFLICT', message: 'The files changed. Check the draft and try again.' }

afterEach(() => { vi.useRealTimers() })

async function openReview(applied = true) {
  const { port, controls } = fakeHost()
  controls.reachAsPhone({ rights: ['session.view', 'agent.prompt', 'files.upload'] })
  const files = controls.pairedUploads
  files.keep(session, {
    transfer_id: '8a7b6c50-22bb-4c3d-8e4f-000000000801', environment_id: '3f1a2c40-11aa-4b2c-9d3e-000000000001',
    original_file_name: 'report.pdf', byte_len: '1024', content_digest: 'a'.repeat(43), session_id: session,
    declared_media_type: 'application/pdf', presented_as_image: false, preview: null,
    published_at_ms: '1', expires_at_ms: '4102444800000', submitted: false
  })
  render(<AppProvider port={port}><MobileApp surface="android" storage={null} /></AppProvider>)
  const person = userEvent.setup()
  await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
  await openRow(person)
  const field = await screen.findByRole('textbox', { name: 'Message this session' })
  await waitFor(() => expect(screen.getByTestId('upload-line')).toHaveTextContent('Added to this draft'))
  await person.type(field, note)
  if (applied) {
    vi.spyOn(files, 'settlePrompt').mockImplementation(() => undefined)
    controls.leaveNextSendUnconfirmed()
    await person.click(screen.getByRole('button', { name: 'More ways to send' }))
    await person.click(await screen.findByRole('button', { name: 'Queue' }))
    await waitFor(() => expect(controls.readActions.length).toBeGreaterThan(0))
    controls.readReceiptsAs('applied')
    act(() => { document.dispatchEvent(new Event('visibilitychange')) })
    const check = await screen.findByRole('button', { name: 'Check draft files' })
    await waitFor(() => expect(check).toBeEnabled())
    await person.click(check)
    files.refuseNextEnd(conflict)
  } else {
    files.refuseNextEnd(conflict)
    await person.click(screen.getByRole('button', { name: /^Remove report[.]pdf/ }))
  }
  const dialog = await screen.findByRole('dialog', { name: 'Review draft files' })
  const button = within(dialog).getByRole('button', { name: 'Clear draft files' })
  await waitFor(() => expect(button).toBeEnabled())
  expect(dialog).toHaveTextContent('report.pdf')
  const end = vi.spyOn(port, 'draftEnd')
  const read = vi.spyOn(port, 'draftRead')
  const prior = structuredClone(files.kept(session))
  return { dialog, button, field, end, read, controls, prior, person }
}

type Review = Awaited<ReturnType<typeof openReview>>

async function advance(ms: number) {
  await act(async () => { await vi.advanceTimersByTimeAsync(ms) })
}

async function release({ button }: Review) {
  // The Android tap lands in the same place as the note under the review.
  vi.spyOn(button, 'getBoundingClientRect').mockReturnValue(new DOMRect(41, 422, 238, 122))
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
  const press = { pointerType: 'touch', pointerId: 20, isPrimary: true, clientX: 160, clientY: 483, button: 0 }
  fireEvent.pointerDown(button, press)
  expect(button).toHaveAttribute('data-pressed', 'true')
  const finger = { identifier: 0, target: button, clientX: 160, clientY: 483 }
  fireEvent.touchStart(button, { touches: [finger], changedTouches: [finger] })
  fireEvent.pointerUp(button, { ...press, pointerId: 21 })
  expect(button).toHaveAttribute('data-pressed', 'true')
  await act(async () => { fireEvent.pointerUp(button, press) })
  await advance(118)
  fireEvent.touchEnd(button, { touches: [], changedTouches: [finger] })
}

function stillCovered({ dialog, button, field }: Review) {
  expect(dialog.isConnected, 'Clear must cover the note until the tap ends').toBe(true)
  expect(dialog).toHaveAttribute('aria-modal', 'true')
  expect(button).toBeDisabled()
  expect(field).not.toHaveFocus()
}

function refused({ field, controls, prior, read, end }: Review) {
  expect(end).toHaveBeenCalledTimes(1)
  expect(read).toHaveBeenCalledTimes(1)
  expect(read.mock.calls[0]?.[2]).toEqual(end.mock.calls[0]?.[2])
  expect(controls.pairedUploads.kept(session)).toEqual(prior)
  expect(controls.pairedUploads.ended).toEqual([])
  expect(controls.submissions).toBe(1)
  expect(field).toHaveValue(note)
  expect(field).not.toHaveFocus()
  expect(screen.getByRole('button', { name: 'Send' })).toBeDisabled()
  expect(screen.getByRole('button', { name: 'Check draft files' })).toBeEnabled()
  expect(screen.getByText(warning)).toBeVisible()
  const spoken = [...document.querySelectorAll('[data-announcements][aria-live="polite"] p')]
    .filter((p) => p.textContent === warning)
  expect(spoken).toHaveLength(1)
  expect(spoken[0].closest('[inert], [aria-hidden="true"], [role="dialog"]')).toBeNull()
}

for (const applied of [true, false]) {
  it('covers the note through the Clear click after ' + (applied ? 'an unchanged refusal' : 'success'), async () => {
    const view = await openReview(applied)
    await release(view)
    expect(view.end).toHaveBeenCalledTimes(1)
    expect(view.read).toHaveBeenCalledTimes(applied ? 1 : 0)
    stillCovered(view)
    await advance(106)
    stillCovered(view)
    fireEvent.click(view.button, { detail: 1, clientX: 160, clientY: 483 })
    await advance(1)
    expect(view.dialog).not.toBeInTheDocument()
    expect(view.field.closest('.ms-composer-line')).toHaveFocus()
    expect(view.end).toHaveBeenCalledTimes(1)
    if (applied) refused(view)
    else {
      expect(view.controls.pairedUploads.ended).toEqual([session])
      expect(view.field).toHaveValue(note)
      expect(screen.queryByText(warning)).toBeNull()
    }
  })
}

it('releases the refused Clear when the browser omits its click', async () => {
  const view = await openReview()
  await release(view)
  expect(view.read).toHaveBeenCalledTimes(1)
  await advance(181)
  stillCovered(view)
  await advance(1)
  expect(view.dialog).not.toBeInTheDocument()
  refused(view)
})

it('withdraws a finishing review immediately on an account change', async () => {
  const view = await openReview()
  await release(view)
  expect(view.read).toHaveBeenCalledTimes(1)
  await act(async () => {
    view.controls.account.set({
      state: 'signed_in', email: null, name: null, usage_readable: false, machines_readable: false,
      generation: 'next', mark: 'other', outcome: null
    })
  })
  expect(view.dialog).not.toBeInTheDocument()
  await advance(301)
  expect(view.end).toHaveBeenCalledTimes(1)
  expect(view.field).not.toHaveFocus()
})

for (const method of ['keyboard', 'assistive click'] as const) {
  it('announces the unchanged refusal once after a ' + method, async () => {
    const view = await openReview()
    if (method === 'keyboard') {
      view.button.focus()
      await view.person.keyboard('{Enter}')
    } else fireEvent.click(view.button, { detail: 0 })
    await waitFor(() => expect(view.dialog).not.toBeInTheDocument())
    await waitFor(() => refused(view))
  })
}
