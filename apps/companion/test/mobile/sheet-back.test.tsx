/**
 * The phone's sheets when they may not be dismissed: the shared sheet stays whole while its close is
 * refused, with no drag that moves it and a cross that is disabled, and the sheet that starts a
 * session holds while the host is being asked.
 *
 * The scripted host stands in for native code and answers what the page asks of it.
 */

import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, describe, expect, it, vi } from 'vitest'

import { AppProvider } from '../../src/app/state'
import { Sheet } from '../../src/components/ui'
import { fakeHost } from '../../src/host/fake'
import { MobileApp } from '../../src/mobile/MobileApp'

afterEach(() => {
  cleanup()
  localStorage.clear()
})

/** Where a sheet sits at rest. */
const AT_REST = 'translate3d(0, 0px, 0)'

/** A pointer event at a height, with the time it happened, so a gesture means the same on every machine. */
function gesture(type: string, clientY: number, timeStamp: number): PointerEvent {
  const event = new PointerEvent(type, { bubbles: true, clientY })
  Object.defineProperty(event, 'timeStamp', { value: timeStamp })
  return event
}

/** Waits until a sheet has come to rest over the screen. */
async function arrived(sheet: HTMLElement): Promise<void> {
  await waitFor(() => {
    expect(sheet).toHaveAttribute('data-presentation', 'here')
  })
}

describe('a sheet that may not be dismissed now', () => {
  it('does not follow a drag, has a disabled cross, and ignores Escape and its scrim', async () => {
    const onClose = vi.fn()
    render(
      <Sheet open held title="Waiting" closeLabel="Close waiting" onClose={onClose}>
        <p>Body</p>
      </Sheet>
    )
    const sheet = await screen.findByRole('dialog', { name: 'Waiting' })
    await arrived(sheet)
    expect(screen.getByRole('button', { name: 'Close waiting' })).toBeDisabled()

    const grip = screen.getByTestId('sheet-grip')
    act(() => {
      grip.dispatchEvent(gesture('pointerdown', 200, 1_000))
    })
    act(() => {
      grip.dispatchEvent(gesture('pointermove', 380, 1_016))
    })
    expect(sheet.style.transform).toBe(AT_REST)
    act(() => {
      grip.dispatchEvent(gesture('pointerup', 380, 1_032))
    })
    expect(sheet.style.transform).toBe(AT_REST)
    expect(sheet).toHaveAttribute('data-presentation', 'here')

    fireEvent.keyDown(document, { key: 'Escape' })
    fireEvent.click(screen.getByTestId('sheet-scrim'))
    expect(onClose).not.toHaveBeenCalled()
  })

  it('asks for the close again once it is no longer held', async () => {
    const onClose = vi.fn()
    const { rerender } = render(
      <Sheet open held title="Waiting" closeLabel="Close waiting" onClose={onClose}>
        <p>Body</p>
      </Sheet>
    )
    const sheet = await screen.findByRole('dialog', { name: 'Waiting' })
    await arrived(sheet)
    rerender(
      <Sheet open title="Waiting" closeLabel="Close waiting" onClose={onClose}>
        <p>Body</p>
      </Sheet>
    )
    const cross = screen.getByRole('button', { name: 'Close waiting' })
    expect(cross).toBeEnabled()
    fireEvent.click(cross)
    expect(onClose).toHaveBeenCalledTimes(1)
  })

  it('goes back to rest where a dismissal that was asked for is refused for another reason', async () => {
    const onClose = vi.fn()
    render(
      <Sheet open title="Refusing" closeLabel="Close refusing" onClose={onClose}>
        <p>Body</p>
      </Sheet>
    )
    const sheet = await screen.findByRole('dialog', { name: 'Refusing' })
    await arrived(sheet)
    const grip = screen.getByTestId('sheet-grip')
    act(() => {
      grip.dispatchEvent(gesture('pointerdown', 100, 1_000))
    })
    act(() => {
      grip.dispatchEvent(gesture('pointermove', 450, 1_016))
    })
    expect(sheet.style.transform).toBe('translate3d(0, 350px, 0)')
    act(() => {
      grip.dispatchEvent(gesture('pointerup', 450, 1_032))
    })
    // The sheet was asked to close, and the one who owns it did not.
    expect(onClose).toHaveBeenCalledTimes(1)
    await arrived(sheet)
    expect(sheet.style.transform).toBe(AT_REST)
    expect(sheet).toHaveAttribute('data-open', 'true')
  })

  it('lets go of a drag that is under a finger when it becomes held', async () => {
    const onClose = vi.fn()
    const { rerender } = render(
      <Sheet open title="Waiting" closeLabel="Close waiting" onClose={onClose}>
        <p>Body</p>
      </Sheet>
    )
    const sheet = await screen.findByRole('dialog', { name: 'Waiting' })
    await arrived(sheet)
    const grip = screen.getByTestId('sheet-grip')
    act(() => {
      grip.dispatchEvent(gesture('pointerdown', 200, 1_000))
    })
    act(() => {
      grip.dispatchEvent(gesture('pointermove', 320, 1_016))
    })
    expect(sheet.style.transform).toBe('translate3d(0, 120px, 0)')

    rerender(
      <Sheet open held title="Waiting" closeLabel="Close waiting" onClose={onClose}>
        <p>Body</p>
      </Sheet>
    )
    await arrived(sheet)
    expect(sheet.style.transform).toBe(AT_REST)
    // The finger lets go far down the screen: it holds nothing now, and nothing is asked.
    act(() => {
      grip.dispatchEvent(gesture('pointerup', 600, 1_048))
    })
    expect(onClose).not.toHaveBeenCalled()
    expect(sheet.style.transform).toBe(AT_REST)
  })
})

describe('the sheet that starts a session, while the host is asked', () => {
  it('has a disabled cross and no drag that moves it', async () => {
    const { port, controls } = fakeHost()
    controls.withDefaultShell('managed', 'default')
    controls.withCreateAnswer('held')
    const person = userEvent.setup()
    render(
      <AppProvider port={port}>
        <MobileApp surface="android" storage={null} />
      </AppProvider>
    )
    await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
    await person.click(await screen.findByTestId('new-session-control'))
    const sheet = await screen.findByRole('dialog', { name: 'New session' })
    await arrived(sheet)
    await person.click(within(sheet).getByRole('button', { name: 'Start' }))
    await within(sheet).findByRole('button', { name: 'Starting…' })
    expect(within(sheet).getByRole('button', { name: 'Close new session' })).toBeDisabled()

    const grip = screen.getByTestId('sheet-grip')
    act(() => {
      grip.dispatchEvent(gesture('pointerdown', 200, 1_000))
    })
    act(() => {
      grip.dispatchEvent(gesture('pointermove', 380, 1_016))
    })
    expect(sheet.style.transform).toBe(AT_REST)
    act(() => {
      grip.dispatchEvent(gesture('pointerup', 380, 1_032))
    })
    expect(sheet).toHaveAttribute('data-open', 'true')
    expect(sheet.style.transform).toBe(AT_REST)
    expect(controls.sessionCreates).toHaveLength(1)
  })
})
