/**
 * The session's bar and the right to close.
 *
 * The bar draws the control for the session's actions only where the host's answer to the screen's opening lets
 * this device close the session. The bar reads that answer itself (the opening's rights, kept to what the
 * connection holds), so these cases give it an opening and a connection, and look at what it draws.
 */

import { useLayoutEffect, type ReactNode } from 'react'
import { afterEach, describe, expect, it } from 'vitest'
import { act, cleanup, render, screen } from '@testing-library/react'

import type { ActionRight } from '@kalareach/protocol'

import { ShellConnection, type HeldConnection } from '../../src/app/rights'
import { AppProvider, useApp } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { SessionBar } from '../../src/mobile/components/SessionBar'

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const OPENING = 'opening-one'

/** What the connection holds: the close among its rights, so that the opening's rights are what decides. */
const CONNECTION: HeldConnection = {
  rights: ['session.view', 'terminal.input', 'session.rename', 'session.close'],
  paired: true
}

/** The rights the opening lets the screen use: the close is not among them. */
const WITHOUT_CLOSE: readonly ActionRight[] = ['session.view', 'terminal.input']
/** The rights of an opening that lets the screen close the session. */
const WITH_CLOSE: readonly ActionRight[] = ['session.view', 'terminal.input', 'session.close']

afterEach(() => {
  cleanup()
})

/** The host's answer to the screen's opening: open under the pairing, with `actions`. */
function Answered({ actions }: { readonly actions: readonly ActionRight[] }): ReactNode {
  const { openings } = useApp()
  useLayoutEffect(() => {
    openings.begin(SESSION, OPENING, null, Date.now())
    openings.apply(
      SESSION,
      OPENING,
      {
        state: 'open',
        via: 'pairing',
        grant_id: 'grant-one',
        actions,
        includes_live_screen: true,
        history_from_ms: null,
        ends_at_ms: null
      },
      Date.now()
    )
    return () => {
      openings.end(SESSION, OPENING)
    }
  }, [openings, actions])
  return null
}

/** Draws the bar under an opening that lets the screen use `actions`, and waits until the page has settled. */
async function draw(actions: readonly ActionRight[]): Promise<void> {
  const host = fakeHost()
  render(
    <AppProvider port={host.port}>
      <ShellConnection.Provider value={CONNECTION}>
        <Answered actions={actions} />
        <SessionBar
          sessionId={SESSION}
          visitComputerKey={null}
          title="Session 1"
          backName="Sessions"
          waiting={0}
          surface="ios"
          status={null}
          agent={null}
          onBack={() => undefined}
          onClosed={() => undefined}
          onSettings={() => undefined}
        />
      </ShellConnection.Provider>
    </AppProvider>
  )
  await act(async () => {
    await Promise.resolve()
  })
  expect(screen.getByRole('button', { name: 'Sessions' }), 'the bar is drawn, with its way back').toBeTruthy()
}

describe('the control for a session’s actions in the session’s bar', () => {
  it('is drawn where the opening lets the screen close the session', async () => {
    await draw(WITH_CLOSE)
    expect(screen.queryByRole('button', { name: 'Session actions' })).not.toBeNull()
  })

  it('is not drawn where the opening’s rights lack the close, though the connection holds it', async () => {
    await draw(WITHOUT_CLOSE)
    expect(screen.queryByRole('button', { name: 'Session actions' })).toBeNull()
  })
})
