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

  it('frees_no_lock_for_a_list_of_kept_answers_that_is_partial', () => {
    const asked = [{ session: 's1', id: 'q1', attempt: 1 }]
    // Some entries could not be read: what the list lacks may be among them.
    expect(freedByKeptList(asked, { answers: [], unreadable: 1 })).toEqual([])
    expect(freedByKeptList(asked, { answers: [], unreadable: 0 })).toEqual(asked)
  })
})
