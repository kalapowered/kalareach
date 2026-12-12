/**
 * The rule that chooses a session's view, and the screen's hold on the switch between its views.
 *
 * Both views are always offered and the conversation comes first: the person's press, else the route,
 * else the conversation. Nothing the host says moves the view.
 */

import { describe, expect, it } from 'vitest'
import { act, renderHook } from '@testing-library/react'

import { chooseView, useSessionView } from '../../src/mobile/session/view'

interface Props {
  readonly route: 'terminal' | undefined
}

const hookOf = (route?: 'terminal') =>
  renderHook((props: Props) => useSessionView(props.route), {
    initialProps: { route }
  })

describe('the view that the rule gives', () => {
  it('opens_on_the_conversation_where_nothing_names_a_view', () => {
    expect(chooseView({ route: undefined, pressed: null })).toBe('semantic')
  })

  it('names_the_terminal_where_the_route_names_it', () => {
    expect(chooseView({ route: 'terminal', pressed: null })).toBe('terminal')
  })

  it('lets_a_press_win_over_the_route', () => {
    expect(chooseView({ route: 'terminal', pressed: 'semantic' })).toBe('semantic')
    expect(chooseView({ route: undefined, pressed: 'terminal' })).toBe('terminal')
  })
})

describe('the views of a screen', () => {
  it('shows_the_conversation_at_the_first_drawing_with_no_wait', () => {
    const { result } = hookOf()
    expect(result.current.view).toBe('semantic')
    expect(result.current.output).toBe(false)
  })

  it('shows_the_terminal_where_the_route_names_it', () => {
    const { result } = hookOf('terminal')
    expect(result.current.view).toBe('terminal')
  })

  it('holds_a_press_for_the_life_of_the_screen', () => {
    const { result, rerender } = hookOf()
    act(() => {
      result.current.change('terminal')
    })
    expect(result.current.view).toBe('terminal')
    rerender({ route: undefined })
    expect(result.current.view).toBe('terminal')
    act(() => {
      result.current.change('semantic')
    })
    expect(result.current.view).toBe('semantic')
  })

  it('keeps_a_press_that_goes_against_the_route', () => {
    const { result, rerender } = hookOf('terminal')
    act(() => {
      result.current.change('semantic')
    })
    expect(result.current.view).toBe('semantic')
    rerender({ route: 'terminal' })
    expect(result.current.view).toBe('semantic')
  })

  it('holds_the_output_over_the_view_it_came_from', () => {
    const { result } = hookOf()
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
    const { result } = hookOf()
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
