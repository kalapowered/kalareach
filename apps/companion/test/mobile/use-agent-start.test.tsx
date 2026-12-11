/**
 * An agent start that is pressed in the conversation and made in the terminal.
 *
 * The host takes a launch only from the link that holds the terminal's input, which lives only while the
 * terminal view shows. A press arms one offer, shows the terminal, takes control where the phone may and does
 * not have it, and makes the same launch on the view's link when that link's read says the row is live: one
 * launch for one press, within ten seconds. The mark of a session this phone started is spent at the first
 * press and not at the opening.
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { act, renderHook } from '@testing-library/react'

import recorded from '../../../../fixtures/shell-launch/answers.json'
import type { LaunchSurfaceReading, TerminalControl } from '../../src/host/port'
import { SURFACE_WORDS, UNVERIFIED_WORDS, type LaunchOffer } from '../../src/model/launch'
import { unmadeWords } from '../../src/mobile/session/palette-rules'
import { ARMED_LIFE_MS, useAgentStart, type AgentStartInput } from '../../src/mobile/session/useAgentStart'
import type { LaunchChipsState } from '../../src/mobile/session/useLaunchChips'

const OFFERS = (recorded.verified_held_here as unknown as { offers: LaunchOffer[] }).offers
const FIRST = OFFERS[0]
const SECOND = OFFERS[1]

const WATCHING: TerminalControl = { number: 1, state: 'watching', ended: null }
const TAKING: TerminalControl = { number: 2, state: 'taking', ended: null }
const CONTROLLING: TerminalControl = { number: 2, state: 'controlling', ended: null }

/** A reading the host recorded. */
function reading(name: keyof typeof recorded): LaunchSurfaceReading {
  return { state: 'served', surface: structuredClone(recorded[name]) } as unknown as LaunchSurfaceReading
}

/** What the row says on the terminal view's link: live where `live`, with the reading it was decided from. */
function chipsOf(
  start: LaunchChipsState['start'],
  live: boolean,
  read: LaunchSurfaceReading | null,
  offers: readonly LaunchOffer[] = OFFERS
): LaunchChipsState {
  return {
    drawing: live
      ? { kind: 'row', offers, shell: 'zsh', promptGeneration: '1', bufferRevision: '1' }
      : { kind: 'absent', because: 'prompt' },
    place: null,
    lit: live,
    reading: read,
    started: false,
    start
  } as unknown as LaunchChipsState
}

/** The screen's side of the controller: its calls are the spies, and a case changes what the screen shows. */
function screen(given: Partial<AgentStartInput> = {}) {
  const calls = {
    takeControl: vi.fn(),
    showTerminal: vi.fn(),
    say: vi.fn(),
    spent: vi.fn(),
    start: vi.fn((): boolean => true)
  }
  let current: AgentStartInput = {
    pane: 'semantic',
    over: false,
    viewEnded: false,
    control: null,
    canControl: true,
    connected: true,
    inputsSubmitted: 0,
    chips: chipsOf(calls.start, false, null),
    takeControl: calls.takeControl,
    showTerminal: calls.showTerminal,
    startedHere: false,
    onStartSpent: calls.spent,
    say: calls.say,
    ...given
  }
  const hook = renderHook((props: AgentStartInput) => useAgentStart(props), { initialProps: current })
  return {
    calls,
    hook,
    /** Draws the screen again with something changed. */
    set: (next: Partial<AgentStartInput>) => {
      current = { ...current, ...next }
      hook.rerender(current)
    },
    /** The row live on the view's link, or not. */
    row: (live: boolean, read: LaunchSurfaceReading | null = null) => {
      current = { ...current, chips: chipsOf(calls.start, live, read) }
      hook.rerender(current)
    },
    press: (offer: LaunchOffer = FIRST): boolean => {
      let armed = false
      act(() => {
        armed = hook.result.current.press(offer)
      })
      return armed
    }
  }
}

beforeEach(() => {
  vi.useFakeTimers()
})

afterEach(() => {
  vi.useRealTimers()
})

describe('a press of a start in the conversation', () => {
  it('arms_that_one_offer_and_shows_the_terminal_and_makes_no_launch_by_itself', () => {
    const view = screen()
    expect(view.press()).toBe(true)
    expect(view.hook.result.current.armed).toBe(FIRST.plugin_id)
    expect(view.calls.showTerminal).toHaveBeenCalledTimes(1)
    expect(view.calls.takeControl).not.toHaveBeenCalled()
    expect(view.calls.start).not.toHaveBeenCalled()
  })

  it('takes_control_once_where_the_view_is_ready_and_nobody_holds_it_here', () => {
    const view = screen()
    view.press()
    view.set({ pane: 'terminal', control: WATCHING })
    expect(view.calls.takeControl).toHaveBeenCalledTimes(1)
    view.set({ control: TAKING })
    view.set({ control: TAKING })
    expect(view.calls.takeControl).toHaveBeenCalledTimes(1)
    expect(view.calls.start).not.toHaveBeenCalled()
  })

  it('takes_no_control_before_the_terminal_shows_or_its_view_is_ready', () => {
    const view = screen()
    view.press()
    view.set({ control: WATCHING })
    expect(view.calls.takeControl).not.toHaveBeenCalled()
    view.set({ pane: 'terminal', control: null })
    expect(view.calls.takeControl).not.toHaveBeenCalled()
  })

  it('makes_one_launch_on_the_views_link_when_the_row_is_live_and_control_is_held', () => {
    const view = screen()
    view.press()
    view.set({ pane: 'terminal', control: WATCHING })
    view.set({ control: CONTROLLING })
    expect(view.calls.start).not.toHaveBeenCalled()
    view.row(true)
    expect(view.calls.start).toHaveBeenCalledTimes(1)
    expect(view.calls.start).toHaveBeenCalledWith(FIRST)
    expect(view.hook.result.current.armed).toBeNull()
    view.set({ inputsSubmitted: 0 })
    view.row(true)
    expect(view.calls.start).toHaveBeenCalledTimes(1)
  })

  it('makes_no_launch_while_control_is_not_held_even_where_the_row_reads_live', () => {
    const view = screen()
    view.press()
    view.set({ pane: 'terminal', control: WATCHING })
    view.set({ control: TAKING })
    view.row(true)
    expect(view.calls.start).not.toHaveBeenCalled()
  })

  it('makes_no_second_launch_for_a_second_press_while_one_is_armed', () => {
    const view = screen()
    expect(view.press(FIRST)).toBe(true)
    expect(view.press(SECOND)).toBe(false)
    expect(view.calls.showTerminal).toHaveBeenCalledTimes(1)
    view.set({ pane: 'terminal', control: CONTROLLING })
    view.row(true)
    expect(view.calls.start).toHaveBeenCalledTimes(1)
    expect(view.calls.start).toHaveBeenCalledWith(FIRST)
  })

  it('starts_the_offer_that_was_pressed_and_not_another', () => {
    const view = screen()
    view.press(SECOND)
    view.set({ pane: 'terminal', control: CONTROLLING })
    view.row(true)
    expect(view.calls.start).toHaveBeenCalledWith(SECOND)
  })

  it('goes_on_where_control_is_already_held_here', () => {
    const view = screen()
    view.press()
    view.set({ pane: 'terminal', control: CONTROLLING })
    expect(view.calls.takeControl).not.toHaveBeenCalled()
    view.row(true)
    expect(view.calls.start).toHaveBeenCalledTimes(1)
  })
})

describe('a start that cannot be made', () => {
  it('makes_no_launch_after_ten_seconds_and_says_the_surfaces_reason_once', () => {
    const view = screen()
    view.press()
    view.set({ pane: 'terminal', control: TAKING })
    view.row(false, reading('not_at_prompt'))
    act(() => {
      vi.advanceTimersByTime(ARMED_LIFE_MS)
    })
    expect(view.calls.say).toHaveBeenCalledTimes(1)
    expect(view.calls.say).toHaveBeenCalledWith(UNVERIFIED_WORDS.not_at_prompt, 'danger')
    expect(view.calls.start).not.toHaveBeenCalled()
    expect(view.hook.result.current.armed).toBeNull()
    // The row goes live later: the press is spent and nothing is launched.
    view.set({ control: CONTROLLING })
    view.row(true)
    expect(view.calls.start).not.toHaveBeenCalled()
  })

  it('says_the_hosts_loss_of_contact_where_the_host_is_out_of_contact', () => {
    const view = screen()
    view.press()
    view.set({ pane: 'terminal', control: TAKING, connected: false })
    act(() => {
      vi.advanceTimersByTime(ARMED_LIFE_MS)
    })
    expect(view.calls.say).toHaveBeenCalledWith(SURFACE_WORDS.notInContact, 'danger')
  })

  it('says_what_unmade_words_say_for_the_newest_reading', () => {
    expect(unmadeWords(reading('not_at_prompt'), true, true)).toBe(UNVERIFIED_WORDS.not_at_prompt)
  })

  it('is_spent_where_the_person_goes_back_to_the_conversation', () => {
    const view = screen()
    view.press()
    view.set({ pane: 'terminal', control: WATCHING })
    view.set({ pane: 'semantic' })
    expect(view.hook.result.current.armed).toBeNull()
    view.set({ pane: 'terminal', control: CONTROLLING })
    view.row(true)
    expect(view.calls.start).not.toHaveBeenCalled()
  })

  it('is_spent_where_the_view_or_the_opening_ends', () => {
    const ended = screen()
    ended.press()
    ended.set({ pane: 'terminal', control: WATCHING })
    ended.set({ viewEnded: true })
    expect(ended.hook.result.current.armed).toBeNull()
    const over = screen()
    over.press()
    over.set({ pane: 'terminal', control: WATCHING })
    over.set({ over: true })
    expect(over.hook.result.current.armed).toBeNull()
  })

  it('is_spent_where_control_was_asked_for_and_is_not_held', () => {
    const view = screen()
    view.press()
    view.set({ pane: 'terminal', control: WATCHING })
    view.set({ control: TAKING })
    view.set({ control: { number: 2, state: 'watching', ended: 'Another device took control.' } })
    expect(view.hook.result.current.armed).toBeNull()
    view.row(true)
    expect(view.calls.start).not.toHaveBeenCalled()
  })

  it('is_spent_where_the_person_types_to_the_program_first', () => {
    const view = screen()
    view.press()
    view.set({ pane: 'terminal', control: CONTROLLING, inputsSubmitted: 0 })
    view.set({ inputsSubmitted: 1 })
    expect(view.hook.result.current.armed).toBeNull()
    view.row(true)
    expect(view.calls.start).not.toHaveBeenCalled()
  })

  it('takes_no_control_where_the_device_may_not_type', () => {
    const view = screen({ canControl: false })
    view.press()
    view.set({ pane: 'terminal', control: WATCHING })
    expect(view.calls.takeControl).not.toHaveBeenCalled()
    expect(view.hook.result.current.armed).toBeNull()
  })

  it('says_the_reason_where_the_offer_is_gone_from_the_row', () => {
    const view = screen()
    view.press(FIRST)
    view.set({ pane: 'terminal', control: CONTROLLING })
    view.set({ chips: chipsOf(view.calls.start, true, reading('verified_held_here'), [SECOND]) })
    expect(view.calls.start).not.toHaveBeenCalled()
    expect(view.calls.say).toHaveBeenCalledTimes(1)
    expect(view.hook.result.current.armed).toBeNull()
  })

  it('stays_armed_where_the_view_has_a_launch_in_flight_and_makes_it_after', () => {
    const view = screen()
    let free = false
    view.calls.start.mockImplementation(() => free)
    view.press()
    view.set({ pane: 'terminal', control: CONTROLLING })
    view.row(true)
    expect(view.hook.result.current.armed).toBe(FIRST.plugin_id)
    free = true
    view.row(true)
    expect(view.calls.start).toHaveBeenCalledTimes(2)
    expect(view.hook.result.current.armed).toBeNull()
  })
})

describe('the mark of a session that this phone started', () => {
  it('is_not_spent_by_opening_on_the_conversation', () => {
    const view = screen({ startedHere: true })
    expect(view.hook.result.current.marked).toBe(true)
    view.set({ pane: 'semantic' })
    expect(view.calls.spent).not.toHaveBeenCalled()
    expect(view.hook.result.current.marked).toBe(true)
  })

  it('is_spent_once_at_the_first_press', () => {
    const view = screen({ startedHere: true })
    view.press(FIRST)
    expect(view.calls.spent).toHaveBeenCalledTimes(1)
    expect(view.hook.result.current.marked).toBe(false)
    view.set({ pane: 'terminal', control: CONTROLLING })
    view.row(true)
    expect(view.calls.spent).toHaveBeenCalledTimes(1)
  })

  it('is_not_told_where_the_session_carried_none', () => {
    const view = screen({ startedHere: false })
    view.press()
    expect(view.calls.spent).not.toHaveBeenCalled()
  })

  it('runs_out_ten_seconds_after_the_first_drawing_with_no_press', () => {
    const view = screen({ startedHere: true })
    act(() => {
      vi.advanceTimersByTime(ARMED_LIFE_MS)
    })
    expect(view.calls.spent).toHaveBeenCalledTimes(1)
    expect(view.hook.result.current.marked).toBe(false)
  })

  it('is_spent_where_the_screen_goes', async () => {
    const view = screen({ startedHere: true })
    view.hook.unmount()
    await Promise.resolve()
    expect(view.calls.spent).toHaveBeenCalledTimes(1)
  })
})
