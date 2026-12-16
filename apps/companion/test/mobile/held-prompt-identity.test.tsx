import { createRef, useImperativeHandle, type Ref } from 'react'
import { afterEach, expect, it, vi } from 'vitest'
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'

import { AppProvider, useApp } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { MobileApp } from '../../src/mobile/MobileApp'
import { SETTLE_MS } from '../../src/mobile/session/settle'
import { edit } from '../../src/model/drafts'
import { openRow } from './open-row'

const session = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const files = ['af42bd2c-58a9-472e-86ae-71defbd970aa', 'af42bd2c-58a9-472e-86ae-71defbd970bb']
const text = 'Keep this order'
const signedIn = (mark: string) => ({
  state: 'signed_in' as const, email: null, name: null, usage_readable: false, machines_readable: false,
  generation: 'g', mark, outcome: null
})
type Stores = Pick<ReturnType<typeof useApp>, 'drafts' | 'uploads' | 'account'>
type Choice = 'Send' | 'Queue'

afterEach(cleanup)

function Probe({ expose }: { expose: Ref<Stores> }) {
  const { drafts, uploads, account } = useApp()
  useImperativeHandle(expose, () => ({ drafts, uploads, account }), [drafts, uploads, account])
  return null
}

async function open(choice: Choice, withFiles = false) {
  const { port, controls } = fakeHost()
  controls.reachAsPhone({ rights: ['session.view', 'files.upload', 'agent.prompt', 'terminal.input'] })
  controls.account.set(signedIn('aa'))
  if (withFiles) {
    const environment = (await port.connectionState()).environment_id!
    for (const [index, id] of files.entries()) {
      controls.pairedUploads.keep(session, {
        transfer_id: id, environment_id: environment, session_id: session, byte_len: '9',
        content_digest: id.slice(-1).repeat(64), declared_media_type: 'application/pdf',
        original_file_name: String(index) + '.pdf', presented_as_image: false, preview: null,
        published_at_ms: '1', expires_at_ms: '4102444800000', submitted: false
      })
    }
  }
  const submit = vi.spyOn(port, 'composerSubmit')
  const queue = vi.spyOn(port, 'composerQueue')
  const setText = vi.spyOn(port, 'draftSetText')
  const read = vi.spyOn(port, 'draftCreate')
  const stores = createRef<Stores>()
  render(
    <AppProvider port={port}>
      <Probe expose={stores} />
      <MobileApp surface="ios" storage={null} />
    </AppProvider>
  )
  const person = userEvent.setup()
  await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
  await openRow(person)
  const field = await screen.findByRole('textbox', { name: 'Message this session' })
  const app = stores.current
  if (!app) throw new Error('missing composer stores')
  await waitFor(() => {
    expect(app.account.current).toBe('aa')
    expect(read).toHaveBeenCalled()
    expect(app.uploads.ready(session)).toBe(true)
  })
  await act(async () => { await new Promise<void>((done) => setTimeout(done, SETTLE_MS + 30)) })
  const button = async () => {
    if (choice === 'Queue') await person.click(screen.getByRole('button', { name: 'More ways to send' }))
    const control = await screen.findByRole('button', { name: choice })
    expect(control).toBeEnabled()
    act(() => { control.focus() })
    return control
  }
  const quiet = async () => {
    await act(async () => {
      await app.drafts.settled()
      await new Promise<void>((done) => setTimeout(done, 0))
    })
    expect(submit).not.toHaveBeenCalled()
    expect(queue).not.toHaveBeenCalled()
    expect(setText).not.toHaveBeenCalled()
  }
  return { ...app, controls, port, field, quiet, button, setText, prompt: choice === 'Send' ? submit : queue }
}

function releaseSpace(control: HTMLElement) {
  expect(control).toBeEnabled()
  if (fireEvent.keyUp(control, { key: ' ' })) fireEvent.click(control, { detail: 0 })
}

for (const choice of ['Send', 'Queue'] as const) {
  it(`invalidates ${choice} when the same two files return to their first order`, async () => {
    const { drafts, field, button, quiet, prompt, setText } = await open(choice, true)
    fireEvent.change(field, { target: { value: text } })
    await quiet()
    const control = await button()
    const before = drafts.draft(session)
    const order = () => drafts.draft(session).attachments.map((item) => item.transferId)
    expect(order()).toEqual(files)
    fireEvent.keyDown(control, { key: ' ' })
    for (const expected of [[...files].reverse(), files]) {
      act(() => drafts.update(session, (draft) => ({ ...draft, attachments: [...draft.attachments].reverse() })))
      expect(order()).toEqual(expected)
      expect(drafts.draft(session).revision).toBe(before.revision)
      expect(control).toBeEnabled()
    }
    releaseSpace(control)
    await quiet()
    expect(field).toHaveValue(text)
    expect(control).toHaveFocus()
    fireEvent.keyDown(control, { key: ' ' })
    releaseSpace(control)
    await waitFor(() => expect(prompt).toHaveBeenCalledTimes(1))
    expect(setText.mock.calls[0][2].expected.transferIds).toEqual(files)
    expect(prompt.mock.calls[0][0].expected?.transferIds).toEqual(files)
  })

  it(`rejects a held ${choice} after an account round trip without a file reset or a render`, async () => {
    const { controls, account, uploads, field, button, quiet, prompt } = await open(choice)
    fireEvent.change(field, { target: { value: text } })
    await quiet()
    const control = await button()
    const cycle = uploads.cycle
    fireEvent.keyDown(control, { key: ' ' })
    act(() => {
      controls.account.set(signedIn('bb'))
      expect(account.current).toBe('bb')
      controls.account.set(signedIn('aa'))
      expect(account.current).toBe('aa')
    })
    releaseSpace(control)
    await quiet()
    expect(uploads.cycle).toBe(cycle)
    expect(field).toHaveValue(text)
    fireEvent.click(control, { detail: 0 })
    await waitFor(() => expect(prompt).toHaveBeenCalledTimes(1))
    expect(prompt.mock.calls[0][0].text).toBe(text)
  })

  it(`invalidates ${choice} if the draft target changes and returns`, async () => {
    const { drafts, field, button, quiet, prompt } = await open(choice)
    fireEvent.change(field, { target: { value: text } })
    await quiet()
    const control = await button()
    const target = drafts.draft(session).target
    expect(target.agentBindingRevision).not.toBeNull()
    fireEvent.keyDown(control, { key: ' ' })
    act(() => drafts.update(session, (draft) => ({
      ...draft, target: { ...target, agentBindingRevision: '921' }
    })))
    expect(control).toBeDisabled()
    act(() => drafts.update(session, (draft) => ({ ...draft, target })))
    expect(control).toBeEnabled()
    releaseSpace(control)
    await quiet()
    fireEvent.click(control, { detail: 0 })
    await waitFor(() => expect(prompt).toHaveBeenCalledTimes(1))
    expect(prompt.mock.calls[0][0].target.binding_revision).toBe(target.agentBindingRevision)
  })

  it(`keeps an undone edit, a cancelled pointer and Enter repeat out of ${choice}`, async () => {
    const { drafts, field, button, quiet, prompt } = await open(choice)
    fireEvent.change(field, { target: { value: text } })
    await quiet()
    const control = await button()
    fireEvent.keyDown(control, { key: ' ' })
    for (const next of ['A replacement', text]) {
      act(() => drafts.update(session, (draft) => edit(draft, next, Date.now())))
      expect(field).toHaveValue(next)
    }
    releaseSpace(control)
    await quiet()
    const finger = { pointerId: 3, button: 0, isPrimary: true, pointerType: 'touch', clientX: 0, clientY: 0 }
    fireEvent.pointerDown(control, finger)
    fireEvent.pointerCancel(control, finger)
    fireEvent.pointerUp(control, finger)
    fireEvent.click(control, { detail: 1 })
    expect(fireEvent.keyDown(control, { key: 'Enter', repeat: true })).toBe(false)
    fireEvent.keyUp(control, { key: 'Enter' })
    await quiet()
    // Native Send clicks on Enter down. The sheet commits on key up instead.
    const native = fireEvent.keyDown(control, { key: 'Enter' })
    expect(native).toBe(choice === 'Send')
    if (native) fireEvent.click(control, { detail: 0 })
    fireEvent.keyUp(control, { key: 'Enter' })
    await waitFor(() => expect(prompt).toHaveBeenCalledTimes(1))
    expect(prompt.mock.calls[0][0].text).toBe(text)
  })

  const copy = choice === 'Queue'
  it(copy ? 'rejects a replacement record during Queue' : 'keeps a first save during Send', async () => {
    const { port, drafts, controls, field, button, quiet, prompt } = await open(choice)
    if (copy) {
      fireEvent.change(field, { target: { value: 'First version' } })
      await quiet()
    }
    const prior = controls.drafts.all().find((row) => row.text === 'First version')
    expect(prior !== undefined).toBe(copy)
    let finish = () => {}
    const held = new Promise<void>((done) => { finish = done })
    const save = port.deviceDraftSave.bind(port)
    const delayed = vi.spyOn(port, 'deviceDraftSave').mockImplementationOnce(async (request) => {
      if (prior) controls.drafts.save({ ...prior, expectedRevision: prior.revision, text: 'Other window' })
      const answer = await save(request)
      await held
      return answer
    })
    fireEvent.change(field, { target: { value: text } })
    await waitFor(() => expect(delayed).toHaveBeenCalledOnce())
    const control = await button()
    fireEvent.keyDown(control, { key: ' ' })
    const before = drafts.draft(session)
    expect(before.stored?.id).toBe(prior?.id)
    await act(async () => {
      finish()
      await drafts.settled()
    })
    expect(drafts.draft(session).stored?.id).not.toBe(before.stored?.id)
    expect(drafts.draft(session).revision).toBe(before.revision)
    releaseSpace(control)
    if (copy) {
      await quiet()
      fireEvent.click(control, { detail: 0 })
    }
    await waitFor(() => expect(prompt).toHaveBeenCalledTimes(1))
    expect(prompt.mock.calls[0][0].text).toBe(text)
  })
}
