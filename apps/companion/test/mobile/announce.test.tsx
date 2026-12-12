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

/** The opening the screen holds in these cases; a send made under another one was made before it was opened again. */
const CURRENT = 'opening-now'
const REPLACED = 'opening-before'
const isCurrent = (opening: string | undefined): boolean => opening === CURRENT

function Unsent({ sends }: { readonly sends: Sends }): ReactNode {
  useSayUnsent(sends, isCurrent)
  return null
}

const sendOf = (localId: string, state: InputState, opening = CURRENT): Sends[number] => ({
  localId,
  state,
  opening,
  shown: { after: null, files: false, queued: false }
})

/** An interrupt is a send whose record has no row to show. */
const interruptOf = (localId: string, state: InputState, opening = CURRENT): Sends[number] => ({
  localId,
  state,
  opening
})

const unsent = (...sends: Sends): ReactNode => (
  <AnnouncementScope>
    <Unsent sends={sends} />
  </AnnouncementScope>
)

/**
 * Watches the live region of the scope that is drawn, and gives back each paragraph that was INSERTED
 * since it was made, in order: what a screen reader would say over time, and not what stands at the end.
 */
function listen(): () => string[] {
  const region = document.querySelector('[data-announcements]')
  if (region === null) throw new Error('the scope draws no live region')
  const inserted: string[] = []
  const observer = new MutationObserver(() => undefined)
  observer.observe(region, { childList: true, subtree: true, characterData: true })
  return () => {
    for (const record of observer.takeRecords()) {
      for (const node of Array.from(record.addedNodes)) {
        if (node instanceof HTMLParagraphElement) inserted.push(node.textContent ?? '')
      }
    }
    return [...inserted]
  }
}

describe('what a session says of a message that was not sent', () => {
  it('says_nothing_for_the_sends_that_stand_at_the_first_drawing', () => {
    render(unsent(sendOf('a', 'refused'), sendOf('b', 'unknown')))
    expect(said()).toEqual([])
  })

  it('says_one_paragraph_when_a_held_send_is_refused', () => {
    const view = render(unsent(sendOf('a', 'sent')))
    const heard = listen()
    view.rerender(unsent(sendOf('a', 'not_taken')))
    expect(heard()).toEqual([SESSION_FACTS['send-refused']])
    view.rerender(unsent(sendOf('a', 'not_taken')))
    expect(heard()).toEqual([SESSION_FACTS['send-refused']])
  })

  it('says_that_nobody_can_say_what_became_of_a_held_send_whose_outcome_is_lost', () => {
    const view = render(unsent(sendOf('a', 'sent')))
    const heard = listen()
    view.rerender(unsent(sendOf('a', 'unknown')))
    expect(heard()).toEqual([SESSION_FACTS['send-unknown']])
    view.rerender(unsent(sendOf('a', 'unknown')))
    expect(heard()).toEqual([SESSION_FACTS['send-unknown']])
  })

  it('says_a_refusal_that_answers_a_press_made_under_an_opening_that_was_replaced', () => {
    const view = render(unsent(sendOf('a', 'queued', REPLACED)))
    const heard = listen()
    view.rerender(unsent(sendOf('a', 'refused', REPLACED)))
    expect(heard()).toEqual([SESSION_FACTS['send-refused']])
    view.rerender(unsent(sendOf('a', 'refused', REPLACED)))
    expect(heard()).toEqual([SESSION_FACTS['send-refused']])
  })

  it('says_an_unknown_that_answers_a_press_made_under_an_opening_that_was_replaced', () => {
    const view = render(unsent(sendOf('a', 'queued', REPLACED)))
    const heard = listen()
    view.rerender(unsent(sendOf('a', 'unknown', REPLACED)))
    expect(heard()).toEqual([SESSION_FACTS['send-unknown']])
    view.rerender(unsent(sendOf('a', 'unknown', REPLACED)))
    expect(heard()).toEqual([SESSION_FACTS['send-unknown']])
  })

  it('says_a_kept_unknown_send_that_the_host_then_refuses', () => {
    const view = render(unsent(sendOf('a', 'sent')))
    const heard = listen()
    view.rerender(unsent(sendOf('a', 'unknown')))
    expect(heard()).toEqual([SESSION_FACTS['send-unknown']])
    view.rerender(unsent(sendOf('a', 'unknown')))
    expect(heard()).toEqual([SESSION_FACTS['send-unknown']])
    view.rerender(unsent(sendOf('a', 'rejected')))
    expect(heard()).toEqual([SESSION_FACTS['send-unknown'], SESSION_FACTS['send-refused']])
  })

  it('says_a_refusal_and_an_unknown_that_arrive_in_one_update_each_in_a_paragraph_of_its_own', () => {
    const view = render(unsent(sendOf('a', 'sent'), sendOf('b', 'sent')))
    const heard = listen()
    view.rerender(unsent(sendOf('a', 'rejected'), sendOf('b', 'unknown')))
    expect(heard()).toEqual([SESSION_FACTS['send-refused'], SESSION_FACTS['send-unknown']])
  })

  it('says_one_paragraph_for_two_held_sends_that_are_refused_together', () => {
    const view = render(unsent(sendOf('a', 'sent'), sendOf('b', 'sent')))
    const heard = listen()
    view.rerender(unsent(sendOf('a', 'rejected'), sendOf('b', 'refused')))
    expect(heard()).toEqual([SESSION_FACTS['send-refused']])
  })

  it('does_not_say_again_the_refusal_that_the_composer_said_at_the_press', () => {
    const view = render(unsent(sendOf('a', 'queued')))
    const heard = listen()
    view.rerender(unsent(sendOf('a', 'refused')))
    view.rerender(unsent(sendOf('a', 'refused')))
    expect(heard()).toEqual([])
  })

  it('says_nothing_for_a_send_that_was_done', () => {
    const view = render(unsent(sendOf('a', 'queued'), sendOf('b', 'sent')))
    const heard = listen()
    view.rerender(unsent(sendOf('a', 'applied'), sendOf('b', 'applied')))
    expect(heard()).toEqual([])
  })

  it('says_nothing_for_an_interrupt_that_fails', () => {
    const view = render(unsent(interruptOf('a', 'sent'), interruptOf('b', 'queued', REPLACED)))
    const heard = listen()
    view.rerender(unsent(interruptOf('a', 'unknown'), interruptOf('b', 'refused', REPLACED)))
    view.rerender(unsent(interruptOf('a', 'refused'), interruptOf('b', 'refused', REPLACED)))
    expect(heard()).toEqual([])
  })
})
