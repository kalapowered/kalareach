/**
 * The session bar's read of its session's state (KR-REQ-19.08).
 *
 * The bar's read carries no opening, so a share may be refused it, and the host's answer is then the
 * same at every read: a refused read is not asked again until the session or the contact changes.
 */

import { useEffect, type ReactNode } from 'react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { act, render, renderHook } from '@testing-library/react'

import { AppProvider, useApp } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import type { HostPort, SessionStanding } from '../../src/host/port'
import { useSessionStatus } from '../../src/mobile/model/session-status'
import { FRESH_FOR_MS } from '../../src/mobile/places/reach'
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
  useSessionStatus(sessionId, connected, null, null)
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

/** Hold the ordinary reads so draft replies can arrive before or after them. */
async function delayed() {
  const { port } = fakeHost()
  const read = await port.sessionRead({ session_id: FIRST })
  const busy = { ...read.session, application: 'Claude Code', application_state: 'agent_busy' as const }
  const shell = { ...busy, application: null, application_state: 'shell_ready' as const }
  const pending: ((session: typeof read.session) => void)[] = []
  const denied: (() => void)[] = []
  const host: HostPort = {
    ...port,
    sessionRead: () => new Promise((resolve, reject) => {
      denied.push(() => reject({ code: 'PERMISSION_DENIED', message: 'Access ended.' }))
      pending.push((session) => resolve({ ...read, session }))
    })
  }
  const listedAt = Date.now()
  type Reading = ReturnType<typeof useApp> & ReturnType<typeof useSessionStatus>
  const view = renderHook<Reading, string | null>(
    (environmentId: string | null) => ({
      ...useApp(),
      ...useSessionStatus(FIRST, environmentId !== null, environmentId, listedAt)
    }),
    {
      initialProps: busy.environment_id,
      wrapper: ({ children }) => <AppProvider port={host}>{children}</AppProvider>
    }
  )
  const { openings, sessionAnswers } = view.result.current
  const open = (token: string) => {
    act(() => {
      openings.begin(FIRST, token, SHARE, Date.now())
      openings.apply(FIRST, token, OPEN, Date.now())
    })
  }
  open('one')
  return { ...view, pending, denied, open, busy, shell, draft: () => sessionAnswers.begin(FIRST) }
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

  it('clears the current name and ignores a late draft when access ends', async () => {
    const { pending, denied, busy, draft, result } = await delayed()
    pending[0](busy)
    await pass(0)
    expect(result.current.application).toBe('Claude Code')
    const late = draft()
    await pass(ATTENTION_READ_CADENCE_MS)
    denied[1]()
    await pass(0)
    expect(result.current.application, 'a refusal must clear the live name').toBeNull()
    act(() => late?.(busy))
    expect(result.current.application).toBeNull()
    await pass(ATTENTION_READ_CADENCE_MS * 3)
    expect(pending).toHaveLength(2)
  })

  it('retires the initial list name when the first read is denied', async () => {
    const { denied, result } = await delayed()
    expect(result.current.application).toBeUndefined()
    denied[0]()
    await pass(0)
    expect(result.current.application, 'a refusal must end the list fallback').toBeNull()
  })

  it('does not revive the first list name on reconnect before a successful read', async () => {
    const { pending, busy, result, rerender } = await delayed()
    expect(result.current.application).toBeUndefined()
    rerender(null)
    rerender(busy.environment_id)
    pending[0](busy)
    await pass(0)
    expect(result.current.application, 'reconnection must end the list fallback').toBeNull()
    pending.at(-1)?.(busy)
    await pass(0)
    expect(result.current.application).toBe('Claude Code')
  })

  it('updates both labels from ordinary reads and never revives a list name on expiry', async () => {
    const { pending, busy, shell, result } = await delayed()
    expect(result.current.application).toBeUndefined()
    expect(pending).toHaveLength(1)
    pending[0](busy)
    await pass(0)
    expect(result.current).toMatchObject({ status: { words: 'Working' }, application: 'Claude Code' })
    await pass(ATTENTION_READ_CADENCE_MS)
    expect(pending).toHaveLength(2)
    pending[1](shell)
    await pass(0)
    expect(result.current).toMatchObject({ status: { words: null }, application: 'Terminal' })
    await pass(FRESH_FOR_MS + 1)
    expect(result.current).toMatchObject({ status: null, application: null })
    expect(pending).toHaveLength(3)
  })

  it('orders simultaneous draft and ordinary reads by request and respects an explicit absence', async () => {
    const { pending, busy, shell, draft, result } = await delayed()
    const first = draft()
    const second = draft()
    act(() => {
      second?.({ ...shell, application_state: null })
      first?.(busy)
    })
    pending[0](busy)
    await pass(0)
    expect(result.current).toMatchObject({ status: { words: null }, application: null })
    await pass(2 * ATTENTION_READ_CADENCE_MS)
    expect(pending).toHaveLength(1)
    const late = draft()
    await pass(ATTENTION_READ_CADENCE_MS)
    pending[1](shell)
    await pass(0)
    act(() => late?.(busy))
    expect(result.current.application).toBe('Terminal')
  })

  it('discards mismatched and superseded replies across openings, host changes and unmount', async () => {
    const { pending, open, busy, shell, draft, result, rerender, unmount } = await delayed()
    const old = draft()
    act(() => draft()?.(busy))
    expect(result.current.application).toBe('Claude Code')
    open('two')
    expect(result.current).toMatchObject({ status: null, application: null })
    act(() => old?.(busy))
    pending[0](busy)
    pending[1]({ ...busy, session_id: SECOND })
    await pass(0)
    expect(result.current).toMatchObject({ status: null, application: null })
    await pass(ATTENTION_READ_CADENCE_MS)
    rerender(SECOND)
    pending[2](busy)
    pending[3](busy)
    act(() => draft()?.(busy))
    await pass(0)
    expect(result.current).toMatchObject({ status: null, application: null })
    act(() => draft()?.({ ...shell, environment_id: SECOND }))
    expect(result.current.application).toBe('Terminal')
    unmount()
    expect(draft()).toBeUndefined()
    await pass(4 * ATTENTION_READ_CADENCE_MS)
    expect(pending).toHaveLength(4)
  })
})
