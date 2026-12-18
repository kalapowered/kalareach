/**
 * The look at the agents' programs that a visit of the setup makes, once for each visit key and shared by both views:
 * where the terminal view stands, the view makes the look itself, so its row leaves out the agents whose program the host
 * did not find without the conversation having been shown first.
 */

import { act, cleanup, fireEvent, render, renderHook, screen, waitFor, within } from '@testing-library/react'
import type { ReactNode } from 'react'
import { afterEach, describe, expect, it, vi } from 'vitest'

import recorded from '../../../../fixtures/shell-launch/answers.json'
import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import type { HostPort, LaunchSurfaceReading, SetupList } from '../../src/host/port'
import { chipsDrawing } from '../../src/mobile/session/launch-chips'
import { LOOK_BOUND_MS, useSetupLook, type SetupLookInput } from '../../src/mobile/session/useSetupLook'
import { MobileSession } from '../../src/mobile/views/MobileSession'
import { useLifecycle } from '../../src/mobile/useLifecycle'

const WAIT = { timeout: 8000 }
const CODEX = 'kalareach/codex'
const REVIEW = { hosts_known: false, ceremony: 'none', requests: [] } as const
const OFFER = {
  plugin_id: 'agent', attempt: 'offered', previous_attempt: null, earlier_unknown: false, previous: null,
  label: 'OpenCode', reference: 'offer', status: 'available'
} as const
const list = (notFound: readonly string[]): SetupList => ({
  visit: 'one', host_device_id: 'studio', environment_id: 'local', rows: [OFFER], not_found: notFound
})

afterEach(() => {
  cleanup()
  vi.useRealTimers()
})

/** The ready reading of the launch surface, with the two agents that the host offers. */
function ready(): LaunchSurfaceReading {
  const surface = structuredClone(recorded.verified_held_here) as unknown as { offers: unknown[] }
  surface.offers = surface.offers.slice(0, 2)
  return {
    state: 'served',
    foreground: 0,
    contact: '00000000-0000-4000-8000-000000000001',
    surface
  } as unknown as LaunchSurfaceReading
}

/** The labels of the agents that the row draws from the ready reading, given what the look found. */
function chips(notFound: readonly string[]): string[] {
  const drawn = chipsDrawing({ reading: ready(), holdsRight: true, typing: true, inFlight: false, notFound })
  return drawn.kind === 'row' ? drawn.offers.map((offer) => offer.label) : []
}

/** The stand-in host, answering a setup list that names `notFound`; its reads wait for `release` where `held`. */
function host(notFound: readonly string[], held = false) {
  const { port, controls } = fakeHost()
  controls.setSetup(list(notFound), REVIEW, 'refused')
  let release: () => void = () => undefined
  const gate = new Promise<void>((resolve) => {
    release = resolve
  })
  const waiting: HostPort = {
    ...port,
    setupList: async (session, opening) => {
      const read = await port.setupList(session, opening)
      if (held) await gate
      return read
    }
  }
  return { port: waiting, controls, release: () => release() }
}

const openings = { tokenOf: () => 'opening' }

function look(port: HostPort, over: Partial<SetupLookInput> = {}): SetupLookInput {
  return { port, session: 'shell', opening: 'opening', openings, key: 'first', makes: true, wanted: true, ...over }
}

describe('the look that the terminal view makes for its row', () => {
  it('hides the agent that was not found in the row of a visit that opens on the terminal', async () => {
    const { port, controls } = host([CODEX])
    const view = renderHook(useSetupLook, { initialProps: look(port) })
    // No look has answered yet: the visit has nothing to draw from.
    expect(view.result.current.notFound).toEqual([])
    expect(view.result.current.looked).toBe(false)
    await waitFor(() => {
      expect(view.result.current.notFound).toEqual([CODEX])
    })
    expect(view.result.current.looked).toBe(true)
    expect(chips(view.result.current.notFound)).toEqual(['Claude Code'])
    // The same read as the setup sheet's, and the visit is let go: the row needs only what the look found.
    expect(controls.setupCalls).toEqual(['list:shell:opening', 'cancel:one'])
  })

  it('has nothing to draw from while the look is out, and then draws without the agent that was not found', async () => {
    const { port, controls, release } = host([CODEX], true)
    const view = renderHook(useSetupLook, { initialProps: look(port) })
    await waitFor(() => {
      expect(controls.setupCalls).toEqual(['list:shell:opening'])
    })
    // The look is out and the opening has no earlier answer: no start is drawn yet.
    expect(view.result.current.looked).toBe(false)
    await act(async () => {
      release()
      await Promise.resolve()
    })
    await waitFor(() => {
      expect(view.result.current.looked).toBe(true)
    })
    expect(chips(view.result.current.notFound)).toEqual(['Claude Code'])
  })

  it('counts a look that never answers as failed at its bound, and drops the answer that comes after it', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
    const { port, controls, release } = host([CODEX], true)
    const view = renderHook(useSetupLook, { initialProps: look(port) })
    expect(controls.setupCalls).toEqual(['list:shell:opening'])
    // Until its bound the look is out, and the visit has nothing to draw from.
    act(() => {
      vi.advanceTimersByTime(LOOK_BOUND_MS - 1)
    })
    expect(view.result.current.looked).toBe(false)
    // At its bound the look counts as failed: every offer is drawn, as where a look fails.
    act(() => {
      vi.advanceTimersByTime(1)
    })
    expect(view.result.current.looked).toBe(true)
    expect(view.result.current.notFound).toEqual([])
    expect(chips(view.result.current.notFound)).toEqual(['Claude Code', 'Codex CLI'])
    // The answer that comes after the bound is dropped, and the visit is still let go.
    await act(async () => {
      release()
    })
    expect(controls.setupCalls).toEqual(['list:shell:opening', 'cancel:one'])
    expect(view.result.current.notFound).toEqual([])
    expect(chips(view.result.current.notFound)).toEqual(['Claude Code', 'Codex CLI'])
  })

  it('keeps the answer of a look that comes within its bound, and the bound does nothing after it', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
    const { port, release } = host([CODEX], true)
    const view = renderHook(useSetupLook, { initialProps: look(port) })
    act(() => {
      vi.advanceTimersByTime(LOOK_BOUND_MS - 1)
    })
    await act(async () => {
      release()
    })
    expect(view.result.current.notFound).toEqual([CODEX])
    act(() => {
      vi.advanceTimersByTime(LOOK_BOUND_MS)
    })
    expect(view.result.current.notFound).toEqual([CODEX])
    expect(view.result.current.looked).toBe(true)
  })

  it('draws every offer where the look fails, and tries again only when the terminal view returns', async () => {
    const { port } = host([CODEX])
    let reads = 0
    const failing: HostPort = {
      ...port,
      setupList: () => {
        reads += 1
        return Promise.reject(new Error('The host did not answer.'))
      }
    }
    const view = renderHook(useSetupLook, { initialProps: look(failing) })
    await waitFor(() => {
      expect(reads).toBe(1)
    })
    // The failed look is not made again while nothing changes.
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 20))
    })
    expect(reads).toBe(1)
    view.rerender(look(failing, { makes: false }))
    view.rerender(look(failing))
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 20))
    })
    // A look that gave no answer ends the wait, and every offer is drawn.
    expect(view.result.current.looked).toBe(true)
    expect(view.result.current.notFound).toEqual([])
    expect(chips(view.result.current.notFound)).toEqual(['Claude Code', 'Codex CLI'])
    expect(reads).toBe(2)
  })

  it('makes no look where the terminal view does not stand or the device may not look', async () => {
    const { port, controls } = host([CODEX])
    const view = renderHook(useSetupLook, { initialProps: look(port, { makes: false }) })
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 20))
    })
    expect(view.result.current.notFound).toEqual([])
    expect(controls.setupCalls).toEqual([])
  })

  it('makes no look before the host has opened the session', async () => {
    const { port, controls } = host([CODEX])
    const view = renderHook(useSetupLook, { initialProps: look(port, { opening: undefined }) })
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 20))
    })
    expect(view.result.current.notFound).toEqual([])
    expect(controls.setupCalls).toEqual([])
    view.rerender(look(port))
    await waitFor(() => {
      expect(view.result.current.notFound).toEqual([CODEX])
    })
  })

  it('makes one read for one visit when both views are shown', async () => {
    const { port, controls } = host([CODEX])
    const view = renderHook(useSetupLook, { initialProps: look(port) })
    await waitFor(() => {
      expect(view.result.current.notFound).toEqual([CODEX])
    })
    // The conversation is shown and the terminal view again, under the same key: the answer stands, nothing is read.
    view.rerender(look(port, { makes: false }))
    view.rerender(look(port))
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 20))
    })
    expect(view.result.current.notFound).toEqual([CODEX])
    expect(controls.setupCalls).toEqual(['list:shell:opening', 'cancel:one'])
  })

  it('makes one read for a visit whose look is out while the view changes', async () => {
    const { port, controls, release } = host([CODEX], true)
    const view = renderHook(useSetupLook, { initialProps: look(port) })
    await waitFor(() => {
      expect(controls.setupCalls).toEqual(['list:shell:opening'])
    })
    view.rerender(look(port, { makes: false }))
    view.rerender(look(port))
    await act(async () => {
      release()
      await Promise.resolve()
    })
    await waitFor(() => {
      expect(view.result.current.notFound).toEqual([CODEX])
    })
    expect(controls.setupCalls).toEqual(['list:shell:opening', 'cancel:one'])
  })

  it('takes what the setup sheet reported as the visit’s answer and reads nothing itself', async () => {
    const { port, controls } = host([])
    const view = renderHook(useSetupLook, { initialProps: look(port, { makes: false }) })
    act(() => {
      view.result.current.report([CODEX])
    })
    expect(view.result.current.notFound).toEqual([CODEX])
    view.rerender(look(port))
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 20))
    })
    expect(view.result.current.notFound).toEqual([CODEX])
    expect(controls.setupCalls).toEqual([])
  })

  it('keeps the answer of an earlier visit until the look of the new one answers, and then draws from the new', async () => {
    const { port, controls } = host([CODEX])
    const view = renderHook(useSetupLook, { initialProps: look(port) })
    await waitFor(() => {
      expect(view.result.current.notFound).toEqual([CODEX])
    })
    controls.setSetup({ ...list(['kalareach/claude-code']), visit: 'two' }, REVIEW, 'refused')
    view.rerender(look(port, { key: 'second' }))
    // Until the new visit's look answers, the opening's last answer stands: the starts that stand do not move.
    expect(view.result.current.notFound).toEqual([CODEX])
    expect(view.result.current.looked).toBe(true)
    await waitFor(() => {
      expect(view.result.current.notFound).toEqual(['kalareach/claude-code'])
    })
    expect(chips(view.result.current.notFound)).toEqual(['Codex CLI'])
    expect(controls.setupCalls).toEqual(['list:shell:opening', 'cancel:one', 'list:shell:opening', 'cancel:two'])
  })

  it('returns the agent that a new visit’s look finds, in place of the last answer', async () => {
    const { port, controls } = host([CODEX])
    const view = renderHook(useSetupLook, { initialProps: look(port) })
    await waitFor(() => {
      expect(view.result.current.notFound).toEqual([CODEX])
    })
    controls.setSetup({ ...list([]), visit: 'two' }, REVIEW, 'refused')
    view.rerender(look(port, { key: 'second' }))
    await waitFor(() => {
      expect(view.result.current.notFound).toEqual([])
    })
    expect(chips(view.result.current.notFound)).toEqual(['Claude Code', 'Codex CLI'])
  })

  it('keeps the answer of an earlier opening or session for no other', async () => {
    const { port } = host([CODEX])
    const view = renderHook(useSetupLook, { initialProps: look(port) })
    await waitFor(() => {
      expect(view.result.current.notFound).toEqual([CODEX])
    })
    view.rerender(look(port, { key: 'second', opening: 'later', makes: false }))
    expect(view.result.current.notFound).toEqual([])
    expect(view.result.current.looked).toBe(false)
    view.rerender(look(port, { key: 'third', session: 'other', makes: false }))
    expect(view.result.current.notFound).toEqual([])
    expect(view.result.current.looked).toBe(false)
  })

  it('keeps no answer for a visit where no look is wanted', async () => {
    const { port } = host([CODEX])
    const view = renderHook(useSetupLook, { initialProps: look(port) })
    await waitFor(() => {
      expect(view.result.current.notFound).toEqual([CODEX])
    })
    view.rerender(look(port, { key: 'second', makes: false, wanted: false }))
    expect(view.result.current.notFound).toEqual([])
    expect(view.result.current.looked).toBe(false)
  })

  it('changes nothing where the setup sheet tells of a failure after an answer', async () => {
    const { port } = host([])
    const view = renderHook(useSetupLook, { initialProps: look(port, { makes: false }) })
    act(() => {
      view.result.current.report([CODEX])
    })
    act(() => {
      view.result.current.report(null)
    })
    expect(view.result.current.notFound).toEqual([CODEX])
    expect(view.result.current.looked).toBe(true)
  })

  it('ends the wait where the setup sheet tells that its look gave no answer', async () => {
    const { port } = host([])
    const view = renderHook(useSetupLook, { initialProps: look(port, { makes: false }) })
    expect(view.result.current.looked).toBe(false)
    act(() => {
      view.result.current.report(null)
    })
    expect(view.result.current.looked).toBe(true)
    expect(view.result.current.notFound).toEqual([])
  })

  it('keeps the answer of a look that comes after its key has changed, for the same opening', async () => {
    const { port, controls, release } = host([CODEX], true)
    const view = renderHook(useSetupLook, { initialProps: look(port) })
    await waitFor(() => {
      expect(controls.setupCalls).toEqual(['list:shell:opening'])
    })
    view.rerender(look(port, { key: 'second', makes: false }))
    await act(async () => {
      release()
      await Promise.resolve()
    })
    await waitFor(() => {
      expect(controls.setupCalls).toEqual(['list:shell:opening', 'cancel:one'])
    })
    expect(view.result.current.notFound).toEqual([CODEX])
  })

  it('drops the answer where the opening has changed while the look was out', async () => {
    const { port, controls, release } = host([CODEX], true)
    let token = 'opening'
    const view = renderHook(useSetupLook, { initialProps: look(port, { openings: { tokenOf: () => token } }) })
    await waitFor(() => {
      expect(controls.setupCalls).toEqual(['list:shell:opening'])
    })
    token = 'later'
    await act(async () => {
      release()
      await Promise.resolve()
    })
    await waitFor(() => {
      expect(controls.setupCalls).toEqual(['list:shell:opening', 'cancel:one'])
    })
    expect(view.result.current.notFound).toEqual([])
  })

  it('takes the failure of an older visit’s look for nothing of the visit that is current', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
    const { port: stand } = host([CODEX])
    // The first read fails only when told to; the second never answers.
    let reads = 0
    let refuse: (error: Error) => void = () => undefined
    const port: HostPort = {
      ...stand,
      setupList: () => {
        reads += 1
        if (reads > 1) return new Promise<SetupList>(() => undefined)
        return new Promise<SetupList>((_, reject) => {
          refuse = reject
        })
      }
    }
    const view = renderHook(useSetupLook, { initialProps: look(port) })
    expect(reads).toBe(1)
    // The key changes while the first look is out, and the new visit makes its own look.
    act(() => {
      vi.advanceTimersByTime(1_500)
    })
    view.rerender(look(port, { key: 'second' }))
    expect(reads).toBe(2)
    expect(view.result.current.looked).toBe(false)
    // The first look passes its bound: that does not end the wait of the visit that is current.
    act(() => {
      vi.advanceTimersByTime(LOOK_BOUND_MS - 1_500)
    })
    expect(view.result.current.looked).toBe(false)
    // The new look passes its bound: every offer is drawn.
    act(() => {
      vi.advanceTimersByTime(1_500)
    })
    expect(view.result.current.looked).toBe(true)
    expect(view.result.current.notFound).toEqual([])
    // The first look fails at last. The visit that is current still draws every offer, and makes no look again.
    await act(async () => {
      refuse(new Error('The host did not answer.'))
    })
    expect(view.result.current.looked).toBe(true)
    expect(view.result.current.notFound).toEqual([])
    expect(chips(view.result.current.notFound)).toEqual(['Claude Code', 'Codex CLI'])
    expect(reads).toBe(2)
  })
})

/** The session screen on its own, opened as a route into the session opens it. */
function OnSession({ sessionId, initialPane }: { readonly sessionId: string; readonly initialPane?: 'terminal' }): ReactNode {
  const lifecycle = useLifecycle(null)
  return (
    <MobileSession
      sessionId={sessionId}
      surface="ios"
      lifecycle={lifecycle}
      connected={true}
      initialPane={initialPane}
      onBack={() => undefined}
    />
  )
}

const paneShown = () => document.querySelector('[data-pane]')?.getAttribute('data-pane') ?? null

/** Lets what the screen would do by itself happen. */
async function quiet(milliseconds = 300): Promise<void> {
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, milliseconds))
  })
}

describe('the session screen that opens on the terminal', () => {
  it('reads the setup once for its visit, and lets the visit go', async () => {
    const { port, controls } = fakeHost()
    controls.reachAsPhone({ rights: ['session.view', 'terminal.input', 'host.manage'] })
    controls.offerAgents(2)
    controls.setSetup(list([CODEX]), REVIEW, 'refused')
    const session = controls.addWorkingSession()
    render(
      <AppProvider port={port}>
        <OnSession sessionId={session} initialPane="terminal" />
      </AppProvider>
    )
    await waitFor(() => {
      expect(controls.setupCalls).toHaveLength(2)
    }, WAIT)
    expect(controls.setupCalls[0]).toMatch(new RegExp(`^list:${session}:.+`))
    expect(controls.setupCalls[1]).toBe('cancel:one')
    expect(paneShown()).toBe('terminal')
    await quiet()
    expect(controls.setupCalls).toHaveLength(2)
    expect(controls.launches).toEqual([])
  })

  it('makes no look where the device may not manage the host', async () => {
    const { port, controls } = fakeHost()
    controls.reachAsPhone({ rights: ['session.view', 'terminal.input'] })
    controls.offerAgents(2)
    controls.setSetup(list([CODEX]), REVIEW, 'refused')
    const session = controls.addWorkingSession()
    render(
      <AppProvider port={port}>
        <OnSession sessionId={session} initialPane="terminal" />
      </AppProvider>
    )
    await waitFor(() => {
      expect(controls.terminalViews.length).toBeGreaterThan(0)
    }, WAIT)
    await quiet()
    expect(paneShown()).toBe('terminal')
    expect(controls.setupCalls).toEqual([])
  })

  it('makes no second read where the conversation made the visit’s look before the terminal was shown', async () => {
    const { port, controls } = fakeHost()
    controls.reachAsPhone({ rights: ['session.view', 'terminal.input', 'host.manage'] })
    controls.offerAgents(2)
    controls.setSetup(list([CODEX]), REVIEW, 'refused')
    const session = controls.addWorkingSession()
    render(
      <AppProvider port={port}>
        <OnSession sessionId={session} />
      </AppProvider>
    )
    await screen.findByRole('button', { name: 'Set up OpenCode' }, WAIT)
    fireEvent.click(screen.getByRole('tab', { name: 'Terminal' }))
    await waitFor(() => {
      expect(controls.setupCalls).toContain('cancel:one')
      expect(paneShown()).toBe('terminal')
    }, WAIT)
    await quiet()
    expect(controls.setupCalls.filter((call) => call.startsWith('list:'))).toHaveLength(1)
  })

  it('draws no row while the visit’s look is held, and then the row without the agent that was not found', async () => {
    const { port, controls, release } = host([CODEX], true)
    controls.reachAsPhone({ rights: ['session.view', 'terminal.input', 'host.manage'] })
    controls.offerAgents(2)
    const session = controls.addWorkingSession()
    render(
      <AppProvider port={port}>
        <OnSession sessionId={session} initialPane="terminal" />
      </AppProvider>
    )
    // The look is out, and the terminal view has read the surface that the row is drawn from.
    await waitFor(() => {
      expect(controls.setupCalls.filter((call) => call.startsWith('list:'))).toHaveLength(1)
      expect(controls.terminalViews[0]?.launchReads).toBeGreaterThan(0)
    }, WAIT)
    await quiet()
    expect(paneShown()).toBe('terminal')
    // No row stands, so none can move when the look answers.
    expect(screen.queryByRole('group', { name: 'Terminal shortcuts' })).toBeNull()
    await act(async () => {
      release()
      await Promise.resolve()
    })
    const group = await screen.findByRole('group', { name: 'Terminal shortcuts' }, WAIT)
    expect(within(group).getAllByRole('button').map((button) => button.textContent)).toEqual(['Try Claude Code'])
  })

  it('draws every agent in the row where the visit’s look never answers, once the look has passed its bound', async () => {
    // The look is never released: a host that does not answer must not leave the terminal with no row at all.
    const { port, controls } = host([CODEX], true)
    controls.reachAsPhone({ rights: ['session.view', 'terminal.input', 'host.manage'] })
    controls.offerAgents(2)
    const session = controls.addWorkingSession()
    render(
      <AppProvider port={port}>
        <OnSession sessionId={session} initialPane="terminal" />
      </AppProvider>
    )
    await waitFor(() => {
      expect(controls.setupCalls.filter((call) => call.startsWith('list:'))).toHaveLength(1)
      expect(controls.terminalViews[0]?.launchReads).toBeGreaterThan(0)
    }, WAIT)
    await quiet()
    expect(paneShown()).toBe('terminal')
    expect(screen.queryByRole('group', { name: 'Terminal shortcuts' })).toBeNull()
    // The bound is five seconds from the look's start, and the wait here ends at eight.
    const group = await screen.findByRole('group', { name: 'Terminal shortcuts' }, WAIT)
    expect(within(group).getAllByRole('button').map((button) => button.textContent)).toEqual([
      'Try Claude Code',
      'Try Codex CLI'
    ])
  })
})

describe('the conversation’s starts', () => {
  it('draws no start while the visit’s look is held, and then the starts without the agent that was not found', async () => {
    const { port, controls, release } = host([CODEX], true)
    controls.reachAsPhone({ rights: ['session.view', 'terminal.input', 'host.manage'] })
    controls.offerAgents(2)
    const session = controls.addWorkingSession()
    render(
      <AppProvider port={port}>
        <OnSession sessionId={session} />
      </AppProvider>
    )
    await waitFor(() => {
      expect(controls.setupCalls.filter((call) => call.startsWith('list:'))).toHaveLength(1)
    }, WAIT)
    await quiet()
    // The look is out: no start stands, so none can move when the look answers.
    expect(screen.queryByRole('group', { name: 'Terminal shortcuts' })).toBeNull()
    await act(async () => {
      release()
      await Promise.resolve()
    })
    const group = await screen.findByRole('group', { name: 'Terminal shortcuts' }, WAIT)
    expect(within(group).getAllByRole('button').map((button) => button.textContent)).toEqual(['Try Claude Code'])
  })

  it('returns the start that the first look hid when the look of a new visit finds its program, after a round trip through the Terminal tab', async () => {
    const { port: stand, controls } = fakeHost()
    controls.reachAsPhone({ rights: ['session.view', 'terminal.input', 'host.manage'] })
    controls.offerAgents(2)
    controls.setSetup(list([CODEX]), REVIEW, 'refused')
    const session = controls.addWorkingSession()
    // The first look answers at once; the second is held until `release`.
    let reads = 0
    let release: () => void = () => undefined
    const gate = new Promise<void>((resolve) => {
      release = resolve
    })
    const port: HostPort = {
      ...stand,
      setupList: async (id, opening) => {
        reads += 1
        const read = await stand.setupList(id, opening)
        if (reads === 2) await gate
        return read
      }
    }
    render(
      <AppProvider port={port}>
        <OnSession sessionId={session} />
      </AppProvider>
    )
    const shortcuts = () =>
      within(screen.getByRole('group', { name: 'Terminal shortcuts' }))
        .getAllByRole('button')
        .map((button) => button.textContent)
    await waitFor(() => {
      expect(shortcuts()).toEqual(['Try Claude Code'])
    }, WAIT)
    // The program is found from now on, but only the look of the next visit says so.
    controls.setSetup(list([]), REVIEW, 'refused')
    fireEvent.click(screen.getByRole('tab', { name: 'Terminal' }))
    await waitFor(() => {
      expect(paneShown()).toBe('terminal')
    }, WAIT)
    fireEvent.click(screen.getByRole('tab', { name: 'Chat' }))
    await waitFor(() => {
      expect(paneShown()).toBe('semantic')
      expect(reads).toBe(2)
    }, WAIT)
    await quiet()
    // Until the new visit's look answers, the opening's last answer stands: the start that stands does not move.
    expect(shortcuts()).toEqual(['Try Claude Code'])
    await act(async () => {
      release()
      await Promise.resolve()
    })
    await waitFor(() => {
      expect(shortcuts()).toEqual(['Try Claude Code', 'Try Codex CLI'])
    }, WAIT)
  })

  it('draws every start where the visit’s look never answers, once the look has passed its bound', async () => {
    // The look is never released: a host that does not answer must not leave the visit with no start at all.
    const { port, controls } = host([CODEX], true)
    controls.reachAsPhone({ rights: ['session.view', 'terminal.input', 'host.manage'] })
    controls.offerAgents(2)
    const session = controls.addWorkingSession()
    render(
      <AppProvider port={port}>
        <OnSession sessionId={session} />
      </AppProvider>
    )
    await waitFor(() => {
      expect(controls.setupCalls.filter((call) => call.startsWith('list:'))).toHaveLength(1)
    }, WAIT)
    await quiet()
    expect(screen.queryByRole('group', { name: 'Terminal shortcuts' })).toBeNull()
    // The bound is five seconds from the look's start, and the wait here ends at eight.
    const group = await screen.findByRole('group', { name: 'Terminal shortcuts' }, WAIT)
    expect(within(group).getAllByRole('button').map((button) => button.textContent)).toEqual([
      'Try Claude Code',
      'Try Codex CLI'
    ])
  })
})
