/**
 * An agent start that is pressed in the conversation and made in the terminal.
 *
 * The host takes a launch only from the link that holds the terminal's input, which lives only while the
 * terminal view shows. A press arms one offer and shows the terminal. The take of control waits for the
 * view's own read and is made only where that read says that nobody holds the input; where it says that
 * another holds it, the start ends with no take and no launch, in the holder's words. The take itself is
 * conditional: the view reads the lease again and quotes its epoch, so a holder that comes in after the read
 * makes the host refuse the take, and the start ends with no launch. The same launch is made
 * on the view's link when that link's read says the row is live and still offers the same agent with the
 * same complete command: one launch for one press, within ten seconds.
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { act, renderHook } from '@testing-library/react'

import recorded from '../../../../fixtures/shell-launch/answers.json'
import { fakeHost, type FakeTerminalView } from '../../src/host/fake'
import type { LaunchSurfaceReading, PhoneShortcut, TerminalControl, TerminalView } from '../../src/host/port'
import { SURFACE_WORDS, UNVERIFIED_WORDS, type LaunchOffer } from '../../src/model/launch'
import { unmadeWords } from '../../src/mobile/session/palette-rules'
import { ARMED_LIFE_MS, useAgentStart, type AgentStartInput } from '../../src/mobile/session/useAgentStart'
import { newShortcut, type LaunchChipsState } from '../../src/mobile/session/useLaunchChips'
import nativeInput from '../../src-tauri/src/terminal/input.rs?raw'

const OFFERS = (recorded.verified_held_here as unknown as { offers: LaunchOffer[] }).offers
const FIRST = OFFERS[0]
const SECOND = OFFERS[1]

const quote = (expected_foreground: number) => ({
  shortcut: expect.any(Number) as number, expected_foreground, expected_contact: '00000000-0000-4000-8000-000000000001'
})

const WATCHING: TerminalControl = { number: 1, state: 'watching', ended: null }
const TAKING: TerminalControl = { number: 2, state: 'taking', ended: null }
const CONTROLLING: TerminalControl = { number: 2, state: 'controlling', ended: null }

/** A reading the host recorded. */
function reading(name: keyof typeof recorded): LaunchSurfaceReading {
  return { state: 'served', foreground: 0, contact: '00000000-0000-4000-8000-000000000001', surface: structuredClone(recorded[name]) } as unknown as LaunchSurfaceReading
}

/**
 * What the row says on the terminal view's link: live where `live`, with the reading it was decided from.
 * A reading of none is the terminal view's own read of a surface that nobody holds, unless a case asks for
 * no read at all (`unread`): the take waits for a read, and most cases are about what comes after it.
 */
function chipsOf(
  start: LaunchChipsState['start'],
  live: boolean,
  read: LaunchSurfaceReading | null,
  offers: readonly LaunchOffer[] = OFFERS,
  readOne = true
): LaunchChipsState {
  return {
    drawing: live
      ? { kind: 'row', offers, shell: 'zsh', promptGeneration: '1', bufferRevision: '1' }
      : { kind: 'absent', because: 'prompt' },
    place: null,
    lit: live,
    reading: read ?? (readOne ? reading('free_no_fence') : null),
    flying: false,
    start
  } as unknown as LaunchChipsState
}

/** The screen's side of the controller: its calls are the spies, and a case changes what the screen shows. */
function screen(given: Partial<AgentStartInput> = {}) {
  const calls = {
    takeControl: vi.fn<(attempt: PhoneShortcut) => void>(),
    cancelShortcut: vi.fn(),
    showTerminal: vi.fn(),
    say: vi.fn(),
    start: vi.fn((): boolean => true)
  }
  const visit = Symbol()
  let current: AgentStartInput = {
    session: 'session-a',
    opening: 'opening-a',
    openingKey: 'view-a',
    currentVisit: () => visit,
    pane: 'semantic',
    over: false,
    viewEnded: false,
    control: null,
    canControl: true,
    connected: true,
    unreadHost: null,
    inputsSubmitted: 0,
    paletteReading: reading('free_no_fence'),
    cancelShortcut: calls.cancelShortcut,
    claim: newShortcut,
    olderLoss: () => false,
    chips: chipsOf(calls.start, false, null),
    takeControl: calls.takeControl,
    showTerminal: calls.showTerminal,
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
    expect(view.calls.takeControl).toHaveBeenCalledWith(quote(0))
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
    expect(view.calls.start).toHaveBeenCalledWith(FIRST, quote(0))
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
    expect(view.calls.start).toHaveBeenCalledWith(FIRST, quote(0))
  })

  it('starts_the_offer_that_was_pressed_and_not_another', () => {
    const view = screen()
    view.press(SECOND)
    view.set({ pane: 'terminal', control: CONTROLLING })
    view.row(true)
    expect(view.calls.start).toHaveBeenCalledWith(SECOND, quote(0))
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

describe('the shell prompt that owns an armed press', () => {
  function verified(generation = '1', revision = '1', free = false, cwd = '1'): LaunchSurfaceReading {
    const read = reading('verified_held_here')
    if (read.state !== 'served' || read.surface.editor.state !== 'verified') throw new Error('missing prompt')
    return {
      ...read,
      surface: {
        ...read.surface,
        input: free ? 'free' : 'held_here',
        editor: { ...read.surface.editor, prompt_generation: generation, buffer_revision: revision, cwd_revision: cwd }
      }
    }
  }

  it.each(['generation', 'revision', 'directory'])('cancels on a different %s after the take', (part) => {
    const view = screen({ paletteReading: verified('1', '1', true) })
    view.press()
    view.set({ pane: 'terminal', control: WATCHING })
    expect(view.calls.takeControl).toHaveBeenCalledTimes(1)
    view.set({ control: TAKING })
    view.row(false, reading('free_no_fence'))
    expect(view.hook.result.current.armed).toBe(FIRST.plugin_id)
    const generation = part === 'generation' ? '2' : '1'
    const revision = part === 'revision' ? '2' : '1'
    const chips = chipsOf(view.calls.start, true, verified(generation, revision, false, part === 'directory' ? '2' : '1'))
    if (chips.drawing.kind !== 'row') throw new Error('missing row')
    view.set({
      control: CONTROLLING,
      chips: { ...chips, drawing: { ...chips.drawing, promptGeneration: generation, bufferRevision: revision } }
    })
    expect(view.calls.say).toHaveBeenCalledTimes(1)
    expect(view.calls.say).toHaveBeenCalledWith(
      'Prompt changed.', 'danger', undefined, `Start cancelled. ${UNVERIFIED_WORDS.changed_since_fence}`
    )
    expect(view.calls.start).not.toHaveBeenCalled()
    expect(view.hook.result.current.armed).toBeNull()
    view.row(true)
    expect(view.calls.start).not.toHaveBeenCalled()
  })

  it('cancels before a take on a different verified prompt', () => {
    const view = screen({ paletteReading: verified('1', '1', true) })
    view.press()
    view.set({ pane: 'terminal', control: WATCHING, chips: chipsOf(view.calls.start, false, verified('2', '1', true)) })
    expect(view.calls.takeControl).not.toHaveBeenCalled()
    expect(view.hook.result.current.armed).toBeNull()
  })

  it('keeps the first verified prompt from the terminal while taking control', () => {
    const view = screen()
    view.press()
    view.set({ pane: 'terminal', control: WATCHING, chips: chipsOf(view.calls.start, false, verified('2', '1', true)) })
    expect(view.calls.takeControl).toHaveBeenCalledTimes(1)
    view.set({ control: TAKING })
    view.row(false, reading('free_no_fence'))
    view.set({ control: CONTROLLING, chips: chipsOf(view.calls.start, true, verified()) })
    expect(view.calls.start).not.toHaveBeenCalled()
    expect(view.hook.result.current.armed).toBeNull()
  })

  it('a departure cancels before the next prompt or deadline', () => {
    const view = screen()
    view.press()
    view.set({ pane: 'terminal', control: WATCHING })
    view.set({ control: TAKING })
    view.row(false, reading('not_at_prompt'))
    expect(view.hook.result.current.armed).toBeNull()
    view.set({ control: CONTROLLING, chips: chipsOf(view.calls.start, true, verified()) })
    expect(view.calls.start).not.toHaveBeenCalled()
    expect(view.calls.takeControl).toHaveBeenCalledTimes(1)
  })

  it('keeps an unchanged prompt through the missing fence after the take', () => {
    const view = screen({ paletteReading: verified('1', '1', true) })
    view.press()
    view.set({ pane: 'terminal', control: WATCHING })
    view.set({ control: TAKING })
    view.row(false, reading('free_no_fence'))
    view.set({ control: CONTROLLING, chips: chipsOf(view.calls.start, true, verified()) })
    expect(view.calls.start).toHaveBeenCalledTimes(1)
    expect(view.hook.result.current.armed).toBeNull()
  })
})

describe('a Chat shortcut interrupted before submission', () => {
  for (const stage of ['taking', 'controlling'] as const) {
    for (const interruption of ['hidden', 'pagehide', 'pause', 'rights', 'connection'] as const) {
      it(`disarms on ${interruption} while ${stage} even if restored at once`, () => {
        const view = screen()
        view.press()
        view.set({ pane: 'terminal', control: WATCHING })
        view.set({ control: stage === 'taking' ? TAKING : CONTROLLING })
        expect(view.calls.takeControl).toHaveBeenCalledTimes(1)
        expect(view.hook.result.current.armed).toBe(FIRST.plugin_id)
        if (interruption === 'rights') {
          view.set({ canControl: false })
          view.set({ canControl: true })
        } else if (interruption === 'connection') {
          view.set({ connected: false })
          view.set({ connected: true })
        } else if (interruption === 'hidden') {
          const visibility = vi.spyOn(document, 'visibilityState', 'get')
          try {
            act(() => {
              visibility.mockReturnValue('hidden')
              document.dispatchEvent(new Event('visibilitychange'))
              visibility.mockReturnValue('visible')
              document.dispatchEvent(new Event('visibilitychange'))
            })
          } finally {
            visibility.mockRestore()
          }
        } else {
          act(() => {
            window.dispatchEvent(new Event(interruption))
            window.dispatchEvent(new Event('pageshow'))
          })
        }
        view.set({ control: CONTROLLING, chips: chipsOf(view.calls.start, true, reading('verified_held_here')) })
        expect(view.calls.start).not.toHaveBeenCalled()
        expect(view.hook.result.current.armed).toBeNull()
        act(() => { vi.advanceTimersByTime(ARMED_LIFE_MS) })
        expect(view.calls.takeControl).toHaveBeenCalledTimes(1)
        expect(view.calls.start).not.toHaveBeenCalled()
      })
    }
  }

  it.each(['tab', 'replacement', 'end'])('checks the terminal visit before waiting on an old loss: %s', (cause) => {
    const view = screen({ olderLoss: () => true })
    expect(view.press()).toBe(true)
    view.set({ pane: 'terminal', connected: false, canControl: false })
    expect(view.hook.result.current.armed).toBe(FIRST.plugin_id)
    if (cause === 'tab') view.set({ pane: 'semantic' })
    else if (cause === 'replacement') view.set({ currentVisit: () => Symbol() })
    else view.set({ viewEnded: true })
    expect(view.hook.result.current.armed).toBeNull()
    view.set({ pane: 'terminal', connected: true, canControl: true, control: WATCHING })
    expect(view.calls.takeControl).not.toHaveBeenCalled()
    expect(view.calls.start).not.toHaveBeenCalled()
  })

  it('replacing the terminal while taking cannot move a shortcut to its new view', () => {
    const view = screen()
    view.press()
    view.set({ pane: 'terminal', control: WATCHING })
    view.set({ control: TAKING })
    view.set({ openingKey: 'view-b', control: CONTROLLING, chips: chipsOf(view.calls.start, true, reading('verified_held_here')) })
    expect(view.hook.result.current.armed).toBeNull()
    expect(view.calls.start).not.toHaveBeenCalled()
    expect(view.calls.takeControl).toHaveBeenCalledTimes(1)
  })

  it('retires an abandoned take and hands a higher attempt to the next launch', () => {
    const view = screen()
    view.press()
    view.set({ pane: 'terminal', control: WATCHING })
    const first = view.calls.takeControl.mock.calls[0][0]
    view.set({ control: TAKING, chips: chipsOf(view.calls.start, false, reading('not_at_prompt')) })
    expect(view.calls.cancelShortcut).toHaveBeenCalledExactlyOnceWith({ only: first.shortcut })
    view.set({ pane: 'semantic', control: null, chips: chipsOf(view.calls.start, false, null) })
    expect(view.press()).toBe(true)
    view.set({ pane: 'terminal', control: WATCHING })
    const second = view.calls.takeControl.mock.calls[1][0]
    expect(second.shortcut).toBeGreaterThan(first.shortcut)
    view.set({ control: CONTROLLING, chips: chipsOf(view.calls.start, true, reading('verified_held_here')) })
    expect(view.calls.start).toHaveBeenCalledExactlyOnceWith(FIRST, second)
    expect(view.calls.cancelShortcut).toHaveBeenCalledTimes(1)
    expect(view.hook.result.current.armed).toBeNull()
    act(() => { view.hook.result.current.interrupt() })
    expect(view.calls.cancelShortcut).toHaveBeenCalledTimes(2)
  })

  it('requires the original contact before taking control and before launch', () => {
    const offered = reading('free_no_fence')
    const ready = reading('verified_held_here')
    if (offered.state !== 'served' || ready.state !== 'served') throw new Error('Missing offer')
    const contact = '00000000-0000-4000-8000-000000000002'
    const missing = screen({ paletteReading: { ...offered, contact: undefined } })
    expect(missing.press()).toBe(false)
    const before = screen()
    before.press()
    before.set({ pane: 'terminal', control: WATCHING, chips: chipsOf(before.calls.start, false, { ...offered, contact }) })
    expect(before.calls.takeControl).not.toHaveBeenCalled()
    const after = screen()
    after.press()
    after.set({ pane: 'terminal', control: WATCHING })
    expect(after.calls.takeControl).toHaveBeenCalledTimes(1)
    after.set({ control: CONTROLLING, chips: chipsOf(after.calls.start, true, { ...ready, contact }) })
    expect(after.calls.start).not.toHaveBeenCalled()
    expect(after.hook.result.current.armed).toBeNull()
  })

  it('a delayed native pause cannot cancel a later press', () => {
    const read = reading('free_no_fence')
    if (read.state !== 'served') throw new Error('missing palette')
    const view = screen({ paletteReading: { ...read, foreground: 7 } })
    expect(view.press()).toBe(true)
    act(() => view.hook.result.current.interrupt(8))
    expect(view.hook.result.current.armed).toBeNull()
    expect(view.press()).toBe(false)
    view.set({ paletteReading: { ...read, foreground: 8 } })
    expect(view.press()).toBe(true)
    view.set({ pane: 'terminal', control: WATCHING, chips: chipsOf(view.calls.start, false, { ...read, foreground: 8 }) })
    act(() => {
      view.hook.result.current.interrupt(8)
      view.hook.result.current.interrupt(7)
    })
    const ready = reading('verified_held_here')
    if (ready.state !== 'served') throw new Error('missing terminal')
    view.set({ control: CONTROLLING, chips: chipsOf(view.calls.start, true, { ...ready, foreground: 8 }) })
    expect(view.calls.takeControl).toHaveBeenCalledTimes(1)
    expect(view.calls.start).toHaveBeenCalledTimes(1)
    expect(view.calls.start).toHaveBeenCalledWith(FIRST, quote(8))
    expect(view.calls.takeControl).toHaveBeenCalledWith(quote(8))
  })

  it('takes no input if the app pauses before the terminal is ready', () => {
    const view = screen()
    view.press()
    act(() => { document.dispatchEvent(new Event('pause')) })
    view.set({ pane: 'terminal', control: WATCHING })
    view.set({ control: CONTROLLING, chips: chipsOf(view.calls.start, true, reading('verified_held_here')) })
    expect(view.calls.takeControl).not.toHaveBeenCalled()
    expect(view.calls.start).not.toHaveBeenCalled()
  })

  it('allows ordinary focus to move while taking control', () => {
    const view = screen()
    view.press()
    view.set({ pane: 'terminal', control: WATCHING })
    view.set({ control: TAKING })
    act(() => {
      window.dispatchEvent(new Event('blur'))
      window.dispatchEvent(new Event('focus'))
    })
    view.set({ control: CONTROLLING, chips: chipsOf(view.calls.start, true, reading('verified_held_here')) })
    expect(view.calls.start).toHaveBeenCalledTimes(1)
    expect(view.calls.takeControl).toHaveBeenCalledTimes(1)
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
    expect(view.calls.say).toHaveBeenCalledWith(
      'Terminal busy.', 'danger', undefined, `Start cancelled. ${UNVERIFIED_WORDS.not_at_prompt}`
    )
    expect(view.calls.start).not.toHaveBeenCalled()
    expect(view.hook.result.current.armed).toBeNull()
    // The row goes live later: the press is spent and nothing is launched.
    view.set({ control: CONTROLLING })
    view.row(true)
    expect(view.calls.start).not.toHaveBeenCalled()
  })

  it('reports the unread answer when a start cannot proceed', () => {
    const view = screen()
    view.press()
    const unreadHost = 'Studio needs a KalaReach update.'
    view.set({ pane: 'terminal', control: TAKING, connected: false, unreadHost })
    act(() => {
      vi.advanceTimersByTime(ARMED_LIFE_MS)
    })
    expect(view.calls.say).toHaveBeenCalledWith(unreadHost, 'danger')
    expect(view.calls.say).not.toHaveBeenCalledWith(SURFACE_WORDS.notInContact, 'danger')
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
    expect(unmadeWords(reading('not_at_prompt'), true, true, false)).toBe(UNVERIFIED_WORDS.not_at_prompt)
  })

  it('says_nothing_at_the_deadline_where_this_starts_own_take_is_pending', () => {
    const view = screen()
    view.press()
    // The view's read says that nobody holds the input: the start takes control, and the take is not answered.
    view.set({ pane: 'terminal', control: WATCHING })
    expect(view.calls.takeControl).toHaveBeenCalledTimes(1)
    view.set({ control: TAKING })
    act(() => {
      vi.advanceTimersByTime(ARMED_LIFE_MS)
    })
    expect(view.calls.say).not.toHaveBeenCalled()
    expect(view.calls.start).not.toHaveBeenCalled()
    expect(view.hook.result.current.armed).toBeNull()
  })

  it('says_nothing_at_the_deadline_where_control_is_already_held_and_the_row_has_not_come', () => {
    const view = screen()
    view.press()
    view.set({ pane: 'terminal', control: CONTROLLING })
    act(() => {
      vi.advanceTimersByTime(ARMED_LIFE_MS)
    })
    expect(view.calls.say).not.toHaveBeenCalled()
    expect(view.calls.start).not.toHaveBeenCalled()
    expect(view.hook.result.current.armed).toBeNull()
  })

  it('says_the_reason_at_the_next_drawing_where_the_deadline_passed_and_the_timer_has_not_run', () => {
    const view = screen()
    view.press()
    // The clock moves and no timer fires: only a drawing can find the deadline passed.
    vi.setSystemTime(Date.now() + ARMED_LIFE_MS)
    view.set({
      pane: 'terminal',
      control: TAKING,
      chips: chipsOf(view.calls.start, false, reading('not_at_prompt'))
    })
    expect(view.calls.say).toHaveBeenCalledTimes(1)
    expect(view.calls.say).toHaveBeenCalledWith(
      'Terminal busy.', 'danger', undefined, `Start cancelled. ${UNVERIFIED_WORDS.not_at_prompt}`
    )
    expect(view.hook.result.current.armed).toBeNull()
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

  it('says_nothing_where_the_offer_is_gone_from_the_row_and_the_drawing_has_no_reason_of_its_own', () => {
    const view = screen()
    view.press(FIRST)
    view.set({ pane: 'terminal', control: CONTROLLING })
    view.set({ chips: chipsOf(view.calls.start, true, reading('verified_held_here'), [SECOND]) })
    expect(view.calls.start).not.toHaveBeenCalled()
    expect(view.calls.say).not.toHaveBeenCalled()
    expect(view.hook.result.current.armed).toBeNull()
  })

  it('says_the_prompt_has_not_been_checked_where_no_reading_stands_and_nothing_for_a_live_reading', () => {
    expect(unmadeWords(null, true, true, false)).toBe(UNVERIFIED_WORDS.no_fence)
    expect(unmadeWords(reading('verified_held_here'), true, true, false)).toBeNull()
  })

  it('stays_armed_where_the_rows_start_makes_no_launch_and_makes_it_after', () => {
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

  it('ends_with_no_words_and_makes_no_launch_where_a_launch_of_the_row_is_pending', () => {
    const view = screen()
    view.press()
    view.set({ pane: 'terminal', control: CONTROLLING })
    // The person's own launch, made from the row, is in flight: the armed start is spent by it.
    view.set({ chips: { ...chipsOf(view.calls.start, false, reading('verified_held_here')), flying: true } })
    expect(view.hook.result.current.armed).toBeNull()
    expect(view.calls.say).not.toHaveBeenCalled()
    // A second valid row before the deadline launches nothing more.
    view.row(true)
    act(() => {
      vi.advanceTimersByTime(ARMED_LIFE_MS)
    })
    expect(view.calls.start).not.toHaveBeenCalled()
    expect(view.calls.say).not.toHaveBeenCalled()
  })
})

describe('a start never crosses a change of session or opening', () => {
  /** A start pressed under the first session and opening, shown in the terminal, with the view's read still held. */
  function heldRead() {
    const view = screen()
    view.press()
    view.set({ pane: 'terminal', control: WATCHING, chips: chipsOf(view.calls.start, false, null, OFFERS, false) })
    expect(view.hook.result.current.armed).toBe(FIRST.plugin_id)
    expect(view.calls.takeControl).not.toHaveBeenCalled()
    return view
  }

  /** The held read answers that nobody holds the input, and control is then held and the row lit. */
  function readThenHeld(view: ReturnType<typeof screen>) {
    view.row(false, reading('free_no_fence'))
    view.set({ control: CONTROLLING })
    view.row(true)
  }

  it('is_spent_with_no_take_and_no_launch_where_the_opening_is_replaced_while_the_terminals_read_is_held', () => {
    const view = heldRead()
    view.set({ opening: 'opening-b' })
    expect(view.hook.result.current.armed).toBeNull()
    readThenHeld(view)
    expect(view.calls.takeControl).not.toHaveBeenCalled()
    expect(view.calls.start).not.toHaveBeenCalled()
    expect(view.calls.say).not.toHaveBeenCalled()
  })

  it('is_spent_with_no_take_and_no_launch_where_the_session_is_replaced_while_the_terminals_read_is_held', () => {
    const view = heldRead()
    view.set({ session: 'session-b' })
    expect(view.hook.result.current.armed).toBeNull()
    readThenHeld(view)
    expect(view.calls.takeControl).not.toHaveBeenCalled()
    expect(view.calls.start).not.toHaveBeenCalled()
    expect(view.calls.say).not.toHaveBeenCalled()
  })

  it('is_spent_where_the_opening_is_replaced_at_the_drawing_in_which_the_read_answers_free', () => {
    const view = heldRead()
    view.set({ opening: null, chips: chipsOf(view.calls.start, false, reading('free_no_fence')) })
    expect(view.calls.takeControl).not.toHaveBeenCalled()
    expect(view.hook.result.current.armed).toBeNull()
  })

  it('is_spent_where_the_opening_is_replaced_after_the_take_and_makes_no_launch', () => {
    const view = screen()
    view.press()
    view.set({ pane: 'terminal', control: WATCHING })
    expect(view.calls.takeControl).toHaveBeenCalledTimes(1)
    view.set({ control: TAKING })
    view.set({ opening: 'opening-b' })
    expect(view.hook.result.current.armed).toBeNull()
    view.set({ control: CONTROLLING })
    view.row(true)
    expect(view.calls.start).not.toHaveBeenCalled()
  })
})

describe('the take waits for the terminal view’s own read', () => {
  it('takes_nothing_before_the_view_has_read_the_surface', () => {
    const view = screen()
    view.press()
    view.set({ pane: 'terminal', control: WATCHING, chips: chipsOf(view.calls.start, false, null, OFFERS, false) })
    expect(view.calls.takeControl).not.toHaveBeenCalled()
    view.row(false, reading('free_no_fence'))
    expect(view.calls.takeControl).toHaveBeenCalledTimes(1)
  })

  it('ends_the_start_with_no_take_and_no_launch_where_the_read_says_another_holds_the_input', () => {
    const view = screen()
    view.press()
    view.set({
      pane: 'terminal',
      control: WATCHING,
      chips: chipsOf(view.calls.start, false, reading('verified_held_elsewhere'))
    })
    expect(view.calls.takeControl).not.toHaveBeenCalled()
    expect(view.calls.start).not.toHaveBeenCalled()
    expect(view.hook.result.current.armed).toBeNull()
    expect(view.calls.say).toHaveBeenCalledTimes(1)
    expect(view.calls.say).toHaveBeenCalledWith(SURFACE_WORDS.heldElsewhere, 'danger')
  })

  it('says_the_holder_whatever_the_editor_state_is', () => {
    expect(unmadeWords(reading('launch_in_progress'), true, true, false)).toBe(SURFACE_WORDS.heldElsewhere)
  })

  it('waits_with_no_take_and_no_words_where_the_read_says_the_input_is_held_here_and_control_is_watching', () => {
    const view = screen()
    view.press()
    view.set({
      pane: 'terminal',
      control: WATCHING,
      chips: chipsOf(view.calls.start, false, reading('verified_held_here'))
    })
    expect(view.calls.takeControl).not.toHaveBeenCalled()
    expect(view.calls.say).not.toHaveBeenCalled()
    expect(view.hook.result.current.armed).toBe(FIRST.plugin_id)
  })

  it('ends_the_start_where_the_read_says_the_surface_is_not_served', () => {
    const view = screen()
    view.press()
    view.set({
      pane: 'terminal',
      control: WATCHING,
      chips: chipsOf(view.calls.start, false, { state: 'not_served' })
    })
    expect(view.calls.takeControl).not.toHaveBeenCalled()
    expect(view.calls.say).toHaveBeenCalledWith(SURFACE_WORDS.notServed, 'danger')
    expect(view.hook.result.current.armed).toBeNull()
  })
})

/** What the view says of a take that the host refused because the epoch it quoted had moved on. */
const REFUSED_ON_THE_EPOCH = 'This view cannot take control: the input lease has moved on'

describe('the take is only where the lease was read free', () => {
  it('asks_the_view_for_a_take_that_is_made_only_where_its_own_read_shows_no_holder', () => {
    const view = screen()
    view.press()
    view.set({ pane: 'terminal', control: WATCHING })
    expect(view.calls.takeControl).toHaveBeenCalledTimes(1)
    expect(view.calls.takeControl).toHaveBeenLastCalledWith(quote(0))
  })

  it('ends_the_start_with_no_launch_and_no_second_take_where_the_view_reports_the_take_refused_on_its_condition', () => {
    const view = screen()
    view.press()
    view.set({ pane: 'terminal', control: WATCHING })
    view.set({ control: TAKING })
    // A holder came in after the view's read: the host refused the quoted epoch, and the view says why.
    view.set({ control: { number: 2, state: 'watching', ended: REFUSED_ON_THE_EPOCH } })
    expect(view.hook.result.current.armed).toBeNull()
    // The row may light afterwards: nothing of this start is made.
    view.row(true)
    view.set({ control: { number: 2, state: 'watching', ended: REFUSED_ON_THE_EPOCH } })
    expect(view.calls.start).not.toHaveBeenCalled()
    expect(view.calls.takeControl).toHaveBeenCalledTimes(1)
    // The view's own words stand: the start says no sentence of its own.
    expect(view.calls.say).not.toHaveBeenCalled()
  })
})

describe('the stand-in host honours the condition of a take', () => {
  const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

  /** A raw terminal view of the stand-in host whose take waits for the test to answer it. */
  async function opened(): Promise<{ handle: TerminalView; host: FakeTerminalView }> {
    const { port, controls } = fakeHost()
    controls.holdTerminalControl()
    const handle = await port.openTerminalView(SESSION, { columns: 80, rows: 8 }, () => {}, undefined, null)
    const host = controls.terminalViews[0]
    if (host === undefined) throw new Error('the stand-in host opened no view')
    return { handle, host }
  }

  it('takes_where_no_holder_is_in_its_read_and_the_host_grants_the_epoch_it_quoted', async () => {
    const { handle, host } = await opened()
    await handle.input({ kind: 'take', number: 1, only_if_free: true, expected_foreground: 0, shortcut: 1, expected_contact: '00000000-0000-4000-8000-000000000001' })
    expect(host.control.state).toBe('taking')
    host.grantControl()
    expect(host.control).toEqual({ number: 1, state: 'controlling', ended: null })
  })

  it('sends_no_acquire_where_a_holder_is_in_its_read', async () => {
    const { handle, host } = await opened()
    host.anotherHolds(true)
    await handle.input({ kind: 'take', number: 1, only_if_free: true, expected_foreground: 0, shortcut: 1, expected_contact: '00000000-0000-4000-8000-000000000001' })
    // The read shows the holder: the person gets the holder's words, which the palette says for that state.
    expect(host.control).toEqual({ number: 1, state: 'watching', ended: SURFACE_WORDS.heldElsewhere })
    // Nothing was asked of the host: a grant has nothing to answer.
    host.grantControl()
    expect(host.control.state).toBe('watching')
  })

  it('says_in_the_native_take_the_words_that_the_palette_says_for_a_holder', () => {
    // The native side's words for a read that shows a holder are a constant of its source file, and the page's words are
    // the palette's: the two are one text, so a change of either cannot pass unseen.
    expect(nativeInput).toContain(`const HELD_ELSEWHERE: &str = ${JSON.stringify(SURFACE_WORDS.heldElsewhere)};`)
  })

  it('refuses_the_take_at_the_host_where_a_holder_came_in_between_the_read_and_the_take', async () => {
    const { handle, host } = await opened()
    await handle.input({ kind: 'take', number: 1, only_if_free: true, expected_foreground: 0, shortcut: 1, expected_contact: '00000000-0000-4000-8000-000000000001' })
    expect(host.control.state).toBe('taking')
    host.anotherHolds(true)
    host.grantControl()
    // The host refuses the quoted epoch: the words for a lease that moved on, and not the holder's.
    expect(host.control).toEqual({ number: 1, state: 'watching', ended: REFUSED_ON_THE_EPOCH })
  })

  it('takes_the_input_from_a_holder_where_the_take_names_no_condition', async () => {
    const { handle, host } = await opened()
    host.anotherHolds(true)
    await handle.input({ kind: 'take', number: 1 })
    host.grantControl()
    expect(host.control).toEqual({ number: 1, state: 'controlling', ended: null })
    expect(host.inputs).toEqual([{ kind: 'take', number: 1 }])
  })
})

describe('the launch is the pressed offer, whole', () => {
  it('makes_no_launch_where_the_row_offers_the_same_agent_with_another_command', () => {
    const view = screen()
    view.press(FIRST)
    view.set({ pane: 'terminal', control: CONTROLLING })
    const changed = { ...FIRST, command: { arguments: ['another'] } } as unknown as LaunchOffer
    view.set({ chips: chipsOf(view.calls.start, true, reading('verified_held_here'), [changed, SECOND]) })
    expect(view.calls.start).not.toHaveBeenCalled()
    expect(view.hook.result.current.armed).toBeNull()
    // The row has no reason of its own for it: nothing is said, since the starts that stand say what is offered.
    expect(view.calls.say).not.toHaveBeenCalled()
  })
})

describe('a press while a launch of the screen is pending', () => {
  it('arms_nothing_and_shows_nothing', () => {
    const view = screen({ chips: { ...chipsOf(vi.fn(() => true), false, null), flying: true } })
    expect(view.press()).toBe(false)
    expect(view.hook.result.current.armed).toBeNull()
    expect(view.calls.showTerminal).not.toHaveBeenCalled()
  })
})

describe('after the launch', () => {
  it('tells_the_screen_once_so_that_the_focus_goes_to_the_programs_keyboard', () => {
    const launched = vi.fn()
    const view = screen({ onLaunched: launched })
    view.press()
    view.set({ pane: 'terminal', control: CONTROLLING })
    expect(launched).not.toHaveBeenCalled()
    view.row(true)
    expect(launched).toHaveBeenCalledTimes(1)
    view.row(true)
    expect(launched).toHaveBeenCalledTimes(1)
  })
})
