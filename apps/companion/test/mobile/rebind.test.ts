/**
 * What the host says about the conversation a draft was written for, read while it is in contact.
 *
 * The rebind decides three outcomes by comparing a draft's target with what the host reports now,
 * so what is reported has to be right: a session that has gone, a conversation that moved, and
 * above all a read that failed, which says nothing and so changes nothing.
 */

import { describe, expect, it, vi } from 'vitest'

import { fakeHost } from '../../src/host/fake'
import type { HostPort } from '../../src/host/port'
import { connectionLost, edit, startDraft, type Draft } from '../../src/model/drafts'
import { liveInstance } from '../../src/model/agent'
import { SessionAnswers } from '../../src/model/session-answers'
import {
  attachmentFor,
  detachedSessions,
  observeSession,
  targetsOf
} from '../../src/mobile/model/rebind'

const SESSION_MAIN = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const SESSION_BUILD = '8a7b6c50-22bb-4c3d-8e4f-000000000102'
const GONE = '8a7b6c50-22bb-4c3d-8e4f-0000000009ff'

/** Whatever the page wants, for a read that is not given up. */
const WANTED = () => true

/** The conversation a session's agent is in now, as the host reports it. */
async function conversationOf(
  { port, controls }: ReturnType<typeof fakeHost>,
  sessionId: string
): Promise<{ instance: string; binding: string }> {
  const live = liveInstance((await port.sessionAgents(sessionId)).instances.instances)
  if (live === null) throw new Error('the scripted session has no agent')
  return {
    instance: live.application_instance_id,
    binding: controls.records.agentOf(sessionId).binding.binding_revision
  }
}

function detached(draftId: string, sessionId: string, instance: string | null, revision: string | null): Draft {
  return connectionLost(
    edit(
      startDraft(draftId, { sessionId, applicationInstanceId: instance, agentBindingRevision: revision }, 0),
      'written earlier',
      1
    )
  )
}

/** What the page offers the drafts of one session for what a read of it found. */
async function offered(port: HostPort, drafts: readonly Draft[], sessionId: string) {
  const stands = await observeSession(port, sessionId, WANTED, new SessionAnswers())
  return stands === undefined ? undefined : targetsOf(drafts, sessionId, stands)
}

describe('reading where each detached draft now stands (KR-ACC-012)', () => {
  it('reports the live conversation of a session that is there', async () => {
    const host = fakeHost()
    const { port } = host
    const now = await conversationOf(host, SESSION_MAIN)
    const seen = await offered(port, [detached('d-1', SESSION_MAIN, now.instance, now.binding)], SESSION_MAIN)
    expect(seen).toHaveLength(1)
    expect(seen?.[0]?.draftId).toBe('d-1')
    expect(seen?.[0]?.attachmentId).toBe(attachmentFor(SESSION_MAIN))
    expect(seen?.[0]?.target).toEqual({
      sessionId: SESSION_MAIN,
      applicationInstanceId: now.instance,
      agentBindingRevision: now.binding
    })
  })

  it('reports a conversation that moved as the conversation it moved to', async () => {
    const host = fakeHost()
    const { port, controls } = host
    const before = await conversationOf(host, SESSION_MAIN)
    controls.records.moveBinding(SESSION_MAIN)
    const after = await conversationOf(host, SESSION_MAIN)
    expect(after.binding).not.toBe(before.binding)
    const seen = await offered(port, [detached('d-1', SESSION_MAIN, before.instance, before.binding)], SESSION_MAIN)
    expect(seen?.[0]?.target).toEqual({
      sessionId: SESSION_MAIN,
      applicationInstanceId: after.instance,
      agentBindingRevision: after.binding
    })
  })

  it('reports a session the host does not know as gone, and only that', async () => {
    const { port } = fakeHost()
    const seen = await offered(port, [detached('d-1', GONE, 'app-1', '4')], GONE)
    expect(seen?.[0]).toMatchObject({ draftId: 'd-1', target: null })
  })

  it('reports a session the host holds only as closed as gone, though its worker is not there to ask', async () => {
    const { port } = fakeHost()
    // What a controller answers for a closed session: its record, with the state closed. Its
    // worker has stopped, so the read of the agents is refused as for a session that never was.
    const closed: HostPort = {
      ...port,
      sessionRead: async (params) => {
        const read = await port.sessionRead(params)
        return { ...read, session: { ...read.session, state: 'closed' } }
      },
      sessionAgents: () =>
        Promise.reject({ code: 'UNKNOWN_SESSION', message: 'No worker holds that session.', user_action: 'none' })
    }
    const seen = await offered(closed, [detached('d-1', SESSION_MAIN, 'app-1', '4')], SESSION_MAIN)
    expect(seen?.[0]).toMatchObject({ draftId: 'd-1', target: null })
  })

  it('says nothing about a session when its agents cannot be read, or their binding', async () => {
    const { port } = fakeHost()
    const refused = { code: 'UNAVAILABLE', message: 'The host did not answer.', user_action: 'retry' }
    const noAgents: HostPort = { ...port, sessionAgents: () => Promise.reject(refused) }
    const noBinding: HostPort = { ...port, agentCapabilities: () => Promise.reject(refused) }
    expect(await observeSession(noAgents, SESSION_MAIN, WANTED, new SessionAnswers())).toBeUndefined()
    expect(await observeSession(noBinding, SESSION_MAIN, WANTED, new SessionAnswers())).toBeUndefined()
  })

  it('asks the host once for each session, by itself, however many drafts wait on it', async () => {
    const { port } = fakeHost()
    const reads: string[] = []
    const counting: HostPort = {
      ...port,
      sessionRead: (params) => {
        reads.push((params as { session_id?: string }).session_id ?? '')
        return port.sessionRead(params)
      }
    }
    const drafts = [
      detached('d-1', SESSION_MAIN, null, null),
      detached('d-2', SESSION_MAIN, null, null),
      detached('d-3', SESSION_BUILD, null, null)
    ]
    const sessions = detachedSessions(drafts)
    expect(sessions).toEqual([SESSION_MAIN, SESSION_BUILD])
    const seen = await Promise.all(sessions.map((sessionId) => offered(counting, drafts, sessionId)))
    expect(reads).toEqual([SESSION_MAIN, SESSION_BUILD])
    expect(seen[0]?.map((each) => each.draftId)).toEqual(['d-1', 'd-2'])
    expect(seen[1]?.map((each) => each.draftId)).toEqual(['d-3'])
  })

  it('says nothing about a draft whose read failed for any other reason, so it stays detached', async () => {
    const { port } = fakeHost()
    const unreachable: HostPort = {
      ...port,
      sessionRead: (params) => {
        const asked = (params as { session_id?: string }).session_id
        return asked === SESSION_BUILD
          ? Promise.reject({ code: 'UNAVAILABLE', message: 'unreachable', user_action: 'retry' })
          : port.sessionRead(params)
      }
    }
    const drafts = [detached('d-main', SESSION_MAIN, null, null), detached('d-build', SESSION_BUILD, 'app-1', '4')]
    expect((await offered(unreachable, drafts, SESSION_MAIN))?.map((each) => each.draftId)).toEqual(['d-main'])
    expect(await offered(unreachable, drafts, SESSION_BUILD)).toBeUndefined()
  })

  it('leaves a draft as it was written when the session has no agent running', async () => {
    const { port } = fakeHost()
    const noAgent: HostPort = {
      ...port,
      sessionAgents: async (sessionId) => {
        const read = await port.sessionAgents(sessionId)
        return { ...read, instances: { ...read.instances, instances: [] } }
      }
    }
    const draft = detached('d-1', SESSION_MAIN, 'app-1', '4')
    const seen = await offered(noAgent, [draft], SESSION_MAIN)
    // Nothing the host reports contradicts the draft, so it binds where it was written for.
    expect(seen?.[0]?.target).toEqual(draft.target)
  })

  it('reads only the drafts that are detached, as they stand when the answer comes', async () => {
    const bound = startDraft('d-bound', { sessionId: SESSION_MAIN, applicationInstanceId: null, agentBindingRevision: null }, 0)
    expect(detachedSessions([bound])).toEqual([])
    // An answer read for a draft that was detached when it was asked, and has been settled since.
    const { port } = fakeHost()
    expect(await offered(port, [bound], SESSION_MAIN)).toEqual([])
  })
})

describe('an observation that is no longer wanted (KR-ACC-012)', () => {
  /** A port that notes which of the three reads were made. */
  function noting(port: HostPort): { port: HostPort; made: string[] } {
    const made: string[] = []
    return {
      made,
      port: {
        ...port,
        sessionRead: (params) => {
          made.push('sessionRead')
          return port.sessionRead(params)
        },
        sessionAgents: (sessionId, opening) => {
          made.push('sessionAgents')
          return port.sessionAgents(sessionId, opening)
        },
        agentCapabilities: (params, opening) => {
          made.push('agentCapabilities')
          return port.agentCapabilities(params, opening)
        }
      }
    }
  }

  it('makes the second read only while it is wanted, and the third likewise', async () => {
    const { port } = fakeHost()
    const first = noting(port)
    expect(await observeSession(first.port, SESSION_MAIN, () => false, new SessionAnswers())).toBeUndefined()
    expect(first.made).toEqual(['sessionRead'])

    const second = noting(port)
    let reads = 0
    // Wanted before the second read, and no longer before the third.
    const stopsAfterTheSecond = () => {
      reads += 1
      return reads < 2
    }
    expect(
      await observeSession(second.port, SESSION_MAIN, stopsAfterTheSecond, new SessionAnswers())
    ).toBeUndefined()
    expect(second.made).toEqual(['sessionRead', 'sessionAgents'])

    const third = noting(port)
    expect(await observeSession(third.port, SESSION_MAIN, WANTED, new SessionAnswers())).toMatchObject({
      sessionId: SESSION_MAIN
    })
    expect(third.made).toEqual(['sessionRead', 'sessionAgents', 'agentCapabilities'])
  })

  it('still reports a session the host names as unknown as gone, though nobody waits for it', async () => {
    const { port } = fakeHost()
    const unknown: HostPort = {
      ...port,
      sessionRead: () =>
        Promise.reject({ code: 'UNKNOWN_SESSION', message: 'That session is not on this host.', user_action: 'none' })
    }
    expect(await observeSession(unknown, SESSION_MAIN, () => false, new SessionAnswers())).toBeNull()
  })

  it('posts what its one read of the session answered, and nothing where that read failed', async () => {
    const { port } = fakeHost()
    const answers = new SessionAnswers()
    const received = vi.fn()
    answers.subscribe(SESSION_MAIN, () => received)
    await observeSession(port, SESSION_MAIN, WANTED, answers)
    expect(received).toHaveBeenCalledWith(expect.objectContaining({ session_id: SESSION_MAIN }))

    const failing: HostPort = {
      ...port,
      sessionRead: () => Promise.reject({ code: 'UNAVAILABLE', message: 'The host did not answer.', user_action: 'retry' })
    }
    expect(await observeSession(failing, SESSION_MAIN, WANTED, answers)).toBeUndefined()
    expect(await observeSession(port, SESSION_MAIN, () => false, answers)).toBeUndefined()
    expect(received).toHaveBeenCalledTimes(1)
  })

  it('never delivers a draft reply to a replacement screen or a screen that left', async () => {
    const { port } = fakeHost()
    const answers = new SessionAnswers()
    const received = vi.fn()
    const leave = answers.subscribe(SESSION_MAIN, () => received)
    const pending = observeSession(port, SESSION_MAIN, WANTED, answers)
    leave()
    answers.subscribe(SESSION_MAIN, () => received)
    await pending
    expect(received).not.toHaveBeenCalled()
  })
})
