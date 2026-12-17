import { render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { expect, it, vi } from 'vitest'

import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { MobileApp } from '../../src/mobile/MobileApp'
import { openRow } from './open-row'

const session = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const note = 'Check this report.'
const warning = 'Clear failed. The files are still on this draft.'
const conflict = { code: 'DRAFT_CONFLICT', message: 'The files changed. Check the draft and try again.' }
const dialog = () => screen.queryByRole('dialog', { name: 'Review draft files' })

async function submitted(action: 'Send' | 'Queue', state: 'waiting' | 'unconfirmed' | 'before record') {
  const { port, controls } = fakeHost()
  controls.reachAsPhone({ rights: ['session.view', 'agent.prompt', 'files.upload'] })
  const files = controls.pairedUploads
  files.keep(session, {
    transfer_id: '8a7b6c50-22bb-4c3d-8e4f-000000000801', environment_id: '3f1a2c40-11aa-4b2c-9d3e-000000000001',
    original_file_name: 'report.pdf', byte_len: '1024', content_digest: 'a'.repeat(43), session_id: session,
    declared_media_type: 'application/pdf', presented_as_image: false, preview: null,
    published_at_ms: '1', expires_at_ms: '4102444800000', submitted: false
  })
  const person = userEvent.setup()
  const end = vi.spyOn(port, 'draftEnd')
  const read = vi.spyOn(port, 'draftRead')
  render(<AppProvider port={port}><MobileApp surface="android" storage={null} /></AppProvider>)
  await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
  await openRow(person)
  const field = await screen.findByRole('textbox', { name: 'Message this session' })
  await waitFor(() => expect(screen.getByTestId('upload-line')).toHaveTextContent('Added to this draft'))
  await person.type(field, note)
  if (state === 'waiting') controls.holdSendsAsReceived()
  else if (state === 'before record') files.interruptNextPrompt()
  else controls.leaveNextSendUnconfirmed()
  if (action === 'Queue') await person.click(screen.getByRole('button', { name: 'More ways to send' }))
  await person.click(await screen.findByRole('button', { name: action }))
  await waitFor(() => expect(controls.readActions.length).toBeGreaterThan(0))
  const original = structuredClone(files.kept(session))
  expect(original.submittedActionId).toBeTruthy()
  expect(controls.readActions[0]).toBe(original.submittedActionId)
  expect(controls.submissions).toBe(1)
  expect(screen.queryByRole('button', { name: 'Check draft files' })).toBeNull()
  const remove = await screen.findByRole('button', { name: /^Remove report[.]pdf/ })
  await waitFor(() => expect(remove).toBeEnabled())
  expect(end).not.toHaveBeenCalled()
  expect(read).not.toHaveBeenCalled()
  // The way off the phone shows at once, whatever the host has or has not said.
  const local = await screen.findByRole('button', { name: 'Remove from phone' })
  await waitFor(() => expect(local).toBeEnabled())
  return { files, field, controls, end, read, original, person, remove }
}

for (const action of ['Send', 'Queue'] as const) {
  for (const state of ['waiting', 'unconfirmed'] as const) {
    it('explains a refused Clear after Remove while ' + action + ' is ' + state, async () => {
      const { files, field, controls, end, read, original, person, remove } = await submitted(action, state)
      files.refuseNextEnd(conflict)
      await person.click(remove)
      const review = await screen.findByRole('dialog', { name: 'Review draft files' })
      expect(review).toHaveTextContent('report.pdf')
      expect(end).toHaveBeenCalledTimes(1)
      expect(read).toHaveBeenCalledTimes(1)
      expect(screen.queryByText(warning)).toBeNull()
      const clear = within(review).getByRole('button', { name: 'Clear draft files' })
      await waitFor(() => expect(clear).toBeEnabled())
      files.refuseNextEnd(conflict)
      await person.click(clear)
      await waitFor(() => expect(review).not.toBeInTheDocument())
      await waitFor(() => expect(dialog() || screen.queryByText(warning)).not.toBeNull())
      expect(end).toHaveBeenCalledTimes(2)
      expect(read).toHaveBeenCalledTimes(2)
      for (const call of [...end.mock.calls, ...read.mock.calls]) {
        expect(call[2]).toEqual({
          opening: controls.standings.tokenOf(session),
          expected: { draftId: original.draftId, revision: original.revision,
            transferIds: ['8a7b6c50-22bb-4c3d-8e4f-000000000801'] }
        })
      }
      expect(files.kept(session)).toEqual(original)
      expect(files.ended).toEqual([])
      expect(controls.submissions).toBe(1)
      expect(field).toHaveValue(note)
      expect(field).not.toHaveFocus()
      expect(dialog() === null, 'An unchanged refusal must not reopen the same list').toBe(true)
      expect(screen.getByText(warning)).toBeVisible()
      const spoken = [...document.querySelectorAll('[data-announcements][aria-live="polite"] p')]
        .filter((p) => p.textContent === warning)
      expect(spoken).toHaveLength(1)
      expect(spoken[0].closest('[aria-hidden="true"], [inert], [role="dialog"]')).toBeNull()
      // The refusal leaves the host's draft in place and Remove from phone stays the way off the phone.
      expect(screen.getByRole('button', { name: 'Remove from phone' })).toBeEnabled()
      await person.click(screen.getByRole('button', { name: 'Dismiss' }))
      await waitFor(() => expect(screen.queryByText(warning)).toBeNull())
      expect(dialog()).toBeNull()
      expect(end).toHaveBeenCalledTimes(2)
      expect(read).toHaveBeenCalledTimes(2)
    })
  }
}

it('still removes a file directly when the host accepts Remove', async () => {
  const { files, person, end, read, controls, remove, field } = await submitted('Send', 'before record')
  await person.click(remove)
  await waitFor(() => expect(files.ended).toEqual([session]))
  expect(read).not.toHaveBeenCalled()
  expect(end).toHaveBeenCalledTimes(1)
  expect(dialog()).toBeNull()
  expect(screen.queryByText(warning)).toBeNull()
  expect(controls.submissions).toBe(1)
  expect(field).toHaveValue(note)
})
