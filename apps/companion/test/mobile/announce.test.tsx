/**
 * A session says each fact once, in fixed words, through one speaker.
 */

import type { ReactNode } from 'react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { cleanup, render } from '@testing-library/react'

import { Announcer, AnnouncementScope } from '../../src/components/announcements'
import { SESSION_FACTS, useSayNewKeys, useSayNewReply, useSayUnsent, useSessionSay } from '../../src/mobile/session/announce'
import type { InputState } from '../../src/model/receipts'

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

function Replies({ newest, ready }: { readonly newest: string | null; readonly ready: boolean }): ReactNode {
  useSayNewReply(newest, ready)
  return null
}

const replies = (newest: string | null, ready = true): ReactNode => (
  <AnnouncementScope>
    <Replies newest={newest} ready={ready} />
  </AnnouncementScope>
)

describe('what a session says of the agent’s messages', () => {
  it('says_nothing_before_the_read_has_answered_or_for_what_its_first_answer_holds', () => {
    const view = render(replies(null, false))
    view.rerender(replies('a', false))
    expect(said()).toEqual([])
    view.rerender(replies('b', true))
    expect(said()).toEqual([])
  })

  it('says_one_paragraph_for_new_messages_however_many_arrive_together', () => {
    const view = render(replies('a'))
    view.rerender(replies('d'))
    expect(said()).toEqual([SESSION_FACTS['reply-new']])
    view.rerender(replies('e'))
    expect(said()).toEqual([SESSION_FACTS['reply-new']])
  })

  it('says_nothing_while_the_newest_message_is_the_same_one', () => {
    const view = render(replies('a'))
    view.rerender(replies('a'))
    view.rerender(replies('a'))
    expect(said()).toEqual([])
  })

  it('says_nothing_for_the_history_that_a_later_read_brings_after_a_refused_first_read', () => {
    // The first read is refused: the store holds nothing and the read has not loaded.
    const view = render(replies(null, false))
    view.rerender(replies(null, false))
    // The next read answers with the whole history: it is the baseline, not news.
    view.rerender(replies('a', true))
    expect(said()).toEqual([])
    view.rerender(replies('a', true))
    expect(said()).toEqual([])
    // Only an entry that comes after it is said.
    view.rerender(replies('b', true))
    expect(said()).toEqual([SESSION_FACTS['reply-new']])
  })

  it('says_the_first_message_that_comes_after_a_read_that_held_none', () => {
    const view = render(replies(null))
    view.rerender(replies('a'))
    expect(said()).toEqual([SESSION_FACTS['reply-new']])
  })
})

type Sends = Parameters<typeof useSayUnsent>[0]

function Unsent({ sends }: { readonly sends: Sends }): ReactNode {
  useSayUnsent(sends)
  return null
}

const sendOf = (localId: string, state: InputState): Sends[number] => ({
  localId,
  state,
  shown: { after: null, files: false, queued: false }
})

const unsent = (...sends: Sends): ReactNode => (
  <AnnouncementScope>
    <Unsent sends={sends} />
  </AnnouncementScope>
)

describe('what a session says of a message that was not sent', () => {
  it('says_nothing_for_the_sends_that_stand_at_the_first_drawing', () => {
    render(unsent(sendOf('a', 'refused'), sendOf('b', 'unknown')))
    expect(said()).toEqual([])
  })

  it('says_one_paragraph_when_a_held_send_is_refused', () => {
    const view = render(unsent(sendOf('a', 'sent')))
    view.rerender(unsent(sendOf('a', 'not_taken')))
    expect(said()).toEqual([SESSION_FACTS['send-refused']])
  })

  it('says_that_nobody_can_say_what_became_of_a_held_send_whose_outcome_is_lost', () => {
    const view = render(unsent(sendOf('a', 'sent')))
    view.rerender(unsent(sendOf('a', 'unknown')))
    expect(said()).toEqual([SESSION_FACTS['send-unknown']])
  })

  it('says_nothing_for_a_send_that_was_never_held_here_or_that_was_done', () => {
    const view = render(unsent(sendOf('a', 'queued'), sendOf('b', 'sent')))
    view.rerender(unsent(sendOf('a', 'refused'), sendOf('b', 'applied')))
    expect(said()).toEqual([])
  })

  it('says_one_paragraph_for_two_held_sends_that_fail_together', () => {
    const view = render(unsent(sendOf('a', 'sent'), sendOf('b', 'sent')))
    view.rerender(unsent(sendOf('a', 'rejected'), sendOf('b', 'unknown')))
    expect(said()).toEqual([SESSION_FACTS['send-refused']])
  })
})
