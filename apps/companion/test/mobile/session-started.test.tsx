/**
 * An agent started from the conversation of a session with no agent (KR-REQ-12.25).
 *
 * A session opens on the conversation, whatever started it, so the opening takes nothing. Where no agent
 * runs the conversation holds the palette of starts, and a press of one is the one act that brings the
 * terminal: it arms that offer and shows the terminal; the terminal view reads the launch surface on its
 * own link, takes control only where that read says that nobody holds the input, and makes ONE launch on
 * that link. Every case opens the shell session of the stand-in, which runs no agent, and counts the takes
 * that the stand-in's views were asked for: a take that should not happen would end the control that
 * another holder has.
 */

import { afterEach, describe, expect, it } from 'vitest'
import { act, cleanup, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import type { ReactNode } from 'react'

import { AppProvider } from '../../src/app/state'
import { fakeHost, type FakeHostControls } from '../../src/host/fake'
import type { HostPort } from '../../src/host/port'
import { SETTLE_MS } from '../../src/mobile/session/settle'
import { MobileSession } from '../../src/mobile/views/MobileSession'
import { useLifecycle } from '../../src/mobile/useLifecycle'

const WAIT = { timeout: 8000 }
const SWITCH = { name: 'Take control' }
const HOLDER = "Another connection holds this terminal's input."
/** A refusal that the host gives a take: the program reads keys in a form the view does not send. */
const REFUSAL = 'the program reads keys in a form the view does not send.'

afterEach(() => {
  cleanup()
})

/** The session screen on its own, opened as the phone's shell opens a session that names no view. */
function OnSession({ sessionId }: { readonly sessionId: string }): ReactNode {
  const lifecycle = useLifecycle(null)
  return (
    <MobileSession
      sessionId={sessionId}
      surface="ios"
      lifecycle={lifecycle}
      connected={true}
      onBack={() => undefined}
    />
  )
}

/** A shell session of the stand-in that runs no agent, and the screen on it. */
function openShellSession(port: HostPort, controls: FakeHostControls): void {
  const sessionId = controls.addWorkingSession()
  render(
    <AppProvider port={port}>
      <OnSession sessionId={sessionId} />
    </AppProvider>
  )
}

/** How many times any terminal view of the session was asked to take control. */
function takes(controls: FakeHostControls): number {
  return controls.terminalViews.flatMap((view) => view.inputs).filter((input) => input.kind === 'take').length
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

describe('the conversation of a session with no agent', () => {
  it('opens_on_the_conversation_with_the_palette_and_takes_nothing', async () => {
    const { port, controls } = fakeHost()
    openShellSession(port, controls)
    await litPalette()
    await quiet()
    expect(paneShown()).toBe('semantic')
    expect(takes(controls)).toBe(0)
    expect(controls.terminalViews).toHaveLength(0)
  })

  it('shows_the_terminal_takes_control_once_where_the_terminals_read_says_free_and_makes_one_launch', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    openShellSession(port, controls)
    await pressFirstStart(person)
    await screen.findByRole('switch', { ...SWITCH, checked: true }, WAIT)
    await waitFor(() => {
      expect(controls.launches).toHaveLength(1)
    }, WAIT)
    await quiet()
    expect(paneShown()).toBe('terminal')
    expect(takes(controls)).toBe(1)
    expect(controls.launches).toHaveLength(1)
  })

  it('stays_on_the_terminal_after_the_launch_and_does_not_change_the_view_by_itself', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    openShellSession(port, controls)
    await pressFirstStart(person)
    await waitFor(() => {
      expect(controls.launches).toHaveLength(1)
    }, WAIT)
    await quiet(300)
    expect(paneShown()).toBe('terminal')
  })

  it('puts_the_focus_on_the_programs_keyboard_after_the_launch', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    openShellSession(port, controls)
    await pressFirstStart(person)
    await waitFor(() => {
      expect(controls.launches).toHaveLength(1)
    }, WAIT)
    await waitFor(() => {
      expect(document.activeElement?.hasAttribute('data-program-keyboard')).toBe(true)
    }, WAIT)
  })

  it('leaves_the_focus_on_the_terminal_tab_where_the_switchs_own_show_leaves_it', async () => {
    const person = userEvent.setup()
    const focused = (): string => {
      const node = document.activeElement
      return node === null ? 'nothing' : `${node.getAttribute('role') ?? node.tagName.toLowerCase()} ${node.textContent}`
    }
    // The switch's own show, by the keyboard: an arrow key from Chat shows the terminal and the focus follows to its tab.
    const viaSwitch = fakeHost()
    openShellSession(viaSwitch.port, viaSwitch.controls)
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
    openShellSession(viaStart.port, viaStart.controls)
    await pressFirstStart(person)
    expect(paneShown()).toBe('terminal')
    expect(focused()).toBe(left)
  })

  it('does_not_take_the_input_of_a_holder_and_names_the_holder_with_the_act_that_shows_the_terminal', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    controls.computerHoldsInput(true)
    openShellSession(port, controls)
    const group = await screen.findByRole('group', { name: 'Start an agent' }, WAIT)
    await screen.findByText(HOLDER, {}, WAIT)
    const first = within(group).getAllByRole('button')[0]
    expect(first).toBeDisabled()
    await quiet(SETTLE_MS + 100)
    // A press on a dimmed start arms nothing: no take of the input and no launch were asked, and no terminal view opened.
    if (first !== undefined) await person.click(first)
    await quiet()
    expect(takes(controls)).toBe(0)
    expect(controls.launches).toHaveLength(0)
    expect(controls.terminalViews).toHaveLength(0)
    expect(paneShown()).toBe('semantic')
    // The one act that is offered shows the terminal; there the person takes control by the terminal's own act.
    await person.click(screen.getByRole('button', { name: 'Terminal' }))
    await waitFor(() => {
      expect(paneShown()).toBe('terminal')
    })
    await quiet(300)
    expect(takes(controls)).toBe(0)
    expect(controls.launches).toHaveLength(0)
  })

  it('takes_nothing_and_launches_nothing_where_the_computer_takes_the_input_after_the_palette_was_read', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    openShellSession(port, controls)
    // The palette lights from a read that said that nobody held the input.
    await litPalette()
    // The computer takes the input after that read and before the press.
    controls.computerHoldsInput(true)
    const first = within(screen.getByRole('group', { name: 'Start an agent' })).getAllByRole('button')[0]
    if (first === undefined) throw new Error('The palette has no start.')
    if (!first.hasAttribute('disabled')) await person.click(first)
    // The terminal's own read says who holds the input: the start ends with no take and no launch, in the holder's words.
    await screen.findAllByText(HOLDER, {}, WAIT)
    await quiet(300)
    expect(takes(controls)).toBe(0)
    expect(controls.launches).toHaveLength(0)
  })

  it('makes_no_launch_where_the_take_is_refused', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    controls.holdTerminalControl()
    openShellSession(port, controls)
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
    openShellSession(port, controls)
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
