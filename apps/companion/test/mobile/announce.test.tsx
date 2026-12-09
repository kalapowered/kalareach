/**
 * A session says each fact once, in fixed words, through one speaker.
 */

import type { ReactNode } from 'react'
import { afterEach, describe, expect, it } from 'vitest'
import { cleanup, render } from '@testing-library/react'

import { AnnouncementScope } from '../../src/components/announcements'
import { SESSION_FACTS, useSessionSay } from '../../src/mobile/session/announce'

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
