import { act, cleanup, fireEvent, render, screen, within } from '@testing-library/react'
import { afterEach, expect, it, vi } from 'vitest'

import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { MobileApp } from '../../src/mobile/MobileApp'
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
const local = () => within(review()).getByRole('button', { name: 'Remove from phone' })
const click = (target: HTMLElement) => fireEvent.click(target, { detail: 0 })

afterEach(() => {
  cleanup()
  vi.useRealTimers()
})

async function advance(ms = 0) {
  await act(async () => { await vi.advanceTimersByTimeAsync(ms) })
}

async function composer() {
  vi.useFakeTimers()
  const { port, controls } = fakeHost()
  controls.reachAsPhone({ rights: ['session.view', 'agent.prompt', 'files.upload'] })
  const files = controls.pairedUploads
  files.keep(session, file)
  const draftId = files.kept(session).draftId
  if (!draftId) throw new Error('Missing fixture draft')
  const end = vi.spyOn(port, 'draftEnd')
  const read = vi.spyOn(port, 'draftRead')
  render(<AppProvider port={port}><MobileApp surface="android" storage={null} /></AppProvider>)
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
  return { controls, files, draftId, field, end, read, submit }
}

for (const action of ['Send', 'Queue'] as const) {
  it('removes only the phone copy after a recorded refusal of ' + action, async () => {
    const { files, controls, draftId, field, end, read, submit } = await composer()
    files.refuseNextPrompt()
    await submit(action)
    expect(files.recorded(draftId)).toBe(true)
    const before = structuredClone(files.kept(session))
    expect(before.submittedActionId).toBeNull()
    const press = { opening: controls.standings.tokenOf(session),
      expected: { draftId, revision: before.revision, transferIds: [transfer] } }
    click(remove())
    await advance()
    expect(end.mock.calls[0][2]).toStrictEqual(press)
    expect(read.mock.calls[0][2]).toStrictEqual(press)
    expect(review()).toHaveTextContent('report.pdf')
    expect(local()).toBeDisabled()
    expect(review()).toHaveTextContent('The computer keeps its record of these files.')
    expect(within(review()).queryByRole('button', { name: 'Clear draft files' })).toBeNull()
    click(local())
    await advance(SETTLE_MS + 1)
    expect(local()).toBeEnabled()
    expect(end).toHaveBeenCalledTimes(1)
    click(button('Back to draft'))
    await advance(SETTLE_MS + 1)
    expect(files.kept(session)).toEqual(before)
    expect(files.ended).toEqual([])
    expect(controls.submissions).toBe(1)

    const edited = action === 'Send' ? note : 'My later edit.'
    fireEvent.change(field, { target: { value: edited } })
    await advance(SETTLE_MS + 1)
    click(remove())
    await advance()
    await advance(SETTLE_MS + 1)
    const answer = read.mock.settledResults[1]
    if (answer?.type !== 'fulfilled' || !answer.value?.localRelease) throw new Error('Missing native offer')
    const choice = local()
    expect(choice).toBeEnabled()
    fireEvent.keyDown(choice, { key: ' ' })
    fireEvent.keyUp(choice, { key: ' ' })
    await advance()
    await advance(SETTLE_MS + 1)
    expect(end).toHaveBeenCalledTimes(3)
    expect(end.mock.calls[1][2]).toStrictEqual(press)
    expect(end.mock.calls[2]).toEqual([
      end.mock.calls[1][0], session, { ...press, localRelease: answer.value.localRelease }, end.mock.calls[1][3]
    ])
    expect(files.kept(session).made).toBe(false)
    expect(files.recorded(draftId)).toBe(true)
    expect(files.ended).toEqual([])
    expect(screen.queryByTestId('m-upload')).toBeNull()
    expect(field).not.toHaveFocus()
    expect(field).toHaveValue(edited)
    expect(controls.submissions).toBe(1)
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
  const { controls, files, field, end } = await composer()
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
  expect(end.mock.calls[1][2]).not.toHaveProperty('localRelease')
  expect(files.kept(session)).toEqual(before)
  expect(field).toHaveValue(note)
  expect(controls.submissions).toBe(0)
})

it('keeps later files when the local decision goes stale before release', async () => {
  const { files, submit, end, read, controls, field, draftId } = await composer()
  files.refuseNextPrompt()
  await submit('Send')
  click(remove())
  await advance()
  await advance(SETTLE_MS + 1)
  const choice = local()
  fireEvent.keyDown(choice, { key: 'Enter' })
  files.keep(session, { ...file, transfer_id: '8a7b6c50-22bb-4c3d-8e4f-000000000802', original_file_name: 'later.pdf' })
  const changed = structuredClone(files.kept(session))
  fireEvent.keyUp(choice, { key: 'Enter' })
  await advance()
  expect(end).toHaveBeenCalledTimes(2)
  expect(end.mock.calls[1][2]).toHaveProperty('localRelease')
  expect(read).toHaveBeenCalledTimes(1)
  expect(files.kept(session)).toEqual(changed)
  expect(files.ended).toEqual([])
  expect(files.recorded(draftId)).toBe(true)
  expect(controls.submissions).toBe(1)
  expect(field).toHaveValue(note)
  expect(screen.queryByRole('button', { name: 'Remove from phone' })).toBeNull()
})

it('never offers removal from the phone while a submitted prompt is pending', async () => {
  const { files, submit, controls, end, field } = await composer()
  controls.holdSendsAsReceived()
  await submit('Send')
  const before = structuredClone(files.kept(session))
  expect(before.submittedActionId).toBeTruthy()
  click(remove())
  await advance()
  await advance(SETTLE_MS + 1)
  expect(within(review()).queryByRole('button', { name: 'Remove from phone' })).toBeNull()
  expect(files.kept(session)).toEqual(before)
  expect(files.ended).toEqual([])
  expect(end).toHaveBeenCalledTimes(1)
  expect(field).toHaveValue(note)
})
