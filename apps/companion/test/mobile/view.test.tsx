/**
 * The rule that chooses a session's view, and the screen's hold on the switch between its views.
 */

import { describe, expect, it } from 'vitest'
import { act, renderHook } from '@testing-library/react'

import type { Served } from '../../src/mobile/session/served'
import { chooseView, showsChat, useSessionView, type ViewInput } from '../../src/mobile/session/view'

const NOTHING: ViewInput = {
  route: undefined,
  pressed: null,
  decided: null,
  served: 'unknown',
  settled: false,
  bound: false
}

interface Props {
  readonly route?: 'terminal'
  readonly served: Served
  readonly settled: boolean
  readonly bound: boolean
}

const hookOf = (initialProps: Props) =>
  renderHook((props: Props) => useSessionView(props.route, props.served, props.settled, props.bound), {
    initialProps
  })

describe('the chat is offered where the host serves it or the agent is bound', () => {
  it('is_served_or_bound_and_nothing_else', () => {
    expect(showsChat('served', false)).toBe(true)
    expect(showsChat('absent', true)).toBe(true)
    expect(showsChat('absent', false)).toBe(false)
    expect(showsChat('unknown', false)).toBe(false)
  })
})

describe('the view that the rule gives', () => {
  it('waits_for_the_first_answer', () => {
    expect(chooseView({ ...NOTHING, bound: true })).toBeNull()
    expect(chooseView({ ...NOTHING, served: 'served' })).toBeNull()
  })

  it('names_the_terminal_with_no_wait_where_the_route_names_it', () => {
    expect(chooseView({ ...NOTHING, route: 'terminal' })).toBe('terminal')
  })

  it('gives_the_chat_where_the_host_serves_a_conversation', () => {
    expect(chooseView({ ...NOTHING, settled: true, served: 'served' })).toBe('semantic')
  })

  it('gives_the_terminal_where_none_is_served_and_no_agent_is_bound', () => {
    expect(chooseView({ ...NOTHING, settled: true, served: 'absent' })).toBe('terminal')
    expect(chooseView({ ...NOTHING, settled: true, served: 'unknown' })).toBe('terminal')
  })

  it('gives_the_chat_where_none_is_served_and_the_agent_is_bound', () => {
    expect(chooseView({ ...NOTHING, settled: true, served: 'absent', bound: true })).toBe('semantic')
  })

  it('lets_a_press_win_over_the_route_and_the_decided_view', () => {
    expect(chooseView({ ...NOTHING, route: 'terminal', decided: 'terminal', pressed: 'semantic' })).toBe('semantic')
  })

  it('does_not_take_back_a_decided_view_for_a_later_answer', () => {
    expect(chooseView({ ...NOTHING, decided: 'terminal', settled: true, served: 'served' })).toBe('terminal')
    expect(chooseView({ ...NOTHING, decided: 'semantic', settled: false })).toBe('semantic')
  })
})

describe('the switch between the views of a screen', () => {
  it('is_not_drawn_before_the_first_decision', () => {
    const { result } = hookOf({ served: 'served', settled: false, bound: false })
    expect(result.current.view).toBeNull()
    expect(result.current.showsSwitch).toBe(false)
  })

  it('stays_when_the_binding_is_lost', () => {
    const { result, rerender } = hookOf({ served: 'unknown', settled: true, bound: true })
    expect(result.current.view).toBe('semantic')
    expect(result.current.showsSwitch).toBe(true)
    rerender({ served: 'unknown', settled: true, bound: false })
    expect(result.current.view).toBe('semantic')
    expect(result.current.showsSwitch).toBe(true)
  })

  it('stays_when_the_opening_is_made_again', () => {
    const { result, rerender } = hookOf({ served: 'served', settled: true, bound: false })
    expect(result.current.showsSwitch).toBe(true)
    // A new opening settles again, and the state that the host told stays: neither the view nor the row moves.
    rerender({ served: 'served', settled: false, bound: false })
    expect(result.current.view).toBe('semantic')
    expect(result.current.showsSwitch).toBe(true)
    rerender({ served: 'unknown', settled: false, bound: false })
    expect(result.current.view).toBe('semantic')
    expect(result.current.showsSwitch).toBe(true)
  })

  it('is_added_by_a_later_answer_with_the_view_kept', () => {
    const { result, rerender } = hookOf({ route: 'terminal', served: 'unknown', settled: false, bound: false })
    expect(result.current.view).toBe('terminal')
    expect(result.current.showsSwitch).toBe(false)
    rerender({ route: 'terminal', served: 'served', settled: true, bound: false })
    expect(result.current.view).toBe('terminal')
    expect(result.current.showsSwitch).toBe(true)
  })

  it('is_never_missing_where_the_chat_is_shown', () => {
    const { result } = hookOf({ served: 'absent', settled: true, bound: false })
    expect(result.current.view).toBe('terminal')
    expect(result.current.showsSwitch).toBe(false)
    act(() => {
      result.current.change('semantic')
    })
    expect(result.current.view).toBe('semantic')
    expect(result.current.showsSwitch).toBe(true)
  })

  it('holds_the_output_over_the_view_it_came_from', () => {
    const { result } = hookOf({ served: 'served', settled: true, bound: false })
    act(() => {
      result.current.change('terminal')
    })
    act(() => {
      result.current.openOutput()
    })
    expect(result.current.output).toBe(true)
    expect(result.current.view).toBe('terminal')
    act(() => {
      result.current.closeOutput()
    })
    expect(result.current.output).toBe(false)
    expect(result.current.view).toBe('terminal')
  })

  it('leaves_the_output_by_a_choice_of_the_switch_even_the_one_that_is_shown', () => {
    const { result } = hookOf({ served: 'served', settled: true, bound: false })
    act(() => {
      result.current.openOutput()
    })
    expect(result.current.output).toBe(true)
    act(() => {
      result.current.change('semantic')
    })
    expect(result.current.output).toBe(false)
    expect(result.current.view).toBe('semantic')
  })
})
