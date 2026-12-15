/**
 * Where a session's way back leads, what the bar calls it, what is new among the things that wait
 * for the person, and what the bar says of where a session is.
 */

import { describe, expect, it } from 'vitest'

import { backName, backTarget, type Place } from '../../src/mobile/model/back'
import { newKeys } from '../../src/mobile/model/waiting-keys'
import { captionOf, titleOf, type Where } from '../../src/mobile/model/where'

const OPENED: Place = { tab: 'sessions', sessionId: 'one', visitComputerKey: null }

describe('the way back from a session', () => {
  it('leads to the place the session was opened from', () => {
    const inbox: Place = { tab: 'attention' }
    expect(backTarget({ ...OPENED, from: inbox })).toBe(inbox)
  })

  it('leads to the sessions list where the session was opened from nowhere', () => {
    expect(backTarget(OPENED)).toEqual({ tab: 'sessions' })
  })

  it('is named for the place it leads to, with how many things wait for the person', () => {
    expect(backName({ tab: 'sessions' }, 0)).toBe('Back to sessions')
    expect(backName({ tab: 'attention' }, null)).toBe('Back to Needs you')
    expect(backName({ tab: 'attention' }, 0)).toBe('Back to Needs you')
    expect(backName({ tab: 'hosts' }, 0)).toBe('Back to computers')
    expect(backName({ tab: 'sessions' }, 3)).toBe('Back to sessions, 3 waiting for you')
  })
})

describe('what is new among the things that wait', () => {
  it('says nothing at the first read, and for a read that cannot be told from a change', () => {
    expect(newKeys(null, ['a', 'b'])).toEqual([])
    expect(newKeys(['a'], null)).toEqual([])
  })

  it('says an item that replaced another at the same count', () => {
    expect(newKeys(['host:local|a', 'host:local|b'], ['host:local|a', 'host:local|c'])).toEqual(['host:local|c'])
  })

  it('says nothing for items that went, and nothing for the same items in another order', () => {
    expect(newKeys(['a', 'b'], ['a'])).toEqual([])
    expect(newKeys(['a', 'b'], ['b', 'a'])).toEqual([])
  })
})

describe('what the bar says of where a session is', () => {
  const where: Where = { title: 'reconnect', application: 'Codex', listedAt: 50, folder: 'kalareach', computer: 'studio' }

  it('titles the bar with the list’s words, or with the plain word where no list named the session', () => {
    expect(titleOf(where)).toBe('reconnect')
    expect(titleOf(undefined)).toBe('Session')
    expect(titleOf({ ...where, title: '  ' })).toBe('Session')
  })

  it('says the application, the computer and the folder in one line, and leaves out what is not known', () => {
    expect(captionOf(where)).toBe('Codex · studio · kalareach')
    expect(captionOf({ ...where, application: null, computer: null })).toBe('kalareach')
    expect(captionOf({ ...where, application: null, computer: null, folder: null })).toBeNull()
    expect(captionOf(undefined)).toBeNull()
  })
})
