import { act, cleanup, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, expect, it, vi } from 'vitest'

import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { MobileApp } from '../../src/mobile/MobileApp'
import { restore } from '../../src/mobile/model/lifecycle'
import { deviceStore, SUBMISSIONS_KEY } from '../../src/mobile/model/store'
import { openRow } from './open-row'

const session = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const transfer = '8a7b6c50-22bb-4c3d-8e4f-000000000801'
const rights = ['session.view', 'agent.prompt', 'files.upload'] as const
const note = 'Check this report.'
const restricted = 'The earlier prompt is unconfirmed. Reopen with permission to check it.'
const pending = 'The host is still processing the earlier prompt.'
const field = () => screen.getByRole('textbox', { name: 'Message this session' })
const send = () => screen.getByRole('button', { name: /^Send$/ })
const saved = () => restore(deviceStore(localStorage)).submissions

afterEach(() => {
  cleanup()
  localStorage.removeItem(SUBMISSIONS_KEY)
  localStorage.removeItem('kr.mobile.run')
})

async function submitted(tracked: boolean) {
  const { port, controls } = fakeHost()
  controls.reachAsPhone({ rights })
  controls.setConfirmations({ ceremony: 'touch_id', requests: [], hosts_known: true })
  const files = controls.pairedUploads
  files.keep(session, {
    transfer_id: transfer, environment_id: '3f1a2c40-11aa-4b2c-9d3e-000000000001',
    original_file_name: 'report.pdf', byte_len: '1024', content_digest: 'a'.repeat(43), session_id: session,
    declared_media_type: 'application/pdf', presented_as_image: false, preview: null,
    published_at_ms: '1', expires_at_ms: '4102444800000', submitted: false
  })
  const mount = async () => {
    render(<AppProvider port={port} uploadPollMs={10}><MobileApp surface="ios" storage={localStorage} /></AppProvider>)
    const person = userEvent.setup()
    await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
    return person
  }
  const read = vi.spyOn(port, 'actionRead')
  const edit = vi.spyOn(port, 'draftSetText')
  const submit = vi.spyOn(port, 'composerSubmit')
  const queue = vi.spyOn(port, 'composerQueue')
  const end = vi.spyOn(port, 'draftEnd')
  const first = await mount()
  await openRow(first)
  await waitFor(() => expect(screen.getByTestId('upload-line')).toHaveTextContent('Added to this draft'))
  const opening = controls.standings.tokenOf(session)
  expect(opening).toBeTruthy()
  if (tracked) controls.holdSendsAsReceived()
  else controls.leaveNextSendUnconfirmed()
  await first.type(field(), note)
  await first.click(send())
  await waitFor(() => expect(read).toHaveBeenCalledTimes(1))
  const marker = structuredClone(files.kept(session))
  const id = marker.submittedActionId
  if (!id) throw new Error('No paired prompt marker')
  await waitFor(() => expect(saved()).toMatchObject([{
    actionId: id, text: note, pairedDraft: { draftId: marker.draftId, revision: marker.revision, transferIds: [transfer] }
  }]))
  await waitFor(() => expect(controls.drafts.all().map(d => d.text)).toEqual([note]))
  expect(read.mock.calls[0]).toEqual([{ session_id: session, action_id: id }, opening, 'pairedDraft'])
  cleanup()
  expect(controls.standings.tokenOf(session)).toBeUndefined()
  if (!tracked) localStorage.removeItem(SUBMISSIONS_KEY)
  expect(saved().map(s => s.actionId)).toEqual(tracked ? [id] : [])
  read.mockClear()
  const local = vi.spyOn(port, 'draftCreate')
  const unchanged = () => {
    expect(files.kept(session)).toEqual(marker)
    expect(files.textOf(session)).toBe(note)
    expect(controls.submissions).toBe(1)
    expect(submit).toHaveBeenCalledTimes(1)
    expect(edit).toHaveBeenCalledTimes(1)
    expect(queue).not.toHaveBeenCalled()
    expect(end).not.toHaveBeenCalled()
    expect(files.ended).toEqual([])
  }
  unchanged()
  return { controls, mount, id, opening, read, local, unchanged }
}

for (const scope of ['no upload right', 'a share'] as const) {
  for (const tracked of [false, true]) {
    it('protects ' + (tracked ? 'a tracked pending prompt' : 'a marker without a submission') + ' after restart under ' + scope, async () => {
      const { controls, mount, id, opening, read, local, unchanged } = await submitted(tracked)
      const shared = scope === 'a share'
      if (!shared) controls.setRights(['session.view', 'agent.prompt'])
      const grant = shared ? controls.sharing.hold({ actions: rights, live: true }).grant.grant_id : null
      controls.readReceiptsAs('accepted')
      const person = await mount()
      if (shared) {
        const list = await screen.findByTestId('shared-with-you')
        await person.click(await within(list).findByRole('button', { name: /Session 3 · Studio/ }))
        await person.click(await screen.findByRole('tab', { name: 'Chat' }))
      } else await openRow(person)
      const limited = controls.standings.tokenOf(session)
      expect(limited).toBeTruthy()
      expect(limited).not.toBe(opening)
      expect(controls.standings.opens.at(-1)).toEqual({ sessionId: session, opening: limited, grantId: grant })
      await waitFor(() => expect(local).toHaveBeenCalled())
      await waitFor(() => expect(field()).toHaveValue(note))
      await screen.findByTestId('upload-line')
      const ordinary = send()
      const more = await screen.findByRole('button', { name: 'More ways to send' })
      await person.click(more)
      const queued = await screen.findByRole('button', { name: /^Queue$/ })
      const queueBlocked = queued.hasAttribute('disabled')
      await person.keyboard('{Escape}')
      await waitFor(() => expect(queued).not.toBeInTheDocument())
      unchanged()
      const warning = screen.queryByText(restricted)
      expect({
        sendBlocked: ordinary.hasAttribute('disabled'), queueBlocked, warning: !!warning,
        retry: !!screen.queryByTestId('composer-send-anyway'), lookups: read.mock.calls.length
      }, 'A restricted opening must retain the prompt hold').toEqual({
        sendBlocked: true, queueBlocked: true, warning: true, retry: false, lookups: 0
      })
      expect(warning).toBeVisible()
      expect(warning).toHaveAttribute('role', 'status')
      expect(send()).toBeDisabled()
      await person.click(send())
      expect(read).not.toHaveBeenCalled()
      unchanged()

      // A share cannot become a pairing when its computer grants more rights.
      if (shared) {
        await person.click(screen.getByRole('button', { name: /^Back to sessions/ }))
        await waitFor(() => expect(controls.standings.tokenOf(session)).toBeUndefined())
        await openRow(person)
      } else act(() => { controls.setRights(rights) })
      await waitFor(() => expect(screen.getByText(pending)).toBeVisible(), { timeout: 3000 })
      const current = controls.standings.tokenOf(session)
      expect(current).toBeTruthy()
      if (shared) expect(current).not.toBe(limited)
      expect(controls.standings.opens.at(-1)).toEqual({ sessionId: session, opening: current, grantId: null })
      const ask = [{ session_id: session, action_id: id }, current, 'pairedDraft']
      expect(read.mock.calls).toEqual([ask])
      expect(screen.queryByText(restricted)).toBeNull()
      expect(screen.queryByTestId('composer-send-anyway')).toBeNull()
      expect(send()).toBeDisabled()
      expect(field()).toHaveValue(note)
      unchanged()
    }, 20000)
  }
}
