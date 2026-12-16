import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { createRef } from 'react'
import { afterEach, expect, it, vi } from 'vitest'

import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { NewSessionSheet, type StartList } from '../../src/mobile/places/new-session'

const EAST = '/srv/east/dashboard'
const WEST = '/srv/west/dashboard'
const touch = { pointerId: 1, isPrimary: true, pointerType: 'touch', button: 0, clientX: 0, clientY: 0 }

afterEach(() => {
  cleanup()
  localStorage.clear()
})

async function setup() {
  const { port, controls } = fakeHost()
  controls.withCreateAnswer('refused')
  const env = (await port.hostInfo()).environment_id
  const hostInfo = vi.fn(() => port.hostInfo())
  const observed = { ...port, hostInfo }
  const close = vi.fn()
  const opener = createRef<HTMLElement>()
  const startControl = createRef<HTMLButtonElement>()
  const currentList = createRef<StartList>()
  // Keep the parent in control of closing, so a release can race the same sheet leaving and returning.
  const draw = (folders = [EAST, WEST], open = true, reference = 'studio', environmentId = env) => (
    <AppProvider port={observed}>
      <NewSessionSheet
        currentList={currentList}
        open={open}
        surface="android"
        computer="Studio"
        computerMark={null}
        several={false}
        folders={folders}
        connection={{ connected: true, environmentId, reference }}
        mayStart
        opener={opener}
        startControl={startControl}
        onClose={close}
        onStarted={() => undefined}
        onOpenComputers={() => undefined}
        onUnknown={() => undefined}
      />
    </AppProvider>
  )
  const view = render(draw())
  const start = await screen.findByRole('button', { name: /^Start$/ })
  const redraw = (...args: Parameters<typeof draw>) => {
    view.rerender(draw(...args))
  }
  hostInfo.mockClear()
  const cancelled = async () => {
    await act(async () => { await Promise.resolve() })
    expect(hostInfo.mock.calls.length, 'stale Start reached hostInfo').toBe(0)
    expect(controls.sessionCreates).toEqual([])
    expect(start).toBeEnabled()
  }
  const requested = async (cwd: string | null) => {
    await waitFor(() => expect(controls.sessionCreates.map((request) => request.cwd)).toEqual([cwd]))
    expect(hostInfo).toHaveBeenCalledTimes(1)
    expect(await screen.findByText('The session was not started')).toBeVisible()
  }
  return { start, redraw, close, cancelled, requested, env }
}

function release(start: HTMLElement) {
  fireEvent.pointerUp(start, touch)
  fireEvent.click(start, { detail: 1 })
}

it('cancels a touch when a refresh drops the chosen folder, then accepts a fresh press', async () => {
  const { start, redraw, cancelled, requested } = await setup()
  await userEvent.click(screen.getByRole('radio', { description: WEST }))
  fireEvent.pointerDown(start, touch)
  redraw([EAST])
  expect(screen.getByRole('radio', { name: 'Default folder' })).toBeChecked()
  release(start)
  await cancelled()
  await userEvent.click(start)
  await requested(null)
})

it('allows a reorder that keeps the exact chosen path', async () => {
  const { start, redraw, requested } = await setup()
  fireEvent.pointerDown(start, touch)
  redraw([WEST, EAST])
  expect(screen.getByRole('radio', { description: EAST })).toBeChecked()
  release(start)
  await requested(EAST)
})

it('cancels even if the removed folder returns before release', async () => {
  const { start, redraw, cancelled } = await setup()
  fireEvent.pointerDown(start, touch)
  redraw([WEST])
  expect(screen.getByRole('radio', { name: 'Default folder' })).toBeChecked()
  redraw()
  expect(screen.getByRole('radio', { description: EAST })).toBeChecked()
  release(start)
  await cancelled()
})

it('cancels a change to another folder with the same name', async () => {
  const { start, cancelled } = await setup()
  fireEvent.pointerDown(start, touch)
  fireEvent.click(screen.getByRole('radio', { description: WEST }))
  expect(screen.getByRole('radio', { description: WEST })).toBeChecked()
  release(start)
  await cancelled()
})

it('cancels when the terminal window choice changes', async () => {
  const { start, cancelled } = await setup()
  fireEvent.pointerDown(start, touch)
  const toggle = screen.getByRole('switch', { name: 'Window on the computer' })
  fireEvent.click(toggle)
  expect(toggle).toHaveAttribute('aria-checked', 'true')
  release(start)
  await cancelled()
})

it('cancels a press from an earlier visit on the same mounted button', async () => {
  const { start, redraw, cancelled } = await setup()
  fireEvent.pointerDown(start, touch)
  redraw(undefined, false)
  redraw()
  expect(screen.getByRole('button', { name: /^Start$/ })).toBe(start)
  release(start)
  await cancelled()
})

it.each(['computer', 'environment'] as const)('cancels a change of %s and back before close completes', async (part) => {
  const { start, redraw, close, cancelled, env } = await setup()
  fireEvent.pointerDown(start, touch)
  redraw(undefined, true, part === 'computer' ? 'other' : 'studio', part === 'environment' ? 'other-env' : env)
  expect(close).toHaveBeenCalled()
  redraw()
  release(start)
  await cancelled()
})

it.each(['begin', 'end'] as const)('rejects a press with the sheet inert at %s', async (part) => {
  const { start, cancelled } = await setup()
  const dialog = screen.getByRole('dialog')
  dialog.toggleAttribute('inert', part === 'begin')
  fireEvent.pointerDown(start, touch)
  dialog.toggleAttribute('inert', part === 'end')
  release(start)
  dialog.removeAttribute('inert')
  await cancelled()
})

it.each(['Enter', 'Space'] as const)('checks the folder at %s release and accepts the next stroke', async (code) => {
  const { start, redraw, cancelled, requested } = await setup()
  const person = userEvent.setup()
  start.focus()
  await person.keyboard(`[${code}>]`)
  redraw([WEST])
  expect(start).toHaveFocus()
  await person.keyboard(`[/${code}]`)
  await cancelled()
  await person.keyboard(`[${code}]`)
  await requested(null)
})

it('allows an assistive click without a pointer', async () => {
  const { start, requested } = await setup()
  fireEvent.click(start, { detail: 0 })
  await requested(EAST)
})

it('does not commit a cancelled touch or its following counted click', async () => {
  const { start, cancelled } = await setup()
  fireEvent.pointerDown(start, touch)
  fireEvent.pointerCancel(start, touch)
  release(start)
  await cancelled()
})
