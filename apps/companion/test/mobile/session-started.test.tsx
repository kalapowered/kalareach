/**
 * A session that this phone has just started, with no window of the computer's own, opens with
 * control taken (KR-REQ-12.25).
 *
 * The opening that follows such a start carries a mark. When the terminal view is ready and the
 * phone may type, the screen takes control once, with the call that a press of the switch makes.
 * The first try spends the mark, whatever comes of it, and the shell takes it out of the place and
 * out of every place it keeps: a place that comes back opens without it. An opening that carries no
 * mark takes nothing by itself. A take that was refused, a view that attaches again, a right to type
 * that goes and comes back, control that the person gave back or another person took, a screen that
 * the boundary draws anew and a mark that ran out never make the screen ask a second time.
 *
 * Every case counts the takes that the stand-in's views were asked for, and a take that should not
 * happen shows: it would end the control that another holder has.
 */

import { afterEach, describe, expect, it, vi } from 'vitest'
import { act, cleanup, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import type { ComponentProps, ReactNode } from 'react'

import { AppProvider } from '../../src/app/state'
import { fakeHost, type FakeHostControls } from '../../src/host/fake'
import { EVERY_RIGHT } from '../../src/host/fake-state'
import type { HostPort } from '../../src/host/port'
import { MobileApp } from '../../src/mobile/MobileApp'
import { MobileSession } from '../../src/mobile/views/MobileSession'
import { useLifecycle } from '../../src/mobile/useLifecycle'

const { SESSION_MAIN, fault } = vi.hoisted(() => {
  const listeners = new Set<() => void>()
  let on = false
  return {
    SESSION_MAIN: '8a7b6c50-22bb-4c3d-8e4f-000000000101',
    /** Whether the session screen throws as it draws; a case sets it, and the screen then draws again. */
    fault: {
      read: () => on,
      set: (next: boolean) => {
        on = next
        for (const listener of listeners) listener()
      },
      subscribe: (listener: () => void) => {
        listeners.add(listener)
        return () => {
          listeners.delete(listener)
        }
      }
    }
  }
})

// The session screen is the real one. Under the shell it can be made to throw, as a screen that fails
// while it draws does, so that the boundary around it shows its way on.
vi.mock('../../src/mobile/views/MobileSession', async (importOriginal) => {
  const real = await importOriginal<{ MobileSession: typeof MobileSession }>()
  const { createElement, useSyncExternalStore } = await import('react')
  function SessionThatCanFail(props: ComponentProps<typeof MobileSession>): ReactNode {
    if (useSyncExternalStore(fault.subscribe, fault.read)) throw new Error('The screen failed as it drew.')
    return createElement(real.MobileSession, props)
  }
  return { ...real, MobileSession: SessionThatCanFail }
})

// The list of sessions stands in for the sheet that starts one: its two buttons call what the sheet
// calls when the host has applied a start, with a window of the computer's own or without one.
vi.mock('../../src/mobile/views/Places', async (importOriginal) => {
  const real = await importOriginal<Record<string, unknown>>()
  const { createElement } = await import('react')
  function StartedList({
    onOpenStarted
  }: {
    readonly onOpenStarted: (sessionId: string, windowOpened: boolean) => void
  }): ReactNode {
    return createElement(
      'div',
      null,
      createElement(
        'button',
        {
          type: 'button',
          onClick: () => {
            onOpenStarted(SESSION_MAIN, false)
          }
        },
        'Start without a window'
      ),
      createElement(
        'button',
        {
          type: 'button',
          onClick: () => {
            onOpenStarted(SESSION_MAIN, true)
          }
        },
        'Start with a window'
      )
    )
  }
  return { ...real, MobileSessions: StartedList }
})

const WAIT = { timeout: 8000 }
const SWITCH = { name: 'Take control' }
const NO_WINDOW = { name: 'Start without a window' }
const WITH_WINDOW = { name: 'Start with a window' }
/** A refusal that the host gives a take: the program reads keys in a form the view does not send. */
const REFUSAL = 'the program reads keys in a form the view does not send.'

afterEach(() => {
  cleanup()
  fault.set(false)
})

/** The session screen on its own, opened as the phone's shell opens it. */
function OnSession({
  startedHere = false,
  initialPane = 'terminal',
  onStartSpent
}: {
  readonly startedHere?: boolean
  readonly initialPane?: 'semantic' | 'terminal'
  readonly onStartSpent?: () => void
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
      onStartSpent={onStartSpent}
      onBack={() => undefined}
    />
  )
}

function show(port: HostPort, screenNode: ReactNode): ReturnType<typeof render> {
  return render(<AppProvider port={port}>{screenNode}</AppProvider>)
}

/** The phone's shell, on the list of sessions. */
function openShell(port: HostPort): void {
  window.history.replaceState(null, '', '/?tab=sessions')
  try {
    render(
      <AppProvider port={port}>
        <MobileApp surface="ios" storage={null} />
      </AppProvider>
    )
  } finally {
    window.history.replaceState(null, '', '/')
  }
}

/** How many times any terminal view of the session was asked to take control. */
function takes(controls: FakeHostControls): number {
  return controls.terminalViews.flatMap((view) => view.inputs).filter((input) => input.kind === 'take').length
}

/**
 * Whether any terminal view that is still open holds control now. A view the page has closed holds
 * nothing, as the host ends a lease with its view; the stand-in keeps the state it had when it closed.
 */
function someoneControls(controls: FakeHostControls): boolean {
  return controls.terminalViews.some((view) => !view.closed && view.control.state === 'controlling')
}

/** Lets what the screen would do by itself happen. */
async function quiet(milliseconds = 80): Promise<void> {
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, milliseconds))
  })
}

/** Waits until the terminal view is ready and the switch is there for the person. */
async function viewReady(): Promise<void> {
  await screen.findAllByTestId('mobile-terminal-line', {}, WAIT)
  await waitFor(() => {
    expect(screen.getByRole('switch', SWITCH)).toBeEnabled()
  }, WAIT)
}

/** Starts a session from the shell with no window, and waits until the screen has taken control. */
async function startedWithNoWindow(port: HostPort, controls: FakeHostControls): Promise<void> {
  openShell(port)
  await userEvent.click(await screen.findByRole('button', NO_WINDOW))
  await screen.findByRole('switch', { ...SWITCH, checked: true }, WAIT)
  await quiet()
  expect(takes(controls)).toBe(1)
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

  it('takes_nothing_when_the_person_changes_pane_while_the_view_is_not_yet_ready_and_comes_back', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    controls.holdTerminalViews()
    show(port, <OnSession startedHere />)
    await waitFor(() => {
      expect(controls.terminalViews.length).toBe(1)
    }, WAIT)
    await person.click(screen.getByRole('tab', { name: 'Conversation' }))
    await screen.findByTestId('mobile-conversation')
    await person.click(screen.getByRole('tab', { name: 'Terminal' }))
    await waitFor(() => {
      expect(controls.terminalViews.length).toBeGreaterThan(1)
    }, WAIT)
    const view = controls.terminalViews.at(-1)
    act(() => {
      view?.attach()
    })
    act(() => {
      view?.show()
    })
    await viewReady()
    await quiet()
    expect(takes(controls)).toBe(0)
    expect(screen.getByRole('switch', { ...SWITCH, checked: false })).toBeEnabled()
  })

  it('takes_nothing_when_the_view_is_ready_only_after_the_mark_has_run_out', async () => {
    const { port, controls } = fakeHost()
    controls.holdTerminalViews()
    show(port, <OnSession startedHere />)
    await waitFor(() => {
      expect(controls.terminalViews.length).toBe(1)
    }, WAIT)
    await quiet(10_500)
    const view = controls.terminalViews[0]
    act(() => {
      view?.attach()
    })
    act(() => {
      view?.show()
    })
    await viewReady()
    await quiet()
    expect(takes(controls)).toBe(0)
    expect(screen.getByRole('switch', { ...SWITCH, checked: false })).toBeEnabled()
  }, 30_000)

  it('takes_nothing_when_the_clock_is_past_the_deadline_before_the_marks_timer_has_run', async () => {
    const { port, controls } = fakeHost()
    controls.holdTerminalViews()
    const spent = vi.fn()
    show(port, <OnSession startedHere onStartSpent={spent} />)
    await waitFor(() => {
      expect(controls.terminalViews.length).toBe(1)
    }, WAIT)
    expect(spent).not.toHaveBeenCalled()
    // The clock goes past the deadline and the timer is not called, as the timers of an application
    // that the phone holds in the background are not: only the date is moved.
    vi.useFakeTimers({ toFake: ['Date'] })
    try {
      vi.setSystemTime(Date.now() + 11_000)
      const view = controls.terminalViews[0]
      act(() => {
        view?.attach()
      })
      act(() => {
        view?.show()
      })
      await viewReady()
      await quiet()
      expect(takes(controls)).toBe(0)
      expect(spent).toHaveBeenCalledTimes(1)
      expect(screen.getByRole('switch', { ...SWITCH, checked: false })).toBeEnabled()
    } finally {
      vi.useRealTimers()
    }
  })

  it('does_not_ask_again_after_the_take_is_refused_and_leaves_the_switch_to_the_person', async () => {
    const { port, controls } = fakeHost()
    controls.holdTerminalControl()
    show(port, <OnSession startedHere />)
    await waitFor(() => {
      expect(takes(controls)).toBe(1)
    }, WAIT)
    act(() => {
      controls.terminalViews[0]?.refuseControl(REFUSAL)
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

  it('does_not_ask_again_when_the_right_to_type_goes_and_comes_back_on_the_terminal', async () => {
    const { port, controls } = fakeHost()
    show(port, <OnSession startedHere />)
    await screen.findByRole('switch', { ...SWITCH, checked: true }, WAIT)
    await quiet()
    expect(takes(controls)).toBe(1)
    act(() => {
      controls.setRights(EVERY_RIGHT.filter((right) => right !== 'terminal.input'))
    })
    await waitFor(() => {
      expect(controls.terminalViews[0]?.control.state).toBe('watching')
    }, WAIT)
    act(() => {
      controls.setRights(EVERY_RIGHT)
    })
    await waitFor(() => {
      expect(screen.getByRole('switch', { ...SWITCH, checked: false })).toBeEnabled()
    }, WAIT)
    await quiet(250)
    expect(takes(controls)).toBe(1)
    expect(someoneControls(controls)).toBe(false)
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
})

describe('the mark that the shell keeps for a started session', () => {
  it('takes_control_once_and_not_again_when_the_place_comes_back_from_the_account_page', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    await startedWithNoWindow(port, controls)
    // Another person takes control from this phone; nothing of this phone's may take it back.
    act(() => {
      controls.terminalViews[0]?.loseControl()
    })
    await screen.findByRole('switch', { ...SWITCH, checked: false }, WAIT)
    await person.click(screen.getByRole('button', { name: 'Settings' }))
    const sheet = await screen.findByRole('dialog', { name: 'Settings' })
    await person.click(within(sheet).getByTestId('settings-account'))
    // The top bar comes first in the page, and its control is the first that names the way back.
    const [back] = await screen.findAllByRole('button', { name: 'Back' }, WAIT)
    if (back === undefined) throw new Error('The account page has no way back.')
    await person.click(back)
    await waitFor(() => {
      expect(controls.terminalViews.length).toBeGreaterThan(1)
    }, WAIT)
    await viewReady()
    await quiet()
    expect(takes(controls)).toBe(1)
    expect(someoneControls(controls)).toBe(false)
    expect(screen.getByRole('switch', { ...SWITCH, checked: false })).toBeEnabled()
  })

  it('does_not_take_again_when_the_boundary_draws_the_screen_anew', async () => {
    const person = userEvent.setup()
    const written = vi.spyOn(console, 'error').mockImplementation(() => undefined)
    try {
      const { port, controls } = fakeHost()
      await startedWithNoWindow(port, controls)
      act(() => {
        fault.set(true)
      })
      const again = await screen.findByRole('button', { name: 'Try again' })
      fault.set(false)
      await person.click(again)
      await waitFor(() => {
        expect(controls.terminalViews.length).toBeGreaterThan(1)
      }, WAIT)
      await viewReady()
      await quiet()
      expect(takes(controls)).toBe(1)
      expect(someoneControls(controls)).toBe(false)
      expect(screen.getByRole('switch', { ...SWITCH, checked: false })).toBeEnabled()
    } finally {
      written.mockRestore()
    }
  })

  it('takes_nothing_for_a_start_that_opened_a_window_of_the_computers_own', async () => {
    const { port, controls } = fakeHost()
    openShell(port)
    await userEvent.click(await screen.findByRole('button', WITH_WINDOW))
    await viewReady()
    await quiet()
    expect(takes(controls)).toBe(0)
    expect(screen.getByRole('switch', { ...SWITCH, checked: false })).toBeEnabled()
  })
})
