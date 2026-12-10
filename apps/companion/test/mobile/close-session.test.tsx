/**
 * Closing a session from the phone.
 *
 * The session's bar carries `Session actions` where this device may close a session. Its sheet holds
 * one action, `Close session`, which asks first; the close is one call, and an applied one leads back
 * to the list with a message in passing.
 */

import type { ReactNode } from 'react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'

import { AppProvider, useApp } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { CloseSession } from '../../src/mobile/session/CloseSession'

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

afterEach(() => {
  cleanup()
})

type Host = ReturnType<typeof fakeHost>
type Port = Host['port']

/** The message in passing, as the application holds it. */
function Said(): ReactNode {
  const { toast } = useApp()
  return <p data-testid="said">{toast?.text ?? ''}</p>
}

/** Draws the control with the host stand-in's port around it, and notes each close it makes. */
function draw(
  given: { readonly holdsClose?: boolean; readonly close?: Port['sessionClose'] } = {}
): {
  readonly host: Host
  readonly closes: unknown[]
  readonly onClosed: ReturnType<typeof vi.fn>
} {
  const host = fakeHost()
  const closes: unknown[] = []
  const onClosed = vi.fn()
  const port: Port = {
    ...host.port,
    sessionClose: (params, subject, opening) => {
      closes.push(params)
      return (given.close ?? host.port.sessionClose)(params, subject, opening)
    }
  }
  render(
    <AppProvider port={port}>
      <CloseSession
        sessionId={SESSION}
        holdsClose={given.holdsClose ?? true}
        target={44}
        onClosed={onClosed}
      />
      <Said />
    </AppProvider>
  )
  return { host, closes, onClosed }
}

/** Opens the sheet of actions and presses its action, which asks. */
async function ask(): Promise<void> {
  fireEvent.click(screen.getByRole('button', { name: 'Session actions' }))
  fireEvent.click(await screen.findByRole('button', { name: 'Close session' }))
  await screen.findByText('Close this session?')
}

describe('the control for a session’s actions', () => {
  it('is not there where this device does not hold the right to close a session', () => {
    draw({ holdsClose: false })
    expect(screen.queryByRole('button', { name: 'Session actions' })).toBeNull()
  })

  it('opens a sheet with one action, Close session, in the destructive tone', async () => {
    draw()
    fireEvent.click(screen.getByRole('button', { name: 'Session actions' }))
    const action = await screen.findByRole('button', { name: 'Close session' })
    expect(action.className).toContain('btn-danger')
    // The one action is the only control that is not the sheet's own dismissal.
    expect(screen.queryByRole('button', { name: 'Cancel' })).toBeNull()
    expect(screen.getAllByRole('button', { name: 'Close session' })).toHaveLength(1)
  })
})

describe('closing a session', () => {
  it('asks first, naming the computer, and calls nothing until it is told to', async () => {
    const { host, closes } = draw()
    const view = await host.port.pairingView()
    const computer = view.hosts.find((each) => each.in_use)?.name
    expect(computer).toBeTruthy()
    await ask()
    await waitFor(() => {
      expect(screen.getByTestId('close-session-words').textContent).toBe(
        `Its terminal on ${computer ?? ''} ends, and a program that runs in it stops.`
      )
    })
    expect(screen.getByRole('button', { name: 'Close session' }).className).toContain('btn-danger')
    expect(screen.getByRole('button', { name: 'Cancel' })).toBeTruthy()
    expect(closes).toHaveLength(0)
  })

  it('makes one close call, leads back and says the session’s number', async () => {
    const { host, closes, onClosed } = draw()
    const read = await host.port.sessionRead({ session_id: SESSION })
    await ask()
    const confirm = screen.getByTestId('close-session-confirm')
    // A second press before the host has answered does nothing.
    act(() => {
      confirm.click()
      confirm.click()
    })
    await waitFor(() => {
      expect(onClosed).toHaveBeenCalledTimes(1)
    })
    expect(closes).toEqual([{ session_id: SESSION }])
    expect(screen.getByTestId('said').textContent).toBe(`Session ${read.session.display_number} closed.`)
  })

  it('calls nothing when it is cancelled', async () => {
    const { closes, onClosed } = draw()
    await ask()
    fireEvent.click(within(screen.getByRole('dialog')).getByRole('button', { name: 'Cancel' }))
    // The sheet leaves with its motion, which the cases wait for as the other sheets' do.
    await waitFor(
      () => {
        expect(screen.queryByText('Close this session?')).toBeNull()
      },
      { timeout: 3000 }
    )
    expect(closes).toHaveLength(0)
    expect(onClosed).not.toHaveBeenCalled()
    expect(screen.getByTestId('said').textContent).toBe('')
  })

  it('says the host’s reason in the sheet, which stays, when the host refuses', async () => {
    const { closes, onClosed } = draw({
      close: () =>
        Promise.reject({ code: 'PERMISSION_DENIED', message: 'This device may not close that session.' })
    })
    await ask()
    fireEvent.click(screen.getByTestId('close-session-confirm'))
    const reason = await screen.findByTestId('close-session-refusal')
    expect(reason.textContent).toContain('This device may not close that session.')
    expect(closes).toHaveLength(1)
    expect(onClosed).not.toHaveBeenCalled()
    expect(screen.getByText('Close this session?')).toBeTruthy()
  })
})
