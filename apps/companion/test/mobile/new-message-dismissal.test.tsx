import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, expect, it, vi } from 'vitest'

import { RECEIPT_READ_FIRST_MS } from '../../src/app/receipts'
import { AppProvider } from '../../src/app/state'
import { BackStackProvider } from '../../src/components/back-stack'
import { fakeHost } from '../../src/host/fake'
import { MobileApp } from '../../src/mobile/MobileApp'
import { SUBMISSIONS_KEY } from '../../src/mobile/model/store'
import { openRow } from './open-row'

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const NOTE = 'Check this report.'
const NEW = 'Read the log.\nCheck the dates.'
const touch = { pointerId: 7, button: 0, pointerType: 'touch', isPrimary: true, clientX: 0, clientY: 0 }

// The sheet hands the focus back in a clean-up that React runs after the sheet has left the page,
// so a check made the moment the sheet is gone can come first on a loaded machine.
const composerLineHasFocus = () =>
  waitFor(() => expect(document.querySelector('.ms-composer-line')).toHaveFocus(), { timeout: 3000 })

// The receipt reader reads again RECEIPT_READ_FIRST_MS after a read has answered. A case that runs
// longer than that on a loaded machine would count one read more than its presses and the page's
// returns to view made, so the cases hold that one timer off. Every other timer runs as it does.
function holdReceiptReader() {
  const real = globalThis.setTimeout.bind(globalThis)
  vi.spyOn(globalThis, 'setTimeout').mockImplementation((handler: TimerHandler, delay?: number, ...rest: unknown[]) =>
    delay === RECEIPT_READ_FIRST_MS ? 0 : real(handler, delay, ...rest))
}

afterEach(() => {
  cleanup()
  vi.restoreAllMocks()
  localStorage.removeItem(SUBMISSIONS_KEY)
  localStorage.removeItem('kr.mobile.run')
})

// Restore an actual phone draft after one unanswered file prompt on the scripted host.
async function writing(value = NEW, surface: 'android' | 'ios' = 'android') {
  const { controls, port } = fakeHost()
  controls.reachAsPhone({ rights: ['session.view', 'agent.prompt', 'files.upload'] })
  const files = controls.pairedUploads
  const transfer = '8a7b6c50-22bb-4c3d-8e4f-000000000805'
  const upload = files.send({ name: 'report.pdf', bytes: new Uint8Array(9) }, SESSION, transfer)
  files.finish(transfer)
  files.keep(SESSION, await upload)
  const person = userEvent.setup()
  const mount = async () => {
    render(
      <AppProvider port={port} uploadPollMs={10}>
        <BackStackProvider source={port}><MobileApp surface={surface} storage={localStorage} /></BackStackProvider>
      </AppProvider>
    )
    await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
    await openRow(person)
  }
  const send = vi.spyOn(port, 'composerSubmit')
  const queue = vi.spyOn(port, 'composerQueue')
  const read = vi.spyOn(port, 'actionRead')
  holdReceiptReader()
  controls.leaveNextSendUnconfirmed()
  await mount()
  await waitFor(() => expect(screen.getByTestId('upload-line')).toHaveTextContent('Added to this draft'))
  await person.type(screen.getByRole('textbox', { name: 'Message this session' }), NOTE)
  await person.click(screen.getByRole('button', { name: 'Send' }))
  await waitFor(() => expect(read).toHaveBeenCalledTimes(1))
  await waitFor(() => expect(controls.drafts.all().map(d => d.text)).toEqual([NOTE]))
  const marker = files.kept(SESSION)
  expect(marker.submittedActionId).toBeTruthy()
  cleanup()
  read.mockRejectedValueOnce(new Error('Receipt unavailable'))
  await mount()
  const open = async () => {
    await person.click(await screen.findByRole('button', { name: 'Review earlier prompt' }))
    const sheet = await screen.findByRole('dialog', { name: 'Review earlier prompt' })
    await person.click(within(sheet).getByRole('button', { name: 'Write a new message' }))
    const field = await within(sheet).findByRole('textbox', { name: 'New message' })
    expect(field).toHaveValue('')
    expect(field).toHaveFocus()
    return { sheet, field }
  }
  const { sheet, field } = await open()
  await waitFor(() => expect(sheet).toHaveAttribute('data-presentation', 'here'))
  expect(read).toHaveBeenCalledTimes(2)
  const preserved = () => {
    expect(controls.appLeft.count).toBe(0)
    expect(send).toHaveBeenCalledTimes(1)
    expect(queue).not.toHaveBeenCalled()
    expect(controls.submissions).toBe(1)
    expect(controls.queuedParams).toEqual([])
    expect(files.kept(SESSION)).toEqual(marker)
    expect(files.ended).toEqual([])
    expect(controls.drafts.all().map(d => d.text)).toEqual([NOTE])
    expect(localStorage.getItem(SUBMISSIONS_KEY)).not.toContain('Read the log.')
  }
  if (value) fireEvent.change(field, { target: { value } })
  expect(field).toHaveValue(value)
  const selected = field as HTMLTextAreaElement
  selected.setSelectionRange(2, 16, 'backward')
  const range = [selected.selectionStart, selected.selectionEnd, selected.selectionDirection]
  const restored = () => {
    expect(screen.getByRole('dialog', { name: 'Review earlier prompt' })).toBe(sheet)
    const area = within(sheet).getByRole<HTMLTextAreaElement>('textbox', { name: 'New message' })
    expect(area).toHaveFocus()
    expect(area).toHaveValue(value)
    expect([area.selectionStart, area.selectionEnd, area.selectionDirection]).toEqual(range)
    preserved()
  }
  const button = (name: string) => within(sheet).getByRole('button', { name })
  const back = () => { act(() => { controls.pressBack() }) }
  const scrim = () => fireEvent.click(screen.getByTestId('sheet-scrim'), { detail: 1 })
  const escape = () => fireEvent.keyDown(document, { key: 'Escape' })
  const swipe = () => {
    const grip = within(sheet).getByTestId('sheet-grip')
    fireEvent.pointerDown(grip, touch)
    fireEvent.pointerMove(grip, { ...touch, clientY: 200 })
    fireEvent.pointerUp(grip, { ...touch, clientY: 280 })
    fireEvent.click(grip, { detail: 1 })
  }
  const asked = () => {
    expect(sheet.isConnected && sheet.dataset.open === 'true', 'Nonempty editor closed without a decision').toBe(true)
    expect(screen.getByRole('alertdialog', { name: 'Discard new message?' })).toBe(sheet)
    expect(sheet).toHaveAttribute('aria-modal', 'true')
    expect(sheet).toHaveAccessibleDescription('This discards only your new message.')
    expect(button('Keep editing')).toHaveFocus()
    expect(within(sheet).queryByRole('textbox')).toBeNull()
    expect(within(sheet).queryByRole('button', { name: /^(Send|Queue) new message$/ })).toBeNull()
    preserved()
  }
  return { controls, person, read, open, sheet, button, back, scrim, escape, swipe, asked, restored, preserved }
}

for (const route of ['Back to draft', 'swipe', 'scrim', 'Escape', 'platform Back']) {
  it('protects the new message on ' + route, async () => {
    const { person, button, back, scrim, escape, swipe, asked, restored, read } = await writing()
    expect(button('Send new message')).toBeEnabled()
    if (route === 'Back to draft') await person.click(button(route))
    if (route === 'swipe') swipe()
    if (route === 'scrim') scrim()
    if (route === 'Escape') escape()
    if (route === 'platform Back') back()
    asked()
    if (route === 'Back to draft') await person.click(button('Keep editing'))
    if (route === 'swipe') await person.click(button('Cancel discard'))
    if (route === 'scrim') scrim()
    if (route === 'Escape') escape()
    if (route === 'platform Back') back()
    restored()
    const submit = button('Send new message')
    expect(submit).toBeDisabled()
    fireEvent.click(submit, { detail: 0 })
    await waitFor(() => expect(submit).toBeEnabled(), { timeout: 2500 })
    expect(read).toHaveBeenCalledTimes(2)
    restored()
  }, 20000)
}

it('requires a fresh Discard press and leaves the original file prompt intact', async () => {
  const { sheet, escape, asked, button, preserved, person, open } = await writing()
  escape()
  asked()
  const discard = button('Discard')
  expect(discard).toBeDisabled()
  fireEvent.pointerDown(discard, touch)
  await waitFor(() => expect(discard).toBeEnabled(), { timeout: 2500 })
  fireEvent.pointerUp(discard, touch)
  fireEvent.click(discard, { detail: 1 })
  fireEvent.pointerDown(discard, touch)
  fireEvent.pointerCancel(discard, touch)
  fireEvent.pointerUp(discard, touch)
  fireEvent.click(discard, { detail: 1 })
  asked()
  await person.click(discard)
  await waitFor(() => expect(sheet).not.toBeInTheDocument(), { timeout: 3000 })
  await composerLineHasFocus()
  expect(screen.getByRole('textbox', { name: 'Message this session' })).toHaveValue(NOTE)
  expect(screen.getByTestId('m-upload')).toHaveTextContent('report.pdf')
  preserved()
  await open()
  preserved()
}, 20000)

it('keeps spaces when the person swipes away the question', async () => {
  const { back, swipe, asked, restored, button } = await writing('   ')
  back()
  asked()
  swipe()
  restored()
  expect(button('Send new message')).toBeDisabled()
}, 20000)

it('cancels an outstanding check even after returning to the same message', async () => {
  const { read, button, escape, asked, restored, person } = await writing()
  let release = () => {}
  const pending = new Promise<void>(resolve => { release = resolve })
  read.mockImplementationOnce(async () => {
    await pending
    throw new Error('Receipt unavailable')
  })
  await person.click(button('Send new message'))
  await waitFor(() => expect(read).toHaveBeenCalledTimes(3))
  escape()
  asked()
  await person.click(button('Keep editing'))
  await waitFor(() => expect(button('Send new message')).toBeEnabled(), { timeout: 2500 })
  await act(async () => { release(); await pending })
  restored()
}, 20000)

it('keeps a late receipt for review after cancelling discard', async () => {
  const { controls, read, button, back, asked, restored, sheet, person } = await writing()
  back()
  asked()
  controls.readReceiptsAs('unknown')
  await act(async () => { document.dispatchEvent(new Event('visibilitychange')) })
  await waitFor(() => expect(read).toHaveBeenCalledTimes(3))
  await within(sheet).findByText('The earlier prompt is unconfirmed. Sending again could run it twice.')
  asked()
  await person.click(button('Keep editing'))
  restored()
  expect(button('Send new message')).toBeDisabled()
  const review = button('Review result')
  expect(review).toBeDisabled()
  await waitFor(() => expect(review).toBeEnabled(), { timeout: 2500 })
  expect(button('Send new message')).toBeDisabled()
  restored()
}, 20000)

it('closes an empty new message directly', async () => {
  const { sheet, back, preserved } = await writing('')
  back()
  expect(screen.queryByRole('alertdialog')).toBeNull()
  await waitFor(() => expect(sheet).not.toBeInTheDocument(), { timeout: 3000 })
  expect(screen.getByRole('textbox', { name: 'Message this session' })).toHaveValue(NOTE)
  preserved()
}, 20000)

async function confirmDiscard(surface: 'android' | 'ios') {
  const scene = await writing(NEW, surface)
  const { person, asked, button } = scene
  await person.click(button('Back to draft'))
  asked()
  const discard = button('Discard')
  await waitFor(() => expect(discard).toBeEnabled(), { timeout: 2500 })
  return { ...scene, discard }
}

function releaseDiscard(discard: HTMLElement) {
  const finger = { identifier: touch.pointerId, target: discard, clientX: 0, clientY: 0 }
  fireEvent.pointerDown(discard, touch)
  expect(discard).toHaveAttribute('data-pressed', 'true')
  fireEvent.touchStart(discard, { touches: [finger], changedTouches: [finger] })
  fireEvent.pointerUp(discard, touch)
  expect(discard).toBeInTheDocument()
  fireEvent.touchEnd(discard, { touches: [], changedTouches: [finger] })
}

for (const surface of ['ios', 'android'] as const) {
  it(surface + ' keeps the Discard target in the alert through the tap and click', async () => {
    const { controls, sheet, discard, button, read, asked, preserved } = await confirmDiscard(surface)
    controls.readReceiptsAs('accepted')
    await act(async () => { document.dispatchEvent(new Event('visibilitychange')) })
    await within(sheet).findByText('The host is still processing the earlier prompt.')
    expect(read).toHaveBeenCalledTimes(3)
    releaseDiscard(discard)
    asked()
    expect(button('Discard')).toBe(discard)
    expect(discard).toBeEnabled()
    expect(fireEvent.mouseDown(discard, { button: 0 })).toBe(false)
    fireEvent.mouseUp(discard, { button: 0 })
    const click = vi.fn<(event: Event) => void>()
    sheet.addEventListener('click', click, { once: true })
    fireEvent.click(discard, { detail: 1 })
    expect(click).toHaveBeenCalledTimes(1)
    expect(click.mock.calls[0][0].target).toBe(discard)
    await waitFor(() => expect(sheet).not.toBeInTheDocument(), { timeout: 3000 })
    await composerLineHasFocus()
    expect(screen.getByRole('textbox', { name: 'Message this session' })).toHaveValue(NOTE)
    expect(read).toHaveBeenCalledTimes(3)
    preserved()
  }, 20000)
}

it('abandons a pending Discard when Keep editing replaces the question', async () => {
  const { discard, button, restored, read } = await confirmDiscard('ios')
  releaseDiscard(discard)
  fireEvent.click(button('Keep editing'), { detail: 0 })
  restored()
  fireEvent.click(discard, { detail: 1 })
  await waitFor(() => expect(button('Send new message')).toBeEnabled(), { timeout: 2500 })
  expect(read).toHaveBeenCalledTimes(2)
  restored()
}, 20000)

it('finishes a released Discard when the platform omits its click', async () => {
  const { discard, sheet, asked, preserved } = await confirmDiscard('android')
  releaseDiscard(discard)
  asked()
  await waitFor(() => expect(sheet).not.toBeInTheDocument(), { timeout: 3000 })
  await composerLineHasFocus()
  preserved()
}, 20000)

for (const input of ['Enter', 'switch'] as const) {
  it('discards once without a pointer using ' + input, async () => {
    const { discard, sheet, person, preserved, open, read } = await confirmDiscard('ios')
    if (input === 'Enter') {
      await person.tab()
      expect(discard).toHaveFocus()
      fireEvent.keyDown(discard, { key: 'Enter' })
      fireEvent.keyDown(discard, { key: 'Enter', repeat: true })
      expect(sheet).toHaveAttribute('data-open', 'true')
      fireEvent.keyUp(discard, { key: 'Enter' })
    } else fireEvent.click(discard, { detail: 0 })
    await waitFor(() => expect(sheet).not.toBeInTheDocument(), { timeout: 3000 })
    await composerLineHasFocus()
    expect(read).toHaveBeenCalledTimes(2)
    const next = await open()
    fireEvent.click(discard, { detail: 1 })
    expect(next.field).toHaveFocus()
    expect(next.field).toHaveValue('')
    preserved()
  }, 20000)
}
