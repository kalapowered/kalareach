/**
 * An agent started from the conversation of a session, and the mark of a session that this phone has
 * just started (KR-REQ-12.25).
 *
 * A session opens on the conversation, so the opening takes nothing and spends nothing. Where no agent
 * runs the conversation holds the palette of starts, and a press of one is the one act that brings the
 * terminal: it arms that offer, shows the terminal, takes control where nobody else holds the input and
 * makes ONE launch on the terminal view's own link. The opening that follows this phone's own applied
 * start carries a mark; the first press spends it and may take the input from a holder, which only a
 * session this phone has just started can have. The shell takes the mark out of the place and out of
 * every place it keeps, so a place that comes back opens without it.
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
import type { HostPort } from '../../src/host/port'
import { MobileApp } from '../../src/mobile/MobileApp'
import { SETTLE_MS } from '../../src/mobile/session/settle'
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

/** The session screen on its own, opened as the phone's shell opens a session that names no view. */
function OnSession({
  startedHere = false,
  onStartSpent
}: {
  readonly startedHere?: boolean
  readonly onStartSpent?: () => void
}): ReactNode {
  const lifecycle = useLifecycle(null)
  return (
    <MobileSession
      sessionId={SESSION_MAIN}
      surface="ios"
      lifecycle={lifecycle}
      connected={true}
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

const paneShown = () => document.querySelector('[data-pane]')?.getAttribute('data-pane') ?? null

/** Waits until the palette stands with its starts lit, and lets the settle time of a start that has just come pass. */
async function litPalette(): Promise<HTMLElement> {
  const group = await screen.findByRole('group', { name: 'Start an agent' }, WAIT)
  await waitFor(() => {
    expect(within(group).getAllByRole('button')[0]).toBeEnabled()
  }, WAIT)
  await quiet(SETTLE_MS + 100)
  return group
}

/** Presses the first start of the palette, as a finger does. */
async function pressFirstStart(person: ReturnType<typeof userEvent.setup>): Promise<void> {
  const group = await litPalette()
  const first = within(group).getAllByRole('button')[0]
  if (first === undefined) throw new Error('The palette has no start.')
  await person.click(first)
}

describe('the conversation of a session that this phone has just started', () => {
  it('opens_on_the_conversation_with_the_palette_and_takes_nothing_and_spends_nothing', async () => {
    const spent = vi.fn()
    const { port, controls } = fakeHost()
    show(port, <OnSession startedHere onStartSpent={spent} />)
    await litPalette()
    await quiet()
    expect(paneShown()).toBe('semantic')
    expect(takes(controls)).toBe(0)
    expect(spent).not.toHaveBeenCalled()
  })

  it('spends_the_mark_at_the_first_press_shows_the_terminal_takes_control_once_and_makes_one_launch', async () => {
    const person = userEvent.setup()
    const spent = vi.fn()
    const { port, controls } = fakeHost()
    show(port, <OnSession startedHere onStartSpent={spent} />)
    await pressFirstStart(person)
    expect(spent).toHaveBeenCalledTimes(1)
    await screen.findByRole('switch', { ...SWITCH, checked: true }, WAIT)
    await waitFor(() => {
      expect(controls.launches).toHaveLength(1)
    }, WAIT)
    await quiet()
    expect(paneShown()).toBe('terminal')
    expect(takes(controls)).toBe(1)
    expect(controls.launches).toHaveLength(1)
    expect(spent).toHaveBeenCalledTimes(1)
  })

  it('stays_on_the_terminal_after_the_launch_and_does_not_change_the_view_by_itself', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    show(port, <OnSession startedHere />)
    await pressFirstStart(person)
    await waitFor(() => {
      expect(controls.launches).toHaveLength(1)
    }, WAIT)
    await quiet(300)
    expect(paneShown()).toBe('terminal')
  })

  it('does_not_take_the_input_of_a_holder_even_while_the_mark_stands_and_asks_for_no_launch', async () => {
    const spent = vi.fn()
    const { port, controls } = fakeHost()
    controls.computerHoldsInput(true)
    show(port, <OnSession startedHere onStartSpent={spent} />)
    const group = await screen.findByRole('group', { name: 'Start an agent' }, WAIT)
    await screen.findByText("Another connection holds this terminal's input.", {}, WAIT)
    expect(within(group).getAllByRole('button')[0]).toBeDisabled()
    await quiet(SETTLE_MS + 100)
    // Nothing is armed: no take of the input and no launch were asked, and the mark is not spent by a press that was not made.
    expect(takes(controls)).toBe(0)
    expect(controls.launches).toHaveLength(0)
    expect(controls.terminalViews).toHaveLength(0)
    expect(spent).not.toHaveBeenCalled()
  })
})

describe('a start pressed in a session that carries no mark', () => {
  it('takes_control_once_where_nobody_holds_the_input_and_makes_one_launch', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    show(port, <OnSession />)
    await pressFirstStart(person)
    await waitFor(() => {
      expect(controls.launches).toHaveLength(1)
    }, WAIT)
    await quiet()
    expect(takes(controls)).toBe(1)
    expect(controls.launches).toHaveLength(1)
    expect(paneShown()).toBe('terminal')
  })

  it('leaves_the_focus_on_the_terminal_tab_where_the_switchs_own_show_leaves_it', async () => {
    const person = userEvent.setup()
    const focused = (): string => {
      const node = document.activeElement
      return node === null ? 'nothing' : `${node.getAttribute('role') ?? node.tagName.toLowerCase()} ${node.textContent}`
    }
    // The switch's own show, by the keyboard: an arrow key from Chat shows the terminal and the focus follows to its tab.
    const viaSwitch = fakeHost()
    show(viaSwitch.port, <OnSession />)
    const chat = await screen.findByRole('tab', { name: 'Chat' }, WAIT)
    chat.focus()
    await person.keyboard('{ArrowRight}')
    await waitFor(() => {
      expect(paneShown()).toBe('terminal')
    }, WAIT)
    const left = focused()
    expect(left).toBe('tab Terminal')
    cleanup()
    // An armed start's show leaves the focus on the same element, not on a button that went with the conversation.
    const viaStart = fakeHost()
    show(viaStart.port, <OnSession />)
    await pressFirstStart(person)
    await waitFor(() => {
      expect(paneShown()).toBe('terminal')
    }, WAIT)
    expect(focused()).toBe(left)
  })

  it('does_not_take_the_input_of_a_holder_and_names_the_holder_with_the_act_that_shows_the_terminal', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    controls.computerHoldsInput(true)
    show(port, <OnSession />)
    const group = await screen.findByRole('group', { name: 'Start an agent' }, WAIT)
    await screen.findByText("Another connection holds this terminal's input.", {}, WAIT)
    expect(within(group).getAllByRole('button')[0]).toBeDisabled()
    await quiet()
    // The press arms nothing: no take of the input and no launch were asked, and no terminal view was opened.
    expect(takes(controls)).toBe(0)
    expect(controls.launches).toHaveLength(0)
    expect(controls.terminalViews).toHaveLength(0)
    // The one act that is offered shows the terminal; there the person takes control by the terminal's own act.
    await person.click(screen.getByRole('button', { name: 'Terminal' }))
    await waitFor(() => {
      expect(paneShown()).toBe('terminal')
    })
    await quiet(300)
    expect(takes(controls)).toBe(0)
    expect(controls.launches).toHaveLength(0)
  })

  it('makes_no_launch_where_the_take_is_refused', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    controls.holdTerminalControl()
    show(port, <OnSession />)
    await pressFirstStart(person)
    await waitFor(() => {
      expect(takes(controls)).toBe(1)
    }, WAIT)
    act(() => {
      controls.terminalViews[0]?.refuseControl(REFUSAL)
    })
    await quiet(300)
    expect(takes(controls)).toBe(1)
    expect(controls.launches).toHaveLength(0)
    expect(screen.getByRole('switch', { ...SWITCH, checked: false })).toBeEnabled()
  })

  it('makes_no_launch_where_the_person_goes_back_to_the_conversation_before_control_is_taken', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    controls.holdTerminalControl()
    show(port, <OnSession />)
    await pressFirstStart(person)
    await waitFor(() => {
      expect(takes(controls)).toBe(1)
    }, WAIT)
    await person.click(screen.getByRole('tab', { name: 'Chat' }))
    await quiet(300)
    expect(controls.launches).toHaveLength(0)
    expect(paneShown()).toBe('semantic')
  })
})

describe('the mark that the shell keeps for a started session', () => {
  it('is_spent_at_the_first_press_and_a_place_that_comes_back_opens_without_it', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    openShell(port)
    await userEvent.click(await screen.findByRole('button', NO_WINDOW))
    await pressFirstStart(person)
    await waitFor(() => {
      expect(controls.launches).toHaveLength(1)
    }, WAIT)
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
    await screen.findByRole('tablist', { name: 'Session view' }, WAIT)
    await quiet()
    expect(takes(controls)).toBe(1)
    expect(someoneControls(controls)).toBe(false)
    expect(controls.launches).toHaveLength(1)
  })

  it('does_not_take_or_launch_again_when_the_boundary_draws_the_screen_anew', async () => {
    const person = userEvent.setup()
    const written = vi.spyOn(console, 'error').mockImplementation(() => undefined)
    try {
      const { port, controls } = fakeHost()
      openShell(port)
      await userEvent.click(await screen.findByRole('button', NO_WINDOW))
      await pressFirstStart(person)
      await waitFor(() => {
        expect(controls.launches).toHaveLength(1)
      }, WAIT)
      act(() => {
        fault.set(true)
      })
      const again = await screen.findByRole('button', { name: 'Try again' })
      fault.set(false)
      await person.click(again)
      await screen.findByRole('tablist', { name: 'Session view' }, WAIT)
      await quiet()
      expect(takes(controls)).toBe(1)
      expect(controls.launches).toHaveLength(1)
    } finally {
      written.mockRestore()
    }
  })

  it('opens_on_the_conversation_for_a_start_that_opened_a_window_of_the_computers_own_and_takes_nothing', async () => {
    const { port, controls } = fakeHost()
    openShell(port)
    await userEvent.click(await screen.findByRole('button', WITH_WINDOW))
    await litPalette()
    await quiet()
    expect(paneShown()).toBe('semantic')
    expect(takes(controls)).toBe(0)
  })
})
