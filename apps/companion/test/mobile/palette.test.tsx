/**
 * The palette that the conversation of a session draws where no agent runs.
 *
 * Its starts are the row's own controls, with the row's own words. A press arms one offer and starts
 * nothing here; the press is one act on the control that was aimed at, and a palette that has just come
 * under a finger takes no press for the settle time.
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { cleanup, fireEvent, render, screen } from '@testing-library/react'

import recorded from '../../../../fixtures/shell-launch/answers.json'
import { SURFACE_WORDS, UNVERIFIED_WORDS, type LaunchOffer } from '../../src/model/launch'
import { chipName } from '../../src/mobile/session/launch-chips'
import { Palette } from '../../src/mobile/session/Palette'
import type { PaletteState } from '../../src/mobile/session/palette-rules'
import { SETTLE_MS } from '../../src/mobile/session/settle'

const OFFERS = (recorded.verified_held_here as unknown as { offers: LaunchOffer[] }).offers.slice(0, 2)
const FIRST = OFFERS[0]
const SECOND = OFFERS[1]

/** The clock that a press is dated on, in milliseconds. */
let clock = 0
const settle = (): void => {
  clock += SETTLE_MS + 1
}

beforeEach(() => {
  clock = 10_000
  vi.spyOn(performance, 'now').mockImplementation(() => clock)
})

afterEach(() => {
  cleanup()
  vi.restoreAllMocks()
})

/** An activation with no pointer, as an assistive tool makes it: it begins and ends at the click. */
function activate(target: Element): void {
  const event = new MouseEvent('click', { bubbles: true, cancelable: true, detail: 0 })
  Object.defineProperty(event, 'timeStamp', { value: clock })
  fireEvent(target, event)
}

/** The starts of the two offers, lit or not, with the words that say why where they are not. */
function starts(lit: boolean, words: string | null = null, missing: readonly string[] = []): PaletteState {
  return { kind: 'starts', offers: OFFERS, missing, lit, words, act: false, prompt: { generation: '7', revision: '3' } }
}

const STARTS = starts(true)

/** A finger at the origin of a page with no layout, which stands on every control. */
const FINGER = { pointerId: 1, isPrimary: true, pointerType: 'touch', clientX: 0, clientY: 0 } as const

/** An event of `type` dated on the case's clock, as the press's begin is read from the event's own stamp. */
function dated(type: string, init: PointerEventInit = {}): Event {
  const event = type.startsWith('pointer')
    ? new PointerEvent(type, { bubbles: true, cancelable: true, ...FINGER, ...init })
    : new MouseEvent(type, { bubbles: true, cancelable: true, ...init })
  Object.defineProperty(event, 'timeStamp', { value: clock })
  return event
}

/** Draws the palette with the screen's calls as spies. */
function draw(state: PaletteState, armed: string | null = null, flying = false) {
  const onStart = vi.fn()
  const onTerminal = vi.fn()
  const tree = (next: PaletteState, busy: string | null, pending: boolean) => (
    <Palette state={next} armed={busy} flying={pending} target={44} onStart={onStart} onTerminal={onTerminal} />
  )
  const view = render(tree(state, armed, flying))
  return {
    onStart,
    onTerminal,
    redraw: (next: PaletteState, busy: string | null = null, pending = false) => {
      view.rerender(tree(next, busy, pending))
    }
  }
}

describe('the palette of starts', () => {
  it('draws_one_start_for_each_offer_with_the_rows_own_words', () => {
    draw(STARTS)
    const group = screen.getByRole('group', { name: 'Terminal shortcuts' })
    expect(group).toBeTruthy()
    const heading = screen.getByText('Run in Terminal')
    for (const offer of [FIRST, SECOND]) {
      const control = screen.getByRole('button', { name: `Try ${offer.label}` })
      expect(control.getAttribute('aria-describedby')).toBe(heading.id)
    }
  })

  it('arms_the_offer_that_was_pressed_once', () => {
    const view = draw(STARTS)
    settle()
    activate(screen.getByRole('button', { name: chipName(SECOND) }))
    expect(view.onStart).toHaveBeenCalledTimes(1)
    expect(view.onStart).toHaveBeenCalledWith(SECOND)
  })

  it('takes_no_press_that_begins_within_the_settle_time_after_it_stood', () => {
    const view = draw(STARTS)
    activate(screen.getByRole('button', { name: chipName(FIRST) }))
    expect(view.onStart).not.toHaveBeenCalled()
  })

  it('takes_no_press_on_a_start_that_is_not_lit', () => {
    const view = draw(starts(false, 'This device can look but not start.'))
    settle()
    const control = screen.getByRole('button', { name: chipName(FIRST) })
    expect((control as HTMLButtonElement).disabled).toBe(true)
    activate(control)
    expect(view.onStart).not.toHaveBeenCalled()
    expect(screen.getByTestId('palette-reason').textContent).toBe('This device can look but not start.')
  })

  it('takes_no_press_while_an_offer_is_armed', () => {
    const view = draw(STARTS, FIRST.plugin_id)
    settle()
    const first = screen.getByRole('button', { name: chipName(FIRST) })
    expect((first as HTMLButtonElement).disabled).toBe(true)
    activate(first)
    activate(screen.getByRole('button', { name: chipName(SECOND) }))
    expect(view.onStart).not.toHaveBeenCalled()
  })

  it('takes_no_press_while_a_launch_of_the_screen_is_pending_and_dims_the_starts_like_the_row', () => {
    const view = draw(STARTS, null, true)
    settle()
    const first = screen.getByRole('button', { name: chipName(FIRST) })
    expect((first as HTMLButtonElement).disabled).toBe(true)
    activate(first)
    expect(view.onStart).not.toHaveBeenCalled()
    // The flight ends and the starts are lit again; a press that comes after the settle time is taken.
    view.redraw(STARTS, null, false)
    settle()
    activate(screen.getByRole('button', { name: chipName(FIRST) }))
    expect(view.onStart).toHaveBeenCalledTimes(1)
  })

  it.each(['touch', 'pen', 'mouse'])('keeps release and cancellation separate for %s', (pointerType) => {
    const view = draw(STARTS)
    settle()
    const start = screen.getByRole('button', { name: chipName(FIRST) })
    const send = (kind: string, clientX = 0) => fireEvent(start, dated(kind, { pointerType, clientX }))
    send('pointerdown')
    send('pointermove', 80)
    send('pointerup', 80)
    fireEvent(start, dated('click', { detail: 1 }))
    send('pointerdown')
    send('pointercancel')
    send('pointerup')
    expect(view.onStart).not.toHaveBeenCalled()
    send('pointerdown')
    expect(view.onStart).not.toHaveBeenCalled()
    send('pointerup')
    fireEvent(start, dated('click', { detail: 1 }))
    expect(view.onStart).toHaveBeenCalledExactlyOnceWith(FIRST)
  })

  it('commits_nothing_for_a_pointer_press_that_began_live_and_met_a_dimmed_interval_before_its_release', () => {
    const view = draw(STARTS)
    settle()
    const first = screen.getByRole('button', { name: chipName(FIRST) })
    fireEvent(first, dated('pointerdown'))
    // The starts are dimmed for a moment and lit again under the same finger.
    view.redraw(starts(false, SURFACE_WORDS.heldElsewhere))
    view.redraw(STARTS)
    const again = screen.getByRole('button', { name: chipName(FIRST) })
    fireEvent(again, dated('pointerup'))
    fireEvent(again, dated('click', { detail: 1 }))
    expect(view.onStart).not.toHaveBeenCalled()
  })

  it('commits_nothing_for_a_press_that_meets_another_prompt_at_its_release', () => {
    const view = draw(STARTS)
    settle()
    fireEvent(screen.getByRole('button', { name: chipName(FIRST) }), dated('pointerdown'))
    view.redraw({ ...(STARTS as Extract<PaletteState, { kind: 'starts' }>), prompt: { generation: '8', revision: '3' } })
    const again = screen.getByRole('button', { name: chipName(FIRST) })
    fireEvent(again, dated('pointerup'))
    fireEvent(again, dated('click', { detail: 1 }))
    expect(view.onStart).not.toHaveBeenCalled()
  })

  it('links_the_reason_to_the_dimmed_starts_with_aria_describedby', () => {
    draw(starts(false, SURFACE_WORDS.heldElsewhere))
    const reason = screen.getByTestId('palette-reason')
    const first = screen.getByRole('button', { name: chipName(FIRST) })
    expect(reason.id).not.toBe('')
    expect(first.getAttribute('aria-describedby')).toBe(reason.id)
    expect(first.hasAttribute('aria-busy')).toBe(false)
  })

  it('says_the_surfaces_words_for_a_launch_in_progress_while_one_is_pending_and_links_each_start_to_them', () => {
    draw(STARTS, null, true)
    const reason = screen.getByTestId('palette-reason')
    expect(reason.textContent).toBe(UNVERIFIED_WORDS.launch_in_progress)
    expect(reason.id).not.toBe('')
    for (const offer of OFFERS) {
      const start = screen.getByRole('button', { name: chipName(offer) })
      expect((start as HTMLButtonElement).disabled).toBe(true)
      expect(start.getAttribute('aria-describedby')).toBe(reason.id)
      expect(start.hasAttribute('aria-busy')).toBe(false)
    }
  })

  it('says_the_words_for_a_launch_in_progress_before_the_reason_of_an_unlit_reading_while_a_launch_is_pending', () => {
    draw(starts(false, SURFACE_WORDS.heldElsewhere), null, true)
    expect(screen.getByTestId('palette-reason').textContent).toBe(UNVERIFIED_WORDS.launch_in_progress)
  })

  it('dims_the_starts_with_no_words_and_no_busy_mark_while_an_offer_is_armed', () => {
    draw(STARTS, FIRST.plugin_id)
    expect(screen.queryByTestId('palette-reason')).toBeNull()
    for (const offer of OFFERS) {
      const start = screen.getByRole('button', { name: chipName(offer) })
      expect((start as HTMLButtonElement).disabled).toBe(true)
      expect(start.hasAttribute('aria-describedby')).toBe(false)
      expect(start.hasAttribute('aria-busy')).toBe(false)
    }
  })

  it('takes_a_press_again_when_the_palette_is_lit_after_being_dimmed_and_has_stood_the_settle_time', () => {
    const view = draw(starts(false, SURFACE_WORDS.heldElsewhere))
    view.redraw(STARTS)
    activate(screen.getByRole('button', { name: chipName(FIRST) }))
    expect(view.onStart).not.toHaveBeenCalled()
    settle()
    activate(screen.getByRole('button', { name: chipName(FIRST) }))
    expect(view.onStart).toHaveBeenCalledTimes(1)
  })
})

describe('the lines that stand for the palette', () => {
  it('says_the_one_line_where_the_host_offers_no_agent_and_draws_no_start', () => {
    draw({ kind: 'no-offer', missing: [] })
    expect(screen.getByText('No terminal shortcuts for this session.')).toBeTruthy()
    expect(screen.queryByRole('group', { name: 'Terminal shortcuts' })).toBeNull()
    expect(screen.queryByTestId('palette-missing')).toBeNull()
  })

  it('names_the_agents_whose_program_was_not_found_under_the_line_where_no_start_is_left', () => {
    draw({ kind: 'no-offer', missing: ['OpenCode'] })
    expect(screen.getByText('No terminal shortcuts for this session.')).toBeTruthy()
    expect(screen.getByTestId('palette-missing').textContent).toBe(
      'Not found: OpenCode. Just installed? Run kr in a terminal.'
    )
  })

  it('names_the_agents_whose_program_was_not_found_under_the_starts_that_remain', () => {
    draw(starts(true, null, ['OpenCode', 'Codex CLI']))
    expect(screen.getByRole('button', { name: chipName(FIRST) })).toBeTruthy()
    expect(screen.getByTestId('palette-missing').textContent).toBe(
      'Not found: OpenCode, Codex CLI. Just installed? Run kr in a terminal.'
    )
  })

  it('says_nothing_of_a_program_where_none_is_missing', () => {
    draw(STARTS)
    expect(screen.queryByTestId('palette-missing')).toBeNull()
  })

  it('says_that_the_agent_shows_in_terminal_with_the_switchs_own_act', () => {
    const view = draw({ kind: 'in-terminal' })
    expect(screen.getByText('This agent shows in Terminal.')).toBeTruthy()
    fireEvent.click(screen.getByRole('button', { name: 'Terminal' }))
    expect(view.onTerminal).toHaveBeenCalledTimes(1)
  })

  it('gives_the_reason_and_the_act_that_shows_the_terminal_where_it_helps', () => {
    const view = draw({ kind: 'reason', words: 'The terminal is not at a prompt: something is running in it.', act: true })
    expect(screen.getByTestId('palette-reason').textContent).toBe(
      'The terminal is not at a prompt: something is running in it.'
    )
    fireEvent.click(screen.getByRole('button', { name: 'Terminal' }))
    expect(view.onTerminal).toHaveBeenCalledTimes(1)
  })

  it('gives_the_reason_with_no_act_where_the_terminal_does_not_help', () => {
    draw({ kind: 'reason', words: 'This share does not include the live screen.', act: false })
    expect(screen.getByTestId('palette-reason').textContent).toBe('This share does not include the live screen.')
    expect(screen.queryByRole('button', { name: 'Terminal' })).toBeNull()
  })

  it('draws_nothing_while_it_waits_and_where_it_is_not_wanted', () => {
    draw({ kind: 'waiting' })
    expect(screen.queryByTestId('palette')).toBeNull()
    cleanup()
    draw({ kind: 'none' })
    expect(screen.queryByTestId('palette')).toBeNull()
  })
})

it('passes the offered command unchanged even when its label differs from the shell word', () => {
  const alias = { ...FIRST, command: { arguments: ['my-alias'] } }
  const view = draw({ kind: 'starts', offers: [alias], missing: [], lit: true, words: null, act: false,
    prompt: { generation: '7', revision: '3' } })
  const control = screen.getByRole('button', { name: 'Try Claude Code' })
  expect(view.onStart).not.toHaveBeenCalled()
  settle()
  activate(control)
  expect(view.onStart).toHaveBeenCalledExactlyOnceWith(alias)
})
