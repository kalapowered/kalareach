/**
 * What the stand-in host answers to a read that names an opening, in each standing of the opening.
 *
 * The native side is the law (`src-tauri/src/standing.rs`, `opened_link`): an opening that is open or closed
 * is served; one that is reconnecting has no link to use now; one that ended is a share that has ended; a
 * refused one answers with its own code and words; a superseded one and a token that is not the current
 * opening are stale. One case for each.
 */

import { describe, expect, it } from 'vitest'

import { fakeHost } from '../src/host/fake'
import { failureCode, failureWords, type SessionStanding } from '../src/host/port'

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

/** A host with the session opened by the screen's token `opening`. */
async function opened(opening = 'screen-1') {
  const host = fakeHost()
  await host.port.openSession({ sessionId: SESSION, grantId: null, opening })
  return { host, opening }
}

/** What the conversation's read comes to under `standing`: its answer, or the code and words of its refusal. */
async function readUnder(standing: SessionStanding): Promise<{ readonly served: boolean; readonly code: string | null; readonly words: string }> {
  const { host, opening } = await opened()
  host.controls.standings.say(SESSION, standing)
  try {
    await host.port.sessionConversation(SESSION, opening)
    return { served: true, code: null, words: '' }
  } catch (failure) {
    return { served: false, code: failureCode(failure), words: failureWords(failure) }
  }
}

describe('a read that names an opening, as the native side answers it', () => {
  it('serves an opening that is open', async () => {
    const { host, opening } = await opened()
    await expect(host.port.sessionConversation(SESSION, opening)).resolves.toBeDefined()
  })

  it('serves an opening that is closed: its link is the one it still has', async () => {
    expect((await readUnder({ state: 'closed' })).served).toBe(true)
  })

  it('has no link to use for an opening that is reconnecting, and says contact was lost', async () => {
    const answer = await readUnder({ state: 'reconnecting', reason: 'The host went quiet.', capacity: false })
    expect(answer.served).toBe(false)
    expect(answer.code).toBe('RESOURCE_UNAVAILABLE')
    expect(answer.words).toBe('Contact with this session was lost. It is being reached again.')
  })

  it('refuses an opening whose share ended, and says so', async () => {
    const answer = await readUnder({ state: 'ended', reason: 'revoked' })
    expect(answer.served).toBe(false)
    expect(answer.code).toBe('PERMISSION_DENIED')
    expect(answer.words).toBe('This share has ended.')
  })

  it('refuses an opening that was refused with the code and the words it was refused with', async () => {
    // A code of its own: no other standing answers with it, so a stand-in that gave the code of another standing would fail here.
    const answer = await readUnder({ state: 'refused', code: 'INVALID_ARGUMENT', message: 'The grant does not reach this session.' })
    expect(answer.served).toBe(false)
    expect(answer.code).toBe('INVALID_ARGUMENT')
    expect(answer.words).toBe('The grant does not reach this session.')
  })

  it('refuses a superseded opening as stale', async () => {
    const answer = await readUnder({ state: 'superseded' })
    expect(answer.served).toBe(false)
    expect(answer.code).toBe('STALE_SESSION')
    expect(answer.words).toBe('This screen was replaced by another opening of the session.')
  })

  it('refuses a token that is not the current opening as stale, and says to open it again', async () => {
    const { host } = await opened()
    const failure = await host.port.sessionConversation(SESSION, 'another-screen').then(
      () => null,
      (error: unknown) => error
    )
    expect(failure).not.toBeNull()
    expect(failureCode(failure)).toBe('STALE_SESSION')
    expect(failureWords(failure)).toBe('This screen was replaced by another opening of the session. Go back and open it again.')
  })
})
