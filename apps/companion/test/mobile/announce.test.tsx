/**
 * A session says each fact once, in fixed words, through one speaker.
 */

import type { ReactNode } from 'react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { cleanup, render } from '@testing-library/react'

import { Announcer, AnnouncementScope } from '../../src/components/announcements'
import { SESSION_FACTS, useSayNewKeys, useSessionSay } from '../../src/mobile/session/announce'

afterEach(() => {
  cleanup()
})

function Control({ controlling }: { readonly controlling: boolean }): ReactNode {
  useSessionSay(controlling, 'control-taken', 'control-ended')
  return null
}

const inScope = (controlling: boolean): ReactNode => (
  <AnnouncementScope>
    <Control controlling={controlling} />
  </AnnouncementScope>
)

/** What the scope's one live region holds, paragraph by paragraph. */
const said = (): (string | null)[] =>
  Array.from(document.querySelectorAll('[data-announcements] p')).map((paragraph) => paragraph.textContent)

describe('what a session says of control', () => {
  it('says_nothing_for_the_state_that_was_there_at_the_first_drawing', () => {
    render(inScope(false))
    expect(said()).toEqual([])
    cleanup()
    render(inScope(true))
    expect(said()).toEqual([])
  })

  it('says_one_paragraph_for_control_taken_and_replaces_it_when_control_ends', () => {
    const view = render(inScope(false))
    view.rerender(inScope(true))
    expect(said()).toEqual([SESSION_FACTS['control-taken']])
    view.rerender(inScope(false))
    expect(said()).toEqual([SESSION_FACTS['control-ended']])
  })
})

function Waiting({ keys }: { readonly keys: readonly string[] | null }): ReactNode {
  useSayNewKeys(keys)
  return null
}

describe('what a session says of what waits for the person', () => {
  /** A scope whose announcer the case holds, to count each time it is told to say something. */
  function held() {
    const announcer = new Announcer()
    const say = vi.spyOn(announcer, 'say')
    const draw = (keys: readonly string[] | null): ReactNode => (
      <AnnouncementScope announcer={announcer}>
        <Waiting keys={keys} />
      </AnnouncementScope>
    )
    return { say, draw }
  }

  it('says_nothing_for_the_first_snapshot_or_for_the_first_after_a_failed_read', () => {
    const { say, draw } = held()
    const view = render(draw(['inbox|a']))
    expect(say).toHaveBeenCalledTimes(0)
    view.rerender(draw(null))
    view.rerender(draw(['inbox|a', 'inbox|b']))
    expect(say).toHaveBeenCalledTimes(0)
  })

  it('says_a_new_thing_once_and_says_nothing_for_a_thing_that_went_or_for_the_same_things_again', () => {
    const { say, draw } = held()
    const view = render(draw(['inbox|a']))
    view.rerender(draw(['inbox|a', 'inbox|b']))
    expect(say).toHaveBeenCalledTimes(1)
    expect(said()).toEqual([SESSION_FACTS['waiting-new']])
    view.rerender(draw(['inbox|a', 'inbox|b']))
    view.rerender(draw(['inbox|b']))
    expect(say).toHaveBeenCalledTimes(1)
  })

  it('says_one_thing_replaced_by_another_at_the_same_count', () => {
    const { say, draw } = held()
    const view = render(draw(['inbox|a']))
    view.rerender(draw(['inbox|b']))
    expect(say).toHaveBeenCalledTimes(1)
    expect(said()).toEqual([SESSION_FACTS['waiting-new']])
  })
})
