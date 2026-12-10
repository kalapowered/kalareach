/**
 * A session that this phone has just started opens with control taken (KR-REQ-12.25).
 *
 * The opening that follows the phone's own applied start carries a mark. When the terminal view is
 * ready and the phone may type, the screen takes control once, with the call that a press of the
 * switch makes. The first try spends the mark, whatever comes of it. An opening that carries no mark
 * takes nothing by itself, and a take that was refused, a view that attaches again or control that
 * the person gave back never makes the screen ask a second time.
 */

import { afterEach, describe, expect, it } from 'vitest'
import { act, cleanup, render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import type { ReactNode } from 'react'

import { AppProvider } from '../../src/app/state'
import { fakeHost, type FakeHostControls } from '../../src/host/fake'
import type { HostPort } from '../../src/host/port'
import { MobileSession } from '../../src/mobile/views/MobileSession'
import { useLifecycle } from '../../src/mobile/useLifecycle'

const SESSION_MAIN = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const WAIT = { timeout: 8000 }
const SWITCH = { name: 'Take control' }

afterEach(() => {
  cleanup()
})

/** The session screen on its own, opened as the phone's shell opens it. */
function OnSession({
  startedHere = false,
  initialPane = 'terminal'
}: {
  readonly startedHere?: boolean
  readonly initialPane?: 'semantic' | 'terminal'
}): ReactNode {
  const lifecycle = useLifecycle(null)
  return (
    <MobileSession
      sessionId={SESSION_MAIN}
      surface="ios"
      lifecycle={lifecycle}
      connected={true}
      initialPane={initialPane}
      startedHere={startedHere}
      onBack={() => undefined}
    />
  )
}

function show(port: HostPort, screenNode: ReactNode): ReturnType<typeof render> {
  return render(<AppProvider port={port}>{screenNode}</AppProvider>)
}

/** How many times any terminal view of the session was asked to take control. */
function takes(controls: FakeHostControls): number {
  return controls.terminalViews.flatMap((view) => view.inputs).filter((input) => input.kind === 'take').length
}

/** Lets what the screen would do by itself happen. */
async function quiet(): Promise<void> {
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 80))
  })
}

/** Waits until the terminal view is ready and the switch is there for the person. */
async function viewReady(): Promise<void> {
  await screen.findAllByTestId('mobile-terminal-line', {}, WAIT)
  await waitFor(() => {
    expect(screen.getByRole('switch', SWITCH)).toBeEnabled()
  }, WAIT)
}

describe('the control a session takes when this phone has just started it', () => {
  it('takes_control_once_when_the_view_is_ready_and_the_opening_carries_the_mark', async () => {
    const { port, controls } = fakeHost()
    show(port, <OnSession startedHere />)
    await screen.findByRole('switch', { ...SWITCH, checked: true }, WAIT)
    await quiet()
    expect(takes(controls)).toBe(1)
    expect(controls.terminalViews[0]?.control.state).toBe('controlling')
  })

  it('takes_nothing_by_itself_when_the_opening_carries_no_mark', async () => {
    const { port, controls } = fakeHost()
    show(port, <OnSession />)
    await viewReady()
    await quiet()
    expect(takes(controls)).toBe(0)
    expect(screen.getByRole('switch', { ...SWITCH, checked: false })).toBeEnabled()
  })

  it('takes_nothing_when_the_person_changes_to_another_pane_before_the_view_is_ready', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    show(port, <OnSession startedHere initialPane="semantic" />)
    await screen.findByTestId('mobile-conversation')
    await person.click(screen.getByRole('tab', { name: 'Terminal' }))
    await viewReady()
    await quiet()
    expect(takes(controls)).toBe(0)
    expect(screen.getByRole('switch', { ...SWITCH, checked: false })).toBeEnabled()
  })

  it('does_not_ask_again_after_the_take_is_refused_and_leaves_the_switch_to_the_person', async () => {
    const { port, controls } = fakeHost()
    controls.holdTerminalControl()
    show(port, <OnSession startedHere />)
    await waitFor(() => {
      expect(takes(controls)).toBe(1)
    }, WAIT)
    act(() => {
      controls.terminalViews[0]?.refuseControl('Another device holds the terminal.')
    })
    await waitFor(() => {
      expect(screen.getByRole('switch', SWITCH)).not.toHaveAttribute('aria-busy', 'true')
    })
    await quiet()
    expect(takes(controls)).toBe(1)
    expect(screen.getByRole('switch', { ...SWITCH, checked: false })).toBeEnabled()
  })

  it('does_not_ask_again_when_the_view_attaches_again', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    show(port, <OnSession startedHere />)
    await screen.findByRole('switch', { ...SWITCH, checked: true }, WAIT)
    await person.click(screen.getByRole('tab', { name: 'Conversation' }))
    await screen.findByTestId('mobile-conversation')
    await person.click(screen.getByRole('tab', { name: 'Terminal' }))
    await waitFor(() => {
      expect(controls.terminalViews.length).toBeGreaterThan(1)
    }, WAIT)
    await viewReady()
    await quiet()
    expect(takes(controls)).toBe(1)
    expect(screen.getByRole('switch', { ...SWITCH, checked: false })).toBeEnabled()
  })

  it('does_not_ask_again_after_the_person_gives_control_back', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    show(port, <OnSession startedHere />)
    await person.click(await screen.findByRole('switch', { ...SWITCH, checked: true }, WAIT))
    await screen.findByRole('switch', { ...SWITCH, checked: false }, WAIT)
    await quiet()
    expect(takes(controls)).toBe(1)
    expect(screen.getByRole('switch', { ...SWITCH, checked: false })).toBeEnabled()
  })

  it('has_no_mark_left_when_the_person_leaves_and_comes_back', async () => {
    const { port, controls } = fakeHost()
    const visit = (stage: 'first' | 'away' | 'again'): ReactNode => (
      <AppProvider port={port}>
        {stage === 'away' ? null : <OnSession key={stage} startedHere={stage === 'first'} />}
      </AppProvider>
    )
    const { rerender } = render(visit('first'))
    await screen.findByRole('switch', { ...SWITCH, checked: true }, WAIT)
    rerender(visit('away'))
    rerender(visit('again'))
    await waitFor(() => {
      expect(controls.terminalViews.length).toBeGreaterThan(1)
    }, WAIT)
    await viewReady()
    await quiet()
    expect(takes(controls)).toBe(1)
    expect(screen.getByRole('switch', { ...SWITCH, checked: false })).toBeEnabled()
  })
})
