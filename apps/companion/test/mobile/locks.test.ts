/**
 * The locks of answers on their way: what an older press finds out never changes the lock of a newer
 * one, and a list of kept answers that was not read whole frees no lock (KR-REQ-13.07).
 */

import { describe, expect, it } from 'vitest'

import { freedByKeptList, LockBook } from '../../src/mobile/needs-you/locks'

describe('the locks of answers on their way', () => {
  it('ignores_what_an_older_attempt_finds_out_about_a_request_that_was_locked_again', () => {
    const book = new LockBook()
    const first = book.lock('approval', 'studio', 's1', 'r1')
    book.unlock('approval', 'studio', 'r1', first)
    const second = book.lock('approval', 'studio', 's1', 'r1')
    // The first press ends late, with a word of its own: it is not the second press's word.
    book.settled('approval', 'studio', 'r1', 'unsure', first)
    expect(book.stateOf('approval', 'studio', 'r1')).toBe('sending')
    book.unlock('approval', 'studio', 'r1', first)
    expect(book.has('approval', 'studio', 'r1')).toBe(true)
    expect(second).not.toBe(first)
  })

  it('ignores_a_late_record_of_an_earlier_action_for_a_request_that_was_locked_again', () => {
    const book = new LockBook()
    // What the follower does with a record's final word: only a lock that waits on that action moves.
    const word = (action: string, how: 'refused' | 'taken'): void => {
      if (!book.follows('approval', 'studio', 'r1', action)) return
      if (how === 'refused') book.refused('approval', 'studio', 'r1')
      else book.settled('approval', 'studio', 'r1', 'taken')
    }
    const first = book.lock('approval', 'studio', 's1', 'r1')
    book.follow('approval', 'studio', 'r1', 'a1', first)
    word('a1', 'refused')
    expect(book.stateOf('approval', 'studio', 'r1')).toBe('refused')

    // The request is answered again, under an action of its own.
    const second = book.lock('approval', 'studio', 's1', 'r1')
    book.follow('approval', 'studio', 'r1', 'a2', second)
    // A late read of the first action's record says refused, and then applied: neither is the second
    // press's word.
    word('a1', 'refused')
    expect(book.stateOf('approval', 'studio', 'r1')).toBe('sending')
    word('a1', 'taken')
    expect(book.stateOf('approval', 'studio', 'r1')).toBe('sending')
    expect(book.has('approval', 'studio', 'r1')).toBe(true)
    // The second action's own record still moves it.
    word('a2', 'refused')
    expect(book.stateOf('approval', 'studio', 'r1')).toBe('refused')
  })

  it('frees_no_lock_for_a_list_of_kept_answers_that_is_partial', () => {
    const asked = [{ session: 's1', id: 'q1', attempt: 1 }]
    // Some entries could not be read: what the list lacks may be among them.
    expect(freedByKeptList(asked, { answers: [], unreadable: 1 })).toEqual([])
    expect(freedByKeptList(asked, { answers: [], unreadable: 0 })).toEqual(asked)
  })
})
