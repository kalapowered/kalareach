/**
 * An agent started from the conversation of a session with no agent (KR-REQ-12.25).
 *
 * A session opens on the conversation, whatever started it, so the opening takes nothing. Where no agent
 * runs the conversation holds the palette of starts, and a press of one is the one act that brings the
 * terminal: it arms that offer and shows the terminal; the terminal view reads the launch surface on its
 * own link, takes control only where that read says that nobody holds the input, and makes ONE launch on
 * that link. Every case opens the working session of the stand-in, which has no agent bound (its listing says
 * that an agent is busy), and counts the takes that the stand-in's views were asked for: a take that should
 * not happen would end the control that another holder has.
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import type { ReactNode } from 'react'

import { LAUNCH_SURFACE_CADENCE_MS } from '../../src/app/launch-surface'
import { AppProvider, useApp } from '../../src/app/state'
import { Toast } from '../../src/components/ui'
import { fakeHost, type FakeHostControls } from '../../src/host/fake'
import type { HostPort, LaunchPress, SessionStanding } from '../../src/host/port'
import { SURFACE_WORDS, UNVERIFIED_WORDS } from '../../src/model/launch'
import { READING_WORDS } from '../../src/mobile/session/palette-rules'
import { SETTLE_MS } from '../../src/mobile/session/settle'
import { MobileSession } from '../../src/mobile/views/MobileSession'
import { useLifecycle } from '../../src/mobile/useLifecycle'

const WAIT = { timeout: 8000 }
const SWITCH = { name: 'Take control' }
const HOLDER = "Another connection holds this terminal's input."
/** A refusal that the host gives a take: the program reads keys in a form the view does not send. */
const REFUSAL = 'the program reads keys in a form the view does not send.'
/** What the view says of a take that the host refused because the lease moved after the view read it. */
const MOVED_ON = 'This view cannot take control: the input lease has moved on'
/** A share under which the session is opened again: the same session, a new opening, with the live screen and the input. */
const SHARE = '5d0e2a40-77aa-4b2c-9d3e-000000000901'
const SHARE_STANDING: SessionStanding = {
  state: 'open',
  via: 'share',
  grant_id: SHARE,
  actions: ['session.view', 'terminal.input'],
  includes_live_screen: true,
  history_from_ms: null,
  ends_at_ms: null
}

afterEach(() => {
  cleanup()
})

/** The session screen on its own, opened as the phone's shell opens a session that names no view. */
function OnSession({
  sessionId,
  grantId = null,
  connected = true
}: {
  readonly sessionId: string
  readonly grantId?: string | null
  readonly connected?: boolean
}): ReactNode {
  const lifecycle = useLifecycle(null)
  return (
    <MobileSession
      sessionId={sessionId}
      grantId={grantId}
      surface="ios"
      lifecycle={lifecycle}
      connected={connected}
      onBack={() => undefined}
    />
  )
}

/**
 * The port with its terminal views' close held until `release` is called, which ends it, or fails it where `fails`,
 * and with the reads of the launch surface that the session's own link makes counted. A close that fails never reaches
 * the stand-in's view, so that view stays open and holds the input, as a close that did nothing leaves it: a case that
 * reads the view's own `closed` after it reads the wrapper, and says nothing of the page.
 */
function withHeldClose(port: HostPort, fails = false) {
  let release: () => void = () => undefined
  const gate = new Promise<void>((resolve) => {
    release = resolve
  })
  const palette = { reads: 0 }
  const held: HostPort = {
    ...port,
    launchSurface: (params, opening) => {
      palette.reads += 1
      return port.launchSurface(params, opening)
    },
    openTerminalView: async (...args) => {
      const view = await port.openTerminalView(...args)
      return {
        ...view,
        close: () => gate.then(() => (fails ? Promise.reject(new Error('The close failed.')) : view.close()))
      }
    }
  }
  return { held, palette, release: () => release() }
}

/**
 * The shell's own passing card, drawn beside the screen with the properties that `MobileApp` gives it: what the
 * screen says in passing is seen there, and nowhere else on the screen.
 */
function PassingCard(): ReactNode {
  const { toast, dismissToast } = useApp()
  return <Toast message={toast} onDismiss={dismissToast} leaves />
}

/** The working session of the stand-in, which has no agent bound, and the screen on it. Answers the session's id. */
function openShellSession(port: HostPort, controls: FakeHostControls): string {
  const sessionId = controls.addWorkingSession()
  render(
    <AppProvider port={port}>
      <OnSession sessionId={sessionId} />
      <PassingCard />
    </AppProvider>
  )
  return sessionId
}

/** What holds the focus now, as its role (or tag) and its words. */
function focused(): string {
  const node = document.activeElement
  return node === null ? 'nothing' : `${node.getAttribute('role') ?? node.tagName.toLowerCase()} ${node.textContent}`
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

/** A tab switch or a connection change can follow as soon as the first start is enabled. */
async function waitForEnabledPalette(): Promise<HTMLElement> {
  const group = await screen.findByRole('group', { name: 'Terminal shortcuts' }, WAIT)
  await waitFor(() => {
    expect(within(group).getAllByRole('button')[0]).toBeEnabled()
  }, WAIT)
  return group
}

/** A new start can be enabled before it accepts a press. */
async function litPalette(): Promise<HTMLElement> {
  const group = await waitForEnabledPalette()
  await quiet(SETTLE_MS + 100)
  return group
}

/** The person takes control through the switch and the session grants it: the terminal view holds the input. */
async function holdInput(person: ReturnType<typeof userEvent.setup>, controls: FakeHostControls): Promise<void> {
  await waitFor(() => {
    expect(screen.getByRole('switch', { ...SWITCH, checked: false })).toBeEnabled()
  }, WAIT)
  await person.click(screen.getByRole('switch', { ...SWITCH, checked: false }))
  await waitFor(() => {
    expect(takes(controls)).toBe(1)
  }, WAIT)
  act(() => {
    controls.terminalViews[0]?.grantControl()
  })
  await screen.findByRole('switch', { ...SWITCH, checked: true }, WAIT)
}

/** The first start of the palette; the case fails where there is none. */
function firstStart(group: HTMLElement): HTMLElement {
  const first = within(group).getAllByRole('button')[0]
  if (first === undefined) throw new Error('The palette has no start.')
  return first
}

/** Presses the first start of the palette, as a finger does. */
async function pressFirstStart(person: ReturnType<typeof userEvent.setup>): Promise<void> {
  await person.click(firstStart(await litPalette()))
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

  it.each(['free', 'taken before grant', 'lost after grant', 'contact lost during return'])(
    'palette return to live with control %s',
    async (lease) => {
      const { port, controls } = fakeHost()
      controls.holdTerminalControl()
      const order: string[] = []
      let answer: () => void = () => {
        throw new Error('No return to the live screen.')
      }
      const held: HostPort = {
        ...port,
        openTerminalView: async (...args) => {
          const view = await port.openTerminalView(...args)
          return {
            ...view,
            move: async (move) => {
              if (!('live' in move)) return await view.move(move)
              order.push('return')
              await new Promise<void>((resolve, reject) => {
                const timer = setTimeout(() => reject(new Error('Return timed out.')), WAIT.timeout)
                answer = () => {
                  clearTimeout(timer)
                  resolve()
                }
              })
              await view.move(move)
              order.push('live')
            },
            launch: (press) => {
              order.push('launch')
              return view.launch(press)
            }
          }
        }
      }
      openShellSession(held, controls)
      await pressFirstStart(userEvent.setup())
      await waitFor(() => {
        expect(takes(controls)).toBe(1)
      }, WAIT)
      const view = controls.terminalViews[0]
      if (view === undefined) throw new Error('No terminal view opened.')
      expect(order).toEqual(['return'])
      expect(view.inputs).toEqual([expect.objectContaining({ kind: 'take', only_if_free: true })])
      act(() => {
        if (lease === 'taken before grant') view.anotherHolds(true)
        view.grantControl()
      })
      if (lease === 'taken before grant') {
        await waitFor(() => {
          expect(screen.getByTestId('terminal-status')).toHaveTextContent(MOVED_ON)
        }, WAIT)
      } else {
        // The start has reached the launch call and given the keyboard focus while the move waits.
        await waitFor(() => {
          expect(document.activeElement?.hasAttribute('data-program-keyboard')).toBe(true)
        }, WAIT)
        if (lease === 'contact lost during return') {
          act(() => {
            controls.setContact({ state: 'out_of_contact', since_ms: 1, escalates_at_ms: 60001 })
            controls.setContact(null)
          })
          expect(view.closed).toBe(false)
          expect(view.control.state).toBe('controlling')
        }
        if (lease === 'lost after grant') {
          act(() => {
            view.loseControl()
          })
          await screen.findByRole('switch', { ...SWITCH, checked: false }, WAIT)
        }
      }
      expect(order).toEqual(['return'])
      await act(async () => {
        answer()
      })
      await waitFor(() => {
        expect(order).toContain('live')
      }, WAIT)
      await quiet()
      if (lease === 'contact lost during return') {
        expect(screen.getByText('Start cancelled.')).toBeInTheDocument()
        expect(view.control.state).toBe('controlling')
      }
      expect(order).toEqual(lease === 'free' ? ['return', 'live', 'launch'] : ['return', 'live'])
      expect(controls.launches).toHaveLength(lease === 'free' ? 1 : 0)
      expect(takes(controls)).toBe(1)
    }
  )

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
    const group = await screen.findByRole('group', { name: 'Terminal shortcuts' }, WAIT)
    await screen.findByText(HOLDER, {}, WAIT)
    const first = firstStart(group)
    expect(first).toBeDisabled()
    await quiet(SETTLE_MS + 100)
    // A press on a dimmed start arms nothing: no take of the input and no launch were asked, and no terminal view opened.
    await person.click(first)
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
    // The act leaves the focus on the Terminal tab, as the switch's own show does.
    await waitFor(() => {
      expect(focused()).toBe('tab Terminal')
    }, WAIT)
    await quiet(300)
    expect(takes(controls)).toBe(0)
    expect(controls.launches).toHaveLength(0)
  })

  it('takes_nothing_and_launches_nothing_where_the_computer_takes_the_input_after_the_palette_was_read', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    openShellSession(port, controls)
    // The palette lights from a read that said that nobody held the input.
    const first = firstStart(await litPalette())
    // Every read of the surface from here on is held on its way, so the stand-in's answers come in the order that
    // the case gives them: the computer takes the input after the palette's read and before the press, and the start
    // that the old read lit is still lit, with no wait for it.
    const reads = controls.hold('launchSurface')
    controls.computerHoldsInput(true)
    expect(first).toBeEnabled()
    await person.click(first)
    await waitFor(() => {
      expect(paneShown()).toBe('terminal')
    }, WAIT)
    // The press showed the terminal; its own read is released and says who holds the input: the start ended with no
    // take and no launch, and the holder's words stand on the screen in the shell's passing card.
    reads.release()
    const words = await screen.findByText(HOLDER, {}, WAIT)
    expect(words.closest('.toast')).not.toBeNull()
    expect(takes(controls)).toBe(0)
    expect(controls.launches).toHaveLength(0)
  })

  it('takes_nothing_and_launches_nothing_where_the_opening_is_replaced_while_the_terminals_read_is_held', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    const sessionId = controls.addWorkingSession()
    const under = (grantId: string | null) => (
      <AppProvider port={port}>
        <OnSession sessionId={sessionId} grantId={grantId} />
      </AppProvider>
    )
    const view = render(under(null))
    const first = firstStart(await litPalette())
    controls.standings.answerOpens(sessionId, SHARE_STANDING)
    // The press shows the terminal and its own read is held on its way.
    const reads = controls.hold('launchSurface')
    await person.click(first)
    await waitFor(() => {
      expect(paneShown()).toBe('terminal')
    }, WAIT)
    await waitFor(() => {
      expect(reads.count).toBeGreaterThan(0)
    }, WAIT)
    // The same session is opened again under a share: a new opening, and a new terminal view under it.
    view.rerender(under(SHARE))
    await waitFor(() => {
      expect(controls.terminalViews.length).toBeGreaterThan(1)
    }, WAIT)
    reads.release()
    await quiet(500)
    expect(takes(controls)).toBe(0)
    expect(controls.launches).toHaveLength(0)
  })

  it('draws_no_palette_before_the_agents_read_under_the_opening_has_settled_also_where_the_conversation_is_served', async () => {
    const { port, controls } = fakeHost()
    const sessionId = controls.addWorkingSession()
    controls.records.setConversation(sessionId, 'served')
    // The host's answer of the conversation comes at once and says served; the agent's read stays out.
    const answers = controls.hold('sessionConversation')
    const reads = controls.hold('sessionAgents')
    render(
      <AppProvider port={port}>
        <OnSession sessionId={sessionId} />
      </AppProvider>
    )
    await waitFor(() => {
      expect(answers.count).toBeGreaterThan(0)
      expect(reads.count).toBeGreaterThan(0)
    }, WAIT)
    answers.release()
    await screen.findByTestId('mobile-conversation', {}, WAIT)
    await quiet(500)
    expect(screen.queryByTestId('palette')).toBeNull()
    expect(screen.queryByRole('group', { name: 'Terminal shortcuts' })).toBeNull()
    // The agent's read settles: the palette follows.
    reads.release()
    await screen.findByRole('group', { name: 'Terminal shortcuts' }, WAIT)
  })

  it('lights_no_start_after_a_return_from_the_terminal_before_that_visits_own_read_arrives_and_then_follows_it', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    openShellSession(port, controls)
    // The first visit's read said that nobody holds the input, and its starts are lit.
    await waitForEnabledPalette()
    await person.click(screen.getByRole('tab', { name: 'Terminal' }))
    await waitFor(() => {
      expect(paneShown()).toBe('terminal')
    }, WAIT)
    await quiet()
    // While the person is in the terminal the computer takes the input, and the next read is held on its way.
    controls.computerHoldsInput(true)
    const reads = controls.hold('launchSurface')
    await person.click(screen.getByRole('tab', { name: 'Chat' }))
    await waitFor(() => {
      expect(paneShown()).toBe('semantic')
    }, WAIT)
    await waitFor(() => {
      expect(reads.count).toBeGreaterThan(0)
    }, WAIT)
    await quiet(300)
    // The old reading says free; none of it is drawn before this visit's own read has arrived.
    const lit = screen
      .queryAllByRole('button', { name: /^Try / })
      .filter((start) => !start.hasAttribute('disabled'))
    expect(lit).toHaveLength(0)
    reads.release()
    // The visit's own read says that another holds the input: the starts follow it, dimmed, with the holder named.
    await screen.findByText(HOLDER, {}, WAIT)
    const group = screen.getByRole('group', { name: 'Terminal shortcuts' })
    for (const start of within(group).getAllByRole('button')) expect(start).toBeDisabled()
    expect(takes(controls)).toBe(0)
    expect(controls.launches).toHaveLength(0)
  })

  it('draws_no_palette_and_no_reading_words_at_a_later_visit_until_that_visits_own_read_arrives', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    openShellSession(port, controls)
    await waitForEnabledPalette()
    await person.click(screen.getByRole('tab', { name: 'Terminal' }))
    await waitFor(() => {
      expect(paneShown()).toBe('terminal')
    }, WAIT)
    // The conversation and the agent were read at the first visit and are not asked again for the later one: only the
    // palette's read is. It is held, and the screen draws neither the palette nor words about reading the conversation.
    const reads = controls.hold('launchSurface')
    await person.click(screen.getByRole('tab', { name: 'Chat' }))
    await waitFor(() => {
      expect(reads.count).toBeGreaterThan(0)
    }, WAIT)
    expect(paneShown()).toBe('semantic')
    expect(screen.queryByRole('group', { name: 'Terminal shortcuts' })).toBeNull()
    expect(screen.queryByTestId('palette')).toBeNull()
    expect(screen.queryByText(READING_WORDS)).toBeNull()
    reads.release()
    await waitForEnabledPalette()
  })

  it('lights_no_start_after_contact_returns_before_a_new_read_arrives_and_then_follows_it', async () => {
    const { port, controls } = fakeHost()
    const sessionId = controls.addWorkingSession()
    const tree = (connected: boolean) => (
      <AppProvider port={port}>
        <OnSession sessionId={sessionId} connected={connected} />
      </AppProvider>
    )
    const view = render(tree(true))
    await waitForEnabledPalette()
    view.rerender(tree(false))
    await waitFor(() => {
      expect(screen.getByTestId('palette-reason').textContent).toBe(SURFACE_WORDS.notInContact)
    }, WAIT)
    // Contact returns while the next read is held: the old reading, which said that nobody holds the input, is not
    // drawn lit again before a read of the return has arrived.
    const reads = controls.hold('launchSurface')
    view.rerender(tree(true))
    await waitFor(() => {
      expect(reads.count).toBeGreaterThan(0)
    }, WAIT)
    const lit = screen
      .queryAllByRole('button', { name: /^Try / })
      .filter((start) => !start.hasAttribute('disabled'))
    expect(lit).toHaveLength(0)
    reads.release()
    await waitForEnabledPalette()
  })

  it('says_the_holder_and_offers_the_terminal_act_whatever_the_editors_state_where_this_device_may_type', async () => {
    const { port, controls } = fakeHost()
    // One reading says that the editor is not at a prompt and that another connection holds the input.
    controls.launchScenario('not_at_prompt')
    const both: HostPort = {
      ...port,
      launchSurface: async (params, opening) => {
        const read = await port.launchSurface(params, opening)
        return read.state === 'served' ? { ...read, surface: { ...read.surface, input: 'held_elsewhere' } } : read
      }
    }
    openShellSession(both, controls)
    const group = await screen.findByRole('group', { name: 'Terminal shortcuts' }, WAIT)
    await screen.findByText(HOLDER, {}, WAIT)
    // The holder is what the person can do something about: its words stand, the editor's own words do not, and the
    // act that shows the terminal is offered with them.
    expect(screen.queryByText(UNVERIFIED_WORDS.not_at_prompt)).toBeNull()
    for (const start of within(group).getAllByRole('button')) expect(start).toBeDisabled()
    expect(screen.getByRole('button', { name: 'Terminal' })).toBeEnabled()
  })

  it('lights_no_start_after_an_agent_ends_before_that_visits_own_read_arrives_and_then_follows_it', async () => {
    const { port, controls } = fakeHost()
    const listed = port.sessionAgents.bind(port)
    let ended = false
    // The host's list of the session's agents once the agent that was started has ended: its history stays.
    const wrapped: HostPort = {
      ...port,
      sessionAgents: async (sessionId, opening) => {
        const found = await listed(sessionId, opening)
        if (!ended) return found
        const instances = found.instances.instances.map((each) => ({ ...each, ended_at: each.started_at }))
        return { ...found, instances: { ...found.instances, instances } }
      }
    }
    const sessionId = openShellSession(wrapped, controls)
    // The first visit's read said that nobody holds the input, and its starts are lit.
    await waitForEnabledPalette()
    // An agent starts in the session: the palette goes while the agent is bound.
    controls.records.restartAgent(sessionId)
    act(() => {
      controls.setConnected(true)
    })
    await waitFor(() => {
      expect(screen.queryByTestId('palette')).toBeNull()
    }, WAIT)
    // The agent ends while the computer takes the input, and the next read of the palette is held on its way.
    const reads = controls.hold('launchSurface')
    controls.computerHoldsInput(true)
    ended = true
    act(() => {
      controls.setConnected(true)
    })
    await waitFor(() => {
      expect(reads.count).toBeGreaterThan(0)
    }, WAIT)
    await quiet(300)
    // The old reading says free; none of it is drawn before the read of this visit has arrived.
    const lit = screen
      .queryAllByRole('button', { name: /^Try / })
      .filter((start) => !start.hasAttribute('disabled'))
    expect(lit).toHaveLength(0)
    reads.release()
    // The visit's own read says that another holds the input: the starts follow it, dimmed, with the holder named.
    await screen.findByText(HOLDER, {}, WAIT)
    const group = screen.getByRole('group', { name: 'Terminal shortcuts' })
    for (const start of within(group).getAllByRole('button')) expect(start).toBeDisabled()
    expect(takes(controls)).toBe(0)
    expect(controls.launches).toHaveLength(0)
  })

  it('leaves_the_focus_where_the_person_put_it_while_the_start_waited_for_control', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    controls.holdTerminalControl()
    openShellSession(port, controls)
    await pressFirstStart(person)
    await waitFor(() => {
      expect(takes(controls)).toBe(1)
    }, WAIT)
    // The person moves the focus off the Terminal tab while the take is not answered; the launch does not take it back.
    const chat = screen.getByRole('tab', { name: 'Chat' })
    act(() => {
      chat.focus()
    })
    act(() => {
      controls.terminalViews[0]?.grantControl()
    })
    await waitFor(() => {
      expect(controls.launches).toHaveLength(1)
    }, WAIT)
    await screen.findByRole('switch', { ...SWITCH, checked: true }, WAIT)
    expect(document.activeElement).toBe(chat)
  })

  it('opens_no_read_of_the_palette_in_its_first_300_ms_while_the_terminal_views_close_is_held_and_draws_no_holder', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    controls.holdTerminalControl()
    controls.namesViewAsHolder(true)
    const { held, palette, release } = withHeldClose(port)
    openShellSession(held, controls)
    await waitForEnabledPalette()
    await person.click(screen.getByRole('tab', { name: 'Terminal' }))
    await waitFor(() => {
      expect(controls.terminalViews).toHaveLength(1)
    }, WAIT)
    // The view holds the input when the person returns to the conversation, so a read made now would name it as the holder.
    await holdInput(person, controls)
    await quiet()
    const before = palette.reads
    await person.click(screen.getByRole('tab', { name: 'Chat' }))
    await waitFor(() => {
      expect(paneShown()).toBe('semantic')
    }, WAIT)
    // The view's link may still hold the input: no read of the new visit starts, and no holder is drawn.
    await quiet(300)
    expect(palette.reads).toBe(before)
    expect(screen.queryByText(HOLDER)).toBeNull()
    expect(screen.queryByRole('group', { name: 'Terminal shortcuts' })).toBeNull()
    release()
    await litPalette()
    expect(palette.reads).toBeGreaterThan(before)
    expect(screen.queryByText(HOLDER)).toBeNull()
  })

  it('reads_the_palette_once_a_close_that_failed_has_settled', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    const { held, palette, release } = withHeldClose(port, true)
    openShellSession(held, controls)
    await waitForEnabledPalette()
    await person.click(screen.getByRole('tab', { name: 'Terminal' }))
    await waitFor(() => {
      expect(controls.terminalViews).toHaveLength(1)
    }, WAIT)
    await quiet()
    const before = palette.reads
    await person.click(screen.getByRole('tab', { name: 'Chat' }))
    await waitFor(() => {
      expect(paneShown()).toBe('semantic')
    }, WAIT)
    // The close fails: the failure does not hold the read back, and the screen says nothing of it.
    release()
    await litPalette()
    expect(palette.reads).toBeGreaterThan(before)
  })

  it('reads_the_palette_at_its_next_time_where_the_terminal_views_close_never_settles', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    const { held, palette, release } = withHeldClose(port)
    openShellSession(held, controls)
    await waitForEnabledPalette()
    await person.click(screen.getByRole('tab', { name: 'Terminal' }))
    await waitFor(() => {
      expect(controls.terminalViews).toHaveLength(1)
    }, WAIT)
    await quiet()
    const before = palette.reads
    await person.click(screen.getByRole('tab', { name: 'Chat' }))
    await waitFor(() => {
      expect(paneShown()).toBe('semantic')
    }, WAIT)
    // The close is not released: it holds the read back, and no longer than one cadence of the palette's reading.
    expect(palette.reads).toBe(before)
    await waitFor(
      () => {
        expect(palette.reads).toBeGreaterThan(before)
      },
      { timeout: LAUNCH_SURFACE_CADENCE_MS + 4000 }
    )
    await litPalette()
    expect(screen.queryByText(HOLDER)).toBeNull()
    release()
  })

  it('reads_the_palette_where_no_view_stood_before_the_visit', async () => {
    const { port, controls } = fakeHost()
    const { held, palette } = withHeldClose(port)
    openShellSession(held, controls)
    await litPalette()
    expect(controls.terminalViews).toHaveLength(0)
    expect(palette.reads).toBeGreaterThan(0)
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

  it('sends_a_take_that_carries_its_condition_and_ends_the_start_where_another_device_takes_the_input_before_the_grant', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    controls.holdTerminalControl()
    openShellSession(port, controls)
    await pressFirstStart(person)
    await waitFor(() => {
      expect(takes(controls)).toBe(1)
    }, WAIT)
    const view = controls.terminalViews[0]
    if (view === undefined) throw new Error('No terminal view opened.')
    // The take that the start made says that it goes only where the lease was read free, and is not answered yet.
    expect(view.inputs).toEqual([expect.objectContaining({ kind: 'take', only_if_free: true })])
    // Another device takes the input before the grant: the host refuses the epoch that the take quoted.
    act(() => {
      view.anotherHolds(true)
      view.grantControl()
    })
    await waitFor(() => {
      expect(screen.getByTestId('terminal-status')).toHaveTextContent(MOVED_ON)
    }, WAIT)
    await quiet(300)
    expect(controls.launches).toHaveLength(0)
    expect(takes(controls)).toBe(1)
    // The start is spent: the person's own take afterwards makes no launch.
    act(() => {
      view.anotherHolds(false)
    })
    await person.click(screen.getByRole('switch', { ...SWITCH, checked: false }))
    act(() => {
      view.grantControl()
    })
    await screen.findByRole('switch', { ...SWITCH, checked: true }, WAIT)
    await quiet(300)
    expect(controls.launches).toHaveLength(0)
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

/** Lets `ms` of the page's time pass, and what it started run. */
async function pass(ms: number): Promise<void> {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(ms)
  })
}

/** The step of `passUntil`, in ms of the page's time: the surface's wake gap, so a wait of seconds is a few steps. */
const STEP_MS = 250

/** Moves the page's time on in steps of `STEP_MS` until `done`, and fails with `what` where `limit` ms have passed first. */
async function passUntil(what: string, done: () => boolean, limit = 10_000): Promise<void> {
  for (let spent = 0; !done(); spent += STEP_MS) {
    if (spent >= limit) throw new Error(`Not within ${String(limit)} ms of the page's time: ${what}`)
    await pass(STEP_MS)
  }
}

/**
 * A press of a control by its click alone, which ends at once. A `userEvent` click ends with a `setTimeout(0)` of
 * testing-library's own, which a faked clock never fires and this case's clock moves only where the case moves it, so
 * nothing here awaits a library call that stands on a timer.
 */
function press(control: HTMLElement): void {
  fireEvent.click(control)
}

describe('the palette read of a session whose terminal view holds the input, on a clock that the case moves', () => {
  beforeEach(() => {
    vi.useFakeTimers()
  })

  afterEach(() => {
    vi.useRealTimers()
  })

  it('opens_no_read_before_one_cadence_names_the_holder_from_it_on_and_waits_no_second_time_for_a_close_that_then_fails', async () => {
    const { port, controls } = fakeHost()
    controls.holdTerminalControl()
    controls.namesViewAsHolder(true)
    const { held, palette, release } = withHeldClose(port, true)
    openShellSession(held, controls)
    // The assertions below read by role and name; the waits read the page's own nodes, which costs a few ms of real time.
    const group = () => screen.queryByRole('group', { name: 'Terminal shortcuts' })
    const startOne = () => document.querySelector<HTMLButtonElement>('.m-palette [role="group"] button')
    const take = () => document.querySelector<HTMLButtonElement>('button[role="switch"]')
    await passUntil('the palette stands with its starts lit', () => startOne()?.disabled === false)
    await pass(SETTLE_MS + 100)
    press(screen.getByRole('tab', { name: 'Terminal' }))
    await passUntil('the terminal view is open', () => controls.terminalViews.length === 1)
    await passUntil('the switch can be pressed', () => take()?.getAttribute('aria-checked') === 'false' && take()?.disabled === false)
    // The view takes control before the person returns to the conversation.
    press(screen.getByRole('switch', { ...SWITCH, checked: false }))
    await passUntil('the view is asked to take control', () => takes(controls) === 1)
    act(() => {
      controls.terminalViews[0]?.grantControl()
    })
    await passUntil('the view holds the input', () => take()?.getAttribute('aria-checked') === 'true')
    await pass(300)
    const before = palette.reads
    // The close of that view is held, and its link still holds the input: a read of the session's link names the holder.
    press(screen.getByRole('tab', { name: 'Chat' }))
    await pass(0)
    expect(paneShown(), 'the conversation is shown').toBe('semantic')

    // Before the bound, one cadence from the return: no read has started, and no holder or start is drawn.
    await pass(LAUNCH_SURFACE_CADENCE_MS - 1)
    expect(palette.reads, 'reads started before the bound').toBe(before)
    expect(screen.queryByText(HOLDER), 'the holder before the bound').toBeNull()
    expect(group(), 'the starts before the bound').toBeNull()

    // At the bound: the wait ends with the close still held, the read starts, and the holder is named, with every start dimmed.
    await pass(1)
    expect(palette.reads, 'reads started at the bound').toBeGreaterThan(before)
    expect(screen.queryByText(HOLDER), 'the holder at the bound').not.toBeNull()
    for (const start of within(group() ?? document.body).getAllByRole('button')) expect(start).toBeDisabled()

    // The next read comes a cadence after that answer and does not wait for the same close again.
    const atBound = palette.reads
    await pass(LAUNCH_SURFACE_CADENCE_MS)
    expect(palette.reads, 'reads started by the next read').toBeGreaterThan(atBound)
    expect(screen.queryByText(HOLDER), 'the holder at the next read').not.toBeNull()

    // The close fails and leaves the view holding the input: the next read names the holder still.
    release()
    await pass(0)
    const atNext = palette.reads
    await pass(LAUNCH_SURFACE_CADENCE_MS)
    expect(palette.reads, 'reads started after the close failed').toBeGreaterThan(atNext)
    expect(screen.queryByText(HOLDER), 'the holder after the close failed').not.toBeNull()
    for (const start of within(group() ?? document.body).getAllByRole('button')) expect(start).toBeDisabled()
    expect(takes(controls)).toBe(1)
    expect(controls.launches).toHaveLength(0)
  })
})

describe('agent setup eligibility', () => {
  it.each(['pairing', 'guest', 'taken', 'running', 'unserved', 'local', 'owner', 'share'])('checks the opening for %s', async (kind) => {
    const { port, controls } = fakeHost()
    if (kind !== 'local') {
      controls.reachAsPhone({
        rights: kind === 'guest' ? ['session.view', 'terminal.input'] : ['session.view', 'terminal.input', 'host.manage']
      })
    }
    if (kind === 'taken') controls.computerHoldsInput(true)
    if (kind === 'running') controls.launchScenario('not_at_prompt')
    if (kind === 'unserved') controls.launchScenario('not_served')
    controls.offerAgents(2)
    controls.setSetup({
      host_device_id: 'studio', environment_id: 'local', visit: 'one',
      rows: [{ label: 'OpenCode', plugin_id: 'agent', attempt: 'offered', previous_attempt: null, earlier_unknown: false, previous: null, status: 'available', reference: 'offer' }],
      not_found: []
    }, { requests: [], ceremony: 'none', hosts_known: false }, 'refused')
    const session = controls.addWorkingSession()
    if (kind === 'share' || kind === 'owner') {
      controls.standings.answerOpens(session, {
        ...SHARE_STANDING, via: kind, grant_id: kind === 'share' ? SHARE : '',
        actions: ['session.view', 'terminal.input', 'host.manage']
      })
    }
    const opened = vi.spyOn(port, 'openSession')
    render(<AppProvider port={port}><OnSession sessionId={session} /></AppProvider>)
    await screen.findByTestId('palette', {}, WAIT)
    const button = { name: 'Set up OpenCode' }
    const via = kind === 'local' || kind === 'owner' ? 'owner' : kind === 'share' ? 'share' : 'pairing'
    await expect(opened.mock.results[0]?.value).resolves.toMatchObject({ state: 'open', via })
    if (kind === 'pairing') {
      await screen.findByRole('button', button, WAIT)
      expect(controls.setupCalls[0]).toMatch(new RegExp(`^list:${session}:.+`))
      fireEvent.click(screen.getByRole('tab', { name: 'Terminal' }))
      await waitFor(() => { expect(controls.setupCalls).toContain('cancel:one') }, WAIT)
    } else {
      await quiet()
      expect(screen.queryByRole('button', button)).toBeNull()
      expect(screen.queryByRole('button', { name: 'Refresh setup' })).toBeNull()
      expect(screen.queryByRole('group', { name: 'Agent setup' })).toBeNull()
      expect(controls.setupCalls).toEqual([])
    }
    expect(takes(controls)).toBe(0)
    expect(controls.launches).toEqual([])
  })
})

it('keeps the setup sheet when a palette read fails and closes it when another device takes input', async () => {
  const { port, controls } = fakeHost()
  controls.reachAsPhone({ rights: ['session.view', 'terminal.input', 'host.manage'] })
  controls.offerAgents(0)
  controls.setSetup({
    host_device_id: 'studio', environment_id: 'local', visit: 'one',
    rows: [{ label: 'OpenCode', plugin_id: 'agent', attempt: 'offered', previous_attempt: null, earlier_unknown: false, previous: null, status: 'available', reference: 'offer' }],
    not_found: []
  }, {
    hosts_known: false,
    ceremony: 'face_id',
    requests: [{
      reference: 'review', host_name: 'Studio', title: 'Check OpenCode', detail: null, value: null,
      facts: [{ label: 'Release', value: '1.2', code: true }], notice: 'Access requested',
      placement: null, statement: null, reading: null, checkable: true, expires_at_ms: Date.now() + 60_000
    }]
  }, 'completed')
  const session = controls.addShellSession()
  const read = vi.spyOn(port, 'launchSurface')
  render(<AppProvider port={port}><OnSession sessionId={session} /></AppProvider>)
  const offer = await screen.findByRole('button', { name: 'Set up OpenCode' }, WAIT)
  await quiet(SETTLE_MS + 100)
  fireEvent.click(offer)
  const heading = await screen.findByRole('heading', { name: 'Review setup on Studio' }, WAIT)
  read.mockRejectedValueOnce(new Error('Connection interrupted'))
  await waitFor(() => { expect(screen.getByTestId('palette')).toHaveAttribute('data-state', 'reason') }, WAIT)
  expect(heading).toHaveFocus()
  expect(controls.setupCalls).toEqual([expect.stringMatching(/^list:/), 'ask:offer'])
  controls.computerHoldsInput(true)
  await screen.findByText('Setup review closed. The session changed.', {}, WAIT)
  expect(controls.setupCalls.at(-1)).toBe('cancel:one')
  expect(controls.reviewed).toEqual([])
  expect(controls.launches).toEqual([])
}, 25_000)

describe('delayed shortcut events', () => {
  it('retires a shortcut when Chat replaces its terminal between an old loss and recovery', async () => {
    const { port, controls } = fakeHost()
    const person = userEvent.setup()
    const id = controls.addShellSession()
    const read = vi.spyOn(port, 'launchSurface')
    const draw = (connected: boolean) => (
      <AppProvider port={port}><OnSession sessionId={id} connected={connected} /></AppProvider>
    )
    const screenView = render(draw(true))
    await litPalette()
    const publish = controls.holdPublications()
    const before = read.mock.calls.length
    act(() => {
      controls.setConnected(false)
      controls.setConnected(true)
      document.dispatchEvent(new Event('visibilitychange'))
    })
    await waitFor(() => { expect(read.mock.calls.length).toBeGreaterThan(before) }, WAIT)
    const start = firstStart(await litPalette())
    const reads = controls.hold('launchSurface')
    await person.click(start)
    await waitFor(() => {
      expect(controls.terminalViews[0]?.launchReads).toBeGreaterThan(0)
      expect(reads.count).toBeGreaterThan(0)
    }, WAIT)
    const offline = controls.connectionHistory().at(-2)
    if (!offline || offline.connected) throw new Error('Missing host loss')
    act(() => {
      controls.tellConnection(offline)
      screenView.rerender(draw(false))
    })
    expect(port.connectionLatest()?.connected).toBe(false)
    await person.click(screen.getByRole('tab', { name: 'Chat' }))
    await waitFor(() => { expect(controls.terminalViews[0].closed).toBe(true) }, WAIT)
    await person.click(screen.getByRole('tab', { name: 'Terminal' }))
    await waitFor(() => { expect(controls.terminalViews[1]?.launchReads).toBeGreaterThan(0) }, WAIT)
    const second = controls.terminalViews[1]
    const held = second.launchReads
    act(() => {
      publish()
      screenView.rerender(draw(true))
      reads.release()
    })
    await waitFor(() => { expect(second.launchReads).toBeGreaterThan(held) }, WAIT)
    await quiet()
    expect(controls.terminalViews).toHaveLength(2)
    expect(takes(controls)).toBe(0)
    expect(controls.launches).toEqual([])
    await person.click(screen.getByRole('tab', { name: 'Chat' }))
    await pressFirstStart(person)
    await waitFor(() => { expect(controls.launches).toHaveLength(1) }, WAIT)
    expect(takes(controls)).toBe(1)
  }, 25_000)

  for (const loss of ['host', 'session', 'input rights', 'pairing rights'] as const) {
    it.each(['Chat', 'Terminal', 'acquisition', 'live return', ...(loss === 'pairing rights' ? ['focus moved'] : [])])('%s keeps a new press when old ' + loss + ' events arrive', async (source) => {
      const { port, controls } = fakeHost()
      const person = userEvent.setup()
      const events: (() => void)[] = []
      let delay = false
      let send!: () => void
      const gate = new Promise<void>((resolve) => { send = resolve })
      let resume!: () => void
      const live = new Promise<void>((resolve) => { resume = resolve })
      let returning = false
      let pending = false
      let reads = 0
      const cancelled: number[] = []
      const held: HostPort = {
        ...port,
        onStanding: (listener) => port.onStanding((event) => {
          if (delay) events.push(() => listener(event))
          else listener(event)
        }),
        launchSurface: async (...args) => {
          const answer = await port.launchSurface(...args)
          reads += 1
          return answer
        },
        openTerminalView: async (...args) => {
          const view = await port.openTerminalView(...args)
          return {
            ...view,
            move: async (move) => {
              if (source === 'live return' && 'live' in move) {
                returning = true
                await live
              }
              await view.move(move)
            },
            launchSurface: async () => {
              const answer = await view.launchSurface()
              reads += 1
              return answer
            },
            cancelShortcut: (through) => {
              cancelled.push(through)
              return view.cancelShortcut(through)
            },
            launch: async (press) => {
              pending = true
              await gate
              return view.launch(press)
            }
          }
        }
      }
      if (source === 'acquisition') controls.holdTerminalControl()
      const pairing = loss === 'pairing rights'
      if (pairing) controls.reachAsPhone({ rights: ['session.view', 'terminal.input'] })
      const id = controls.addShellSession()
      // Keep the standing unchanged while only the pairing's own host rights change.
      controls.standings.answerOpens(id, pairing ? { ...SHARE_STANDING, via: 'pairing' } : SHARE_STANDING)
      const draw = (connected: boolean) => (
        <AppProvider port={held}><OnSession sessionId={id} grantId={pairing ? null : SHARE} connected={connected} /></AppProvider>
      )
      const screenView = render(draw(true))
      await waitForEnabledPalette()
      if (source === 'Terminal') {
        await person.click(screen.getByRole('tab', { name: 'Terminal' }))
        await person.click(await screen.findByRole('switch', SWITCH, WAIT))
        await screen.findByRole('switch', { ...SWITCH, checked: true }, WAIT)
        await waitForEnabledPalette()
      }
      const publish = controls.holdPublications()
      const before = reads
      delay = true
      act(() => {
        if (loss === 'host') {
          controls.setConnected(false)
          controls.setConnected(true)
        } else if (pairing) {
          controls.setRights(['session.view'])
          controls.setRights(['session.view', 'terminal.input'])
        } else {
          controls.standings.say(id, loss === 'session'
            ? { state: 'reconnecting', reason: 'Offline', capacity: false }
            : { ...SHARE_STANDING, actions: ['session.view'] })
          controls.standings.say(id, SHARE_STANDING)
        }
        document.dispatchEvent(new Event('visibilitychange'))
      })
      await waitFor(() => { expect(reads).toBeGreaterThan(before) }, WAIT)
      await pressFirstStart(person)
      if (source === 'acquisition') await waitFor(() => { expect(takes(controls)).toBe(1) }, WAIT)
      else if (source === 'live return') {
        await waitFor(() => { expect(document.activeElement?.hasAttribute('data-program-keyboard')).toBe(true) }, WAIT)
        expect(returning).toBe(true)
        expect(pending).toBe(false)
      } else await waitFor(() => { expect(pending).toBe(true) }, WAIT)
      const finishReturn = async () => {
        if (source !== 'live return') return
        await act(async () => { resume() })
        await waitFor(() => { expect(pending).toBe(true) }, WAIT)
        expect(controls.terminalViews[0].control.state).toBe('controlling')
      }
      const checkFocus = (source === 'Chat' || source === 'focus moved') && (pairing || loss === 'input rights')
      const fieldFocused = () => document.activeElement?.hasAttribute('data-program-keyboard')
      if (checkFocus) await waitFor(() => { expect(fieldFocused()).toBe(true) }, WAIT)
      const afterLoss = () => {
        if (!checkFocus) return
        expect(document.querySelector('[data-program-keyboard]')).toBeNull()
        if (source === 'focus moved') screen.getByRole('tab', { name: 'Chat' }).focus()
        const fallback = document.activeElement
        screenView.rerender(draw(true))
        expect(document.querySelector('[data-program-keyboard]')).toBeNull()
        expect(document.activeElement).toBe(fallback)
      }
      delay = false
      const hostEvent = loss === 'host' || pairing
      expect(events).toHaveLength(hostEvent ? 0 : 2)
      if (hostEvent) {
        const lossNotice = controls.connectionHistory().at(-2)
        if (!lossNotice || lossNotice.connected !== pairing) throw new Error('Missing host interruption')
        act(() => {
          controls.tellConnection(lossNotice)
          screenView.rerender(draw(lossNotice.connected))
        })
        expect(port.connectionLatest()?.connected).toBe(pairing)
        if (pairing) expect(port.connectionLatest()?.rights).toEqual(['session.view'])
        afterLoss()
        await finishReturn()
        expect(cancelled).toEqual([])
      }
      act(() => {
        publish()
        screenView.rerender(draw(true))
      })
      for (const [index, event] of events.entries()) {
        act(event)
        if (index === 0) afterLoss()
        if (index === 0) await finishReturn()
        expect(cancelled).toEqual([])
        expect(controls.terminalViews[0].inputs).toHaveLength(1)
      }
      if (source === 'acquisition') {
        act(() => { controls.terminalViews[0].grantControl() })
        await waitFor(() => { expect(pending).toBe(true) }, WAIT)
      }
      expect(controls.terminalViews).toHaveLength(1)
      expect(controls.terminalViews[0].closed).toBe(false)
      expect(cancelled).toEqual([])
      if (checkFocus) {
        await waitFor(() => { expect(document.querySelector('[data-program-keyboard]')).not.toBeNull() }, WAIT)
        if (source === 'focus moved') expect(document.activeElement).toBe(screen.getByRole('tab', { name: 'Chat' }))
        else expect(fieldFocused()).toBe(true)
        expect(controls.terminalViews[0].inputs.map((input) => input.kind)).toEqual(['take'])
      }
      await act(async () => { send() })
      await waitFor(() => { expect(controls.launches).toHaveLength(1) }, WAIT)
    }, 25_000)
  }
})

describe('a shortcut waiting for the terminal writer', () => {
  const interruptions = ['none', 'tray', 'release', 'manual release', 'contact loss', 'session loss', 'disconnect', 'pagehide', 'input permission loss'] as const
  for (const interruption of interruptions) {
    it.each(['Chat', 'Terminal'])('%s checks the pending write after ' + interruption, async (source) => {
      const person = userEvent.setup()
      const { port, controls } = fakeHost()
      let writable!: () => void
      const capacity = new Promise<void>((resolve) => { writable = resolve })
      let answerInput!: () => void
      const inputAnswer = new Promise<void>((resolve) => { answerInput = resolve })
      const calls: string[] = []
      const cancellations: number[] = []
      const pressed: LaunchPress[] = []
      const held: HostPort = {
        ...port,
        openTerminalView: async (...args) => {
          const view = await port.openTerminalView(...args)
          return {
            ...view,
            cancelShortcut: (through) => {
              cancellations.push(through)
              return view.cancelShortcut(through)
            },
            launch: async (press) => {
              pressed.push(press)
              calls.push('launch')
              await capacity
              try {
                return await view.launch(press)
              } finally {
                calls.push('answered')
              }
            },
            input: async (input) => {
              calls.push(input.kind)
              if (input.kind === 'text') await inputAnswer
              await view.input(input)
            }
          }
        }
      }
      const shared = interruption === 'session loss' ? controls.addShellSession() : null
      if (shared !== null) {
        controls.standings.answerOpens(shared, SHARE_STANDING)
        render(<AppProvider port={held}><OnSession sessionId={shared} grantId={SHARE} /></AppProvider>)
      } else {
        openShellSession(held, controls)
      }
      if (source === 'Terminal') {
        await waitForEnabledPalette()
        await person.click(screen.getByRole('tab', { name: 'Terminal' }))
        await person.click(await screen.findByRole('switch', SWITCH, WAIT))
        await screen.findByRole('switch', { ...SWITCH, checked: true }, WAIT)
      }
      await pressFirstStart(person)
      await waitFor(() => { expect(calls).toEqual(['take', 'launch']) }, WAIT)
      const view = controls.terminalViews[0]
      const toggle = screen.getByRole('switch', { ...SWITCH, checked: true })
      const press = pressed[0]
      expect(press).toMatchObject({
        expected_take: 1, expected_foreground: 0, expected_contact: expect.any(String) as string, shortcut: expect.any(Number) as number
      })
      if (source === 'Chat') {
        expect(view.inputs[0]).toEqual({
          kind: 'take', number: 1, only_if_free: true, expected_foreground: press.expected_foreground,
          expected_contact: press.expected_contact, shortcut: press.shortcut
        })
      } else {
        expect(view.inputs[0]).toEqual({ kind: 'take', number: 1 })
      }
      expect(controls.launches).toEqual([])
      const shouldLaunch = interruption === 'none' || interruption === 'tray'
      if (interruption === 'tray') {
        await person.click(screen.getByRole('button', { name: 'More keys and options' }))
        const output = screen.getByTestId('tray-output')
        act(() => { output.focus() })
        await person.keyboard('{Escape}')
        expect(screen.queryByTestId('tray-output')).toBeNull()
      } else if (interruption === 'release') {
        await person.click(toggle)
        expect(toggle).not.toBeChecked()
      } else if (interruption === 'manual release') {
        const field = screen.getByLabelText<HTMLTextAreaElement>('Type to the program')
        act(() => {
          for (const data of ['a', 'b']) {
            field.value = '\u200b' + data
            field.dispatchEvent(new InputEvent('input', { bubbles: true, data, inputType: 'insertText' }))
          }
        })
        await waitFor(() => { expect(calls).toEqual(['take', 'launch', 'text']) }, WAIT)
        expect(cancellations).toEqual([press.shortcut])
        await person.click(toggle)
        expect(toggle).not.toBeChecked()
        expect(calls).toEqual(['take', 'launch', 'text'])
      } else if (interruption === 'pagehide') {
        act(() => { window.dispatchEvent(new Event('pagehide')) })
      } else if (interruption === 'input permission loss') {
        const rights = port.connectionLatest()?.rights
        if (!rights?.includes('terminal.input')) throw new Error('Missing input right')
        act(() => {
          controls.setRights(rights.filter((right) => right !== 'terminal.input'))
          controls.setRights(rights)
        })
      } else if (shared !== null) {
        act(() => {
          controls.standings.say(shared, { state: 'reconnecting', reason: 'Offline', capacity: false })
          controls.standings.say(shared, SHARE_STANDING)
        })
      } else if (interruption === 'contact loss') {
        act(() => {
          controls.setContact({ state: 'out_of_contact', since_ms: 1, escalates_at_ms: 60001 })
          controls.setContact(null)
        })
      } else if (interruption === 'disconnect') {
        act(() => {
          controls.setConnected(false)
          controls.setConnected(true)
        })
      }
      expect(cancellations).toEqual(shouldLaunch ? [] : [press.shortcut])
      expect(controls.terminalViews).toHaveLength(1)
      expect(view.closed).toBe(false)
      expect(view.control.state).toBe(interruption === 'release' ? 'watching' : 'controlling')
      await act(async () => { writable() })
      await waitFor(() => { expect(calls).toContain('answered') }, WAIT)
      if (interruption !== 'release') expect(calls).not.toContain('release')
      await act(async () => { answerInput() })
      if (interruption === 'manual release') {
        await waitFor(() => { expect(calls).toEqual(['take', 'launch', 'text', 'answered', 'text', 'release']) }, WAIT)
        expect(view.inputs.slice(1)).toEqual([
          { kind: 'text', take: 1, text: 'a' }, { kind: 'text', take: 1, text: 'b' }, { kind: 'release', number: 2 }
        ])
      } else if (interruption !== 'release') {
        expect(view.control.state).toBe('controlling')
      }
      expect(controls.launches).toHaveLength(shouldLaunch ? 1 : 0)
      expect(controls.submissions).toBe(0)
    }, 15_000)
  }

  it('drops a pending acquisition across contact loss and immediate recovery', async () => {
    const { port, controls } = fakeHost()
    controls.holdTerminalControl()
    openShellSession(port, controls)
    await pressFirstStart(userEvent.setup())
    await waitFor(() => { expect(takes(controls)).toBe(1) }, WAIT)
    const view = controls.terminalViews[0]
    act(() => {
      controls.setContact({ state: 'out_of_contact', since_ms: 1, escalates_at_ms: 60001 })
      controls.setContact(null)
      view.grantControl()
    })
    expect(view.closed).toBe(false)
    expect(view.control.state).toBe('watching')
    expect(controls.launches).toEqual([])
    const person = userEvent.setup()
    await person.click(screen.getByRole('tab', { name: 'Chat' }))
    await pressFirstStart(person)
    await waitFor(() => { expect(takes(controls)).toBe(2) }, WAIT)
    const next = controls.terminalViews[1]
    const oldTake = view.inputs[0]
    const newTake = next.inputs[0]
    if (oldTake.kind !== 'take' || !oldTake.only_if_free || newTake.kind !== 'take' || !newTake.only_if_free) {
      throw new Error('Expected two conditional takes')
    }
    expect(newTake.shortcut).toBeGreaterThan(oldTake.shortcut)
    expect(newTake.expected_contact).not.toBe(oldTake.expected_contact)
    act(() => { next.grantControl() })
    await waitFor(() => { expect(controls.launches).toHaveLength(1) }, WAIT)
    expect(takes(controls)).toBe(2)
  }, 25_000)
})

describe('the terminal visit that owns a shortcut', () => {
  for (const action of ['cancel', 'manual', 'reopen'] as const) {
    it('does not reuse a shortcut after ' + action, async () => {
      const person = userEvent.setup()
      const { port, controls } = fakeHost()
      controls.holdTerminalControl()
      openShellSession(port, controls)
      const button = firstStart(await litPalette())
      const reads = controls.hold('launchSurface')
      await person.click(button)
      await waitFor(() => {
        expect(controls.terminalViews[0]?.launchReads).toBeGreaterThan(0)
        expect(reads.count).toBeGreaterThan(0)
      }, WAIT)
      if (action === 'reopen') {
        act(() => {
          controls.terminalViews[0]?.end('Closed')
          controls.replaceConnection()
        })
        await waitFor(() => {
          expect(controls.terminalViews[1]?.launchReads).toBeGreaterThan(0)
        }, WAIT)
      } else {
        const toggle = screen.getByRole('switch', SWITCH)
        await person.click(toggle)
        await waitFor(() => { expect(toggle.getAttribute('aria-busy')).toBe('true') }, WAIT)
        if (action === 'cancel') {
          await person.click(toggle)
          await waitFor(() => { expect(controls.terminalViews[0]?.inputs[1]?.kind).toBe('release') }, WAIT)
        } else {
          act(() => { controls.terminalViews[0]?.grantControl() })
          await screen.findByRole('switch', { ...SWITCH, checked: true }, WAIT)
        }
      }
      const before = controls.terminalViews.at(-1)?.launchReads ?? 0
      act(() => { reads.release() })
      await waitFor(() => {
        // After a manual grant the first read can still have no fence.
        expect(controls.terminalViews.at(-1)?.launchReads).toBeGreaterThan(before + (action === 'manual' ? 1 : 0))
      }, WAIT)
      await quiet(200)
      expect(takes(controls)).toBe(action === 'reopen' ? 0 : 1)
      expect(controls.launches).toHaveLength(0)
      expect(controls.submissions).toBe(0)
    }, 12_000)
  }

  it('keeps stale shortcuts disabled until a fresh foreground read', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    openShellSession(port, controls)
    const start = firstStart(await litPalette())
    const reads = controls.hold('launchSurface')
    act(() => { controls.pauseShortcut() })
    await quiet()
    expect(start).toBeDisabled()
    expect(start.isConnected).toBe(true)
    fireEvent.click(start)
    expect(controls.terminalViews).toHaveLength(0)
    await waitFor(() => { expect(reads.count).toBeGreaterThan(0) }, WAIT)
    act(() => { reads.release() })
    await pressFirstStart(person)
    await waitFor(() => { expect(controls.launches).toHaveLength(1) }, WAIT)
    expect(takes(controls)).toBe(1)
    expect(controls.shortcutPresses).toEqual([1])
  })

  it('keeps the manual row dimmed until a read from the resumed foreground', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    openShellSession(port, controls)
    await litPalette()
    await person.click(screen.getByRole('tab', { name: 'Terminal' }))
    await person.click(await screen.findByRole('switch', SWITCH, WAIT))
    await screen.findByRole('switch', { ...SWITCH, checked: true }, WAIT)
    const button = firstStart(await litPalette())
    const reads = controls.hold('launchSurface')
    act(() => { controls.pauseShortcut() })
    await waitFor(() => { expect(button).toBeDisabled() }, WAIT)
    await person.click(button)
    expect(controls.shortcutPresses).toEqual([])
    await waitFor(() => { expect(reads.count).toBeGreaterThan(0) }, WAIT)
    act(() => { reads.release() })
    await pressFirstStart(person)
    await waitFor(() => { expect(controls.launches).toHaveLength(1) }, WAIT)
    expect(controls.shortcutPresses).toEqual([1])
    expect(takes(controls)).toBe(1)
  }, 20_000)

  it('quotes the foreground on its first free lease', async () => {
    const { port, controls } = fakeHost()
    openShellSession(port, controls)
    await pressFirstStart(userEvent.setup())
    await waitFor(() => { expect(controls.launches).toHaveLength(1) }, WAIT)
    expect(controls.terminalViews[0]?.inputs).toEqual([
      { kind: 'take', number: 1, only_if_free: true, expected_foreground: 0, shortcut: expect.any(Number) as number, expected_contact: expect.any(String) as string }
    ])
    expect(controls.shortcutPresses).toEqual([0])
  })
})

describe('phone reads and owner confirmation', () => {
  it('reads a shared Chat palette through its opening without pairing access', async () => {
    const { port, controls } = fakeHost()
    controls.reachAsPhone({ rights: [] })
    const session = controls.addShellSession()
    controls.standings.answerOpens(session, SHARE_STANDING)
    render(<AppProvider port={port}><OnSession sessionId={session} grantId={SHARE} /></AppProvider>)
    const first = firstStart(await litPalette())
    const token = controls.standings.opens.find((item) => item.sessionId === session)?.opening
    expect(token).toBeTruthy()
    const reads = controls.standings.carried.filter((item) => item.command === 'launchSurface')
    expect(reads.length).toBeGreaterThan(0)
    expect(reads.every((item) => item.sessionId === session && item.opening === token)).toBe(true)
    await expect(async () => port.launchSurface({ session_id: session })).rejects.toMatchObject({ code: 'PERMISSION_DENIED' })
    await expect(async () => port.launchSurface({ session_id: session }, 'different')).rejects.toMatchObject({ code: 'STALE_SESSION' })
    fireEvent.click(first)
    await waitFor(() => { expect(controls.launches).toHaveLength(1) }, WAIT)
    expect(takes(controls)).toBe(1)
  }, 15_000)

  it('returns a late conditional lease after a native pause', async () => {
    const { port, controls } = fakeHost()
    controls.holdTerminalControl()
    openShellSession(port, controls)
    await pressFirstStart(userEvent.setup())
    await waitFor(() => { expect(takes(controls)).toBe(1) }, WAIT)
    const view = controls.terminalViews[0]
    expect(view.inputs[0]).toMatchObject({ kind: 'take', only_if_free: true, expected_foreground: 0 })
    act(() => {
      controls.pauseShortcut()
      view.grantControl()
    })
    await quiet(300)
    expect(view.control).toMatchObject({ state: 'watching', ended: 'Start cancelled because the app paused.' })
    expect(controls.launches).toEqual([])
    expect(controls.submissions).toBe(0)
  })

  for (const event of ['pause', 'hidden', 'rights', 'input', 'contact', 'out of contact', 'session',
    'pause without terminal input', 'rights without terminal input', 'contact without terminal input'] as const) {
    it('checks pending owner confirmation after ' + event, async () => {
      const { port, controls } = fakeHost()
      const noInput = event.endsWith('without terminal input')
      const rights = noInput
        ? ['session.view', 'host.manage'] as const
        : ['session.view', 'terminal.input', 'host.manage'] as const
      controls.reachAsPhone({ rights })
      controls.offerAgents(noInput ? 0 : 2)
      controls.setSetup({
        host_device_id: 'studio', environment_id: 'local', visit: 'one',
        rows: [{ label: 'OpenCode', plugin_id: 'agent', attempt: 'offered', previous_attempt: null, earlier_unknown: false, previous: null, status: 'available', reference: 'offer' }],
        not_found: []
      }, {
        hosts_known: false,
        ceremony: 'face_id',
        requests: [{
          reference: 'review', host_name: 'Studio', title: 'Check OpenCode', detail: null, value: null,
          facts: [{ label: 'Release', value: '1.2', code: true }], notice: 'Access requested',
          placement: null, statement: null, reading: null, checkable: true, expires_at_ms: Date.now() + 60_000
        }]
      }, 'completed')
      const session = controls.addShellSession()
      let finish!: () => void
      const review = vi.spyOn(port, 'ownerConfirmationReview').mockImplementationOnce(
        () => new Promise((resolve) => { finish = () => resolve('confirmed') })
      )
      render(<AppProvider port={port}><OnSession sessionId={session} /></AppProvider>)
      const offer = await screen.findByRole('button', { name: 'Set up OpenCode' }, WAIT)
      await quiet(SETTLE_MS + 100)
      fireEvent.click(offer)
      const confirm = await screen.findByRole('button', { name: 'Confirm with Face ID' }, WAIT)
      await quiet(SETTLE_MS + 100)
      fireEvent.click(confirm)
      await waitFor(() => { expect(review).toHaveBeenCalledExactlyOnceWith('review') }, WAIT)
      const reads = controls.hold('launchSurface')
      await act(async () => {
        if (event.startsWith('pause')) controls.pauseShortcut()
        if (event === 'hidden') {
          const state = vi.spyOn(document, 'visibilityState', 'get')
          try {
            state.mockReturnValue('hidden')
            document.dispatchEvent(new Event('visibilitychange'))
            state.mockReturnValue('visible')
            document.dispatchEvent(new Event('visibilitychange'))
          } finally {
            state.mockRestore()
          }
        }
        if (event === 'out of contact') {
          controls.pauseShortcut()
          controls.setContact({ state: 'out_of_contact', since_ms: 1, escalates_at_ms: 60001 })
          controls.setContact(null)
        }
        if (event.startsWith('contact')) {
          controls.setConnected(false)
          controls.setConnected(true)
        }
        if (event.startsWith('rights') || event === 'input') {
          const lost = event === 'input' ? 'terminal.input' : 'host.manage'
          controls.setRights(rights.filter((right) => right !== lost))
          controls.setRights(rights)
        }
        if (event === 'session') controls.standings.say(session, { state: 'superseded' })
        finish()
        await Promise.resolve()
      })
      await quiet()
      const cancellations = controls.setupCalls.slice(controls.setupCalls.indexOf('ask:offer')).filter((word) => word === 'cancel:one')
      expect(cancellations).toEqual(event.startsWith('pause') ? [] : ['cancel:one'])
      const sent = controls.setupCalls.filter((word) => word === 'finish:offer')
      expect(sent).toEqual(event.startsWith('pause') ? ['finish:offer'] : [])
      expect(controls.launches).toEqual([])
      expect(takes(controls)).toBe(0)
      act(() => { reads.release() })
      await quiet()
      expect(review).toHaveBeenCalledTimes(1)
      expect(controls.setupCalls.filter((word) => word === 'finish:offer')).toEqual(sent)
    }, 15_000)
  }
})
