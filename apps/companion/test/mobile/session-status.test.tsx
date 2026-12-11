/**
 * The session bar's read of its session's state (KR-REQ-19.08).
 *
 * The bar's read carries no opening, so a share may be refused it, and the host's answer is then the
 * same at every read: a refused read is not asked again until the session or the contact changes.
 */

import { useEffect, type ReactNode } from 'react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { act, render } from '@testing-library/react'

import { AppProvider, useApp } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import type { HostPort, SessionStanding } from '../../src/host/port'
import { useSessionStatus } from '../../src/mobile/model/session-status'
import { ATTENTION_READ_CADENCE_MS } from '../../src/model/attention'

const FIRST = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const SECOND = '8a7b6c50-22bb-4c3d-8e4f-000000000102'
const SHARE = '5d0e2a40-77aa-4b2c-9d3e-000000000901'

/** What a screen's opening is told once the host has opened the session for a share. */
const OPEN: SessionStanding = {
  state: 'open',
  via: 'share',
  grant_id: SHARE,
  actions: ['session.view'],
  includes_live_screen: true,
  history_from_ms: null,
  ends_at_ms: null
}

/** The bar's read of `sessionId`, under an opening that the host has opened, as the shell draws it. */
function Bar({ sessionId, connected }: { readonly sessionId: string; readonly connected: boolean | null }): ReactNode {
  const { openings } = useApp()
  useEffect(() => {
    const token = `opening-${sessionId}`
    openings.begin(sessionId, token, SHARE, Date.now())
    openings.apply(sessionId, token, OPEN, Date.now())
    return () => {
      openings.end(sessionId, token)
    }
  }, [openings, sessionId])
  useSessionStatus(sessionId, connected)
  return null
}

/** A host that answers every read of a session with `failure`, and how many reads it was asked. */
function failing(failure: { readonly code: string; readonly message: string }): {
  readonly port: HostPort
  readonly reads: () => number
} {
  const { port } = fakeHost()
  let asked = 0
  return {
    port: {
      ...port,
      sessionRead: () => {
        asked += 1
        return Promise.reject(failure)
      }
    },
    reads: () => asked
  }
}

/** Lets `ms` of the page's time pass, and what it started run. */
async function pass(ms: number): Promise<void> {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(ms)
  })
}

describe('the session bar reads its session on a cadence', () => {
  beforeEach(() => {
    vi.useFakeTimers()
  })
  afterEach(() => {
    vi.useRealTimers()
  })

  it('asks a refused read once, and again only when the session or the contact changes', async () => {
    const { port, reads } = failing({ code: 'PERMISSION_DENIED', message: 'This share may not read the session.' })
    const view = render(
      <AppProvider port={port}>
        <Bar sessionId={FIRST} connected={true} />
      </AppProvider>
    )
    await pass(0)
    expect(reads(), 'the first read is asked').toBe(1)
    await pass(ATTENTION_READ_CADENCE_MS * 4)
    expect(reads(), 'a refused read is not asked again on the cadence').toBe(1)

    view.rerender(
      <AppProvider port={port}>
        <Bar sessionId={FIRST} connected={false} />
      </AppProvider>
    )
    await pass(0)
    expect(reads(), 'a change of contact asks again').toBe(2)
    await pass(ATTENTION_READ_CADENCE_MS * 4)
    expect(reads(), 'and the refusal stops it again').toBe(2)

    view.rerender(
      <AppProvider port={port}>
        <Bar sessionId={SECOND} connected={false} />
      </AppProvider>
    )
    await pass(0)
    expect(reads(), 'another session asks again').toBe(3)
    await pass(ATTENTION_READ_CADENCE_MS * 4)
    expect(reads(), 'and the refusal stops that one too').toBe(3)
  })

  it('goes on asking on the cadence while a read fails for any other reason', async () => {
    const { port, reads } = failing({ code: 'UNAVAILABLE', message: 'The host did not answer.' })
    render(
      <AppProvider port={port}>
        <Bar sessionId={FIRST} connected={true} />
      </AppProvider>
    )
    await pass(0)
    expect(reads(), 'the first read is asked').toBe(1)
    await pass(ATTENTION_READ_CADENCE_MS * 3)
    expect(reads(), 'a read that did not get an answer is asked again').toBeGreaterThanOrEqual(3)
  })
})
