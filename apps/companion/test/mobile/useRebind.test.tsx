/**
 * How the shell binds the drafts a break detached, and what an answer may do once the page has
 * moved on (KR-ACC-012).
 *
 * While the host is in contact and a draft is detached, the shell asks where each detached draft's
 * session stands, and again after a pause, until none is detached. A read that fails or never
 * answers holds back neither another session's answer nor the next ask. An answer belongs to the
 * question it was read for: one read before the application came back to the front again, or after
 * contact was lost, says nothing about the draft as it is now.
 *
 * These drive the hook against a scripted host, on a clock that only the test moves. The host's
 * three reads each answer, fail or wait, per session and per call, and log the time of every call:
 * what a case counts are the hook's own calls and timers, at stated seconds.
 */

import { act, cleanup, renderHook } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi, type MockInstance } from 'vitest'
import { useState, type ReactNode } from 'react'

import { useRebind } from '../../src/app/drafts'
import { AppProvider, useApp } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import type { HostPort } from '../../src/host/port'
import { liveInstance, subjectOf } from '../../src/model/agent'
import type { DraftBook } from '../../src/model/draft-book'
import {
  connectionLost,
  edit,
  startDraft,
  type Draft,
  type DraftAttachment,
  type DraftState
} from '../../src/model/drafts'

const SESSION_MAIN = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

/** Further sessions, which the scripted host answers for as it answers for the first. */
const session = (number: number): string =>
  `8a7b6c50-22bb-4c3d-8e4f-${String(900 + number).padStart(12, '0')}`

const UNAVAILABLE = {
  code: 'UNAVAILABLE',
  message: 'The host did not answer.',
  user_action: 'retry',
  outcome: 'unknown'
}
const UNKNOWN = {
  code: 'UNKNOWN_SESSION',
  message: 'That session is not on this host.',
  user_action: 'none',
  outcome: 'refused'
}

type Method = 'sessionRead' | 'sessionAgents' | 'agentCapabilities'
const METHODS: readonly Method[] = ['sessionRead', 'sessionAgents', 'agentCapabilities']

/** What the scripted host does with one call. `moved` answers with a binding that moved. */
type Way = 'answer' | 'moved' | 'fail' | 'unknown' | 'hang' | { readonly after: number }

interface Call {
  readonly method: Method
  readonly sessionId: string
  /** Milliseconds after the host was made, on the test's clock. */
  readonly at: number
  /** How many calls of this method for this session came before. */
  readonly nth: number
}

/** A call that waits until the test settles it. */
interface Held {
  readonly call: Call
  readonly settle: (how: 'answer' | 'moved' | 'fail' | 'unknown') => void
}

interface Scripted {
  readonly port: HostPort
  readonly controls: ReturnType<typeof fakeHost>['controls']
  readonly calls: Call[]
  readonly held: Held[]
  /** The time on the test's clock, in milliseconds since the host was made. */
  readonly elapsed: () => number
  /** The instance and binding revision the session's agent is in, as the scripted host reports them. */
  readonly current: () => Promise<{ instance: string; binding: string }>
  /** The times, in milliseconds, at which observations began: one first read each. */
  readonly starts: (sessionId?: string) => number[]
  /** From now on a read of a session's agents finds none live, as a session whose agent has ended does. */
  readonly withoutAgent: () => void
}

/** A host whose three reads follow `script` and answer from the scripted session otherwise. */
function scriptedHost(script: (call: Call) => Way = () => 'answer'): Scripted {
  const base = fakeHost()
  const begun = Date.now()
  const calls: Call[] = []
  const held: Held[] = []
  const counts = new Map<string, number>()

  function run<T>(
    method: Method,
    sessionId: string,
    answer: (moved: boolean) => Promise<T>
  ): Promise<T> {
    const key = `${method}|${sessionId}`
    const nth = counts.get(key) ?? 0
    counts.set(key, nth + 1)
    const call = { method, sessionId, at: Date.now() - begun, nth }
    calls.push(call)
    const way = script(call)
    if (way === 'answer') return answer(false)
    if (way === 'moved') return answer(true)
    if (way === 'fail') return Promise.reject(UNAVAILABLE)
    if (way === 'unknown') return Promise.reject(UNKNOWN)
    if (way === 'hang') {
      return new Promise<T>((resolve, reject) => {
        held.push({
          call,
          settle: (how) => {
            if (how === 'fail') reject(UNAVAILABLE)
            else if (how === 'unknown') reject(UNKNOWN)
            else resolve(answer(how === 'moved'))
          }
        })
      })
    }
    return new Promise<T>((resolve) => {
      setTimeout(() => {
        resolve(answer(false))
      }, way.after)
    })
  }

  const agentsOf = () => base.port.sessionAgents(SESSION_MAIN)
  let agentless = false
  const port: HostPort = {
    ...base.port,
    sessionRead: (params) =>
      run('sessionRead', (params as { session_id: string }).session_id, () =>
        base.port.sessionRead({ session_id: SESSION_MAIN })
      ),
    sessionAgents: (sessionId) =>
      run('sessionAgents', sessionId, async () => {
        const read = await agentsOf()
        return agentless ? { ...read, instances: { ...read.instances, instances: [] } } : read
      }),
    agentCapabilities: (params, opening) =>
      run('agentCapabilities', params.subject.session_id, async (moved) => {
        const live = liveInstance((await agentsOf()).instances.instances)
        if (live === null) throw new Error('the scripted session has no agent')
        const facts = await base.port.agentCapabilities(
          { subject: subjectOf(SESSION_MAIN, live.application_instance_id) },
          opening
        )
        return moved
          ? { ...facts, binding: { ...facts.binding, binding_revision: 'a binding that moved' } }
          : facts
      })
  }

  return {
    port,
    controls: base.controls,
    calls,
    held,
    elapsed: () => Date.now() - begun,
    current: async () => {
      const live = liveInstance((await agentsOf()).instances.instances)
      if (live === null) throw new Error('the scripted session has no agent')
      return {
        instance: live.application_instance_id,
        binding: base.controls.records.agentOf(SESSION_MAIN).binding.binding_revision
      }
    },
    starts: (sessionId) =>
      calls
        .filter((call) => call.method === 'sessionRead' && (sessionId ?? call.sessionId) === call.sessionId)
        .map((call) => call.at),
    withoutAgent: () => {
      agentless = true
    }
  }
}

/** Seconds as the clock counts them. */
const seconds = (...each: number[]): number[] => each.map((second) => second * 1_000)

/** A draft in `state`, written for the conversation that `instance` and `binding` name, if any. */
function draftFor(
  sessionId: string,
  state: DraftState = 'detached',
  instance: string | null = null,
  binding: string | null = null
): Draft {
  const written = edit(
    startDraft(
      `draft-${sessionId}`,
      { sessionId, applicationInstanceId: instance, agentBindingRevision: binding },
      0
    ),
    'written before the break',
    1
  )
  if (state === 'bound') return written
  if (state === 'detached') return connectionLost(written)
  return { ...written, state, attachmentId: null }
}

/** The application, with `seeds` already in its book. */
const wrapperFor = (port: HostPort, seeds: readonly Draft[]) =>
  function Wrapper({ children }: { readonly children: ReactNode }): ReactNode {
    return (
      <AppProvider port={port}>
        <Seeded seeds={seeds}>{children}</Seeded>
      </AppProvider>
    )
  }

function Seeded({
  seeds,
  children
}: {
  readonly seeds: readonly Draft[]
  readonly children: ReactNode
}): ReactNode {
  const { drafts } = useApp()
  useState(() => {
    drafts.setDrafts(() => seeds)
    return null
  })
  return children
}

interface Props {
  readonly connected: boolean
  readonly resumed: number
}

/** The hook on a page whose resumptions the test declares by hand. */
function mount(host: Scripted, seeds: readonly Draft[], connected = true) {
  const resumption = { count: 0 }
  const resumedNow = () => resumption.count
  const view = renderHook(
    (props: Props) => {
      useRebind(props.connected, { resumed: props.resumed, resumedNow })
      return useApp().drafts
    },
    { initialProps: { connected, resumed: 0 }, wrapper: wrapperFor(host.port, seeds) }
  )
  return {
    book: view.result.current,
    rerender: view.rerender,
    unmount: view.unmount,
    /** The application came back to the front, and the page has rendered nothing yet. */
    resumeWithoutRender: () => {
      resumption.count += 1
    },
    /** The application came back to the front, and the page rendered it. */
    resume: (connected = true) => {
      resumption.count += 1
      view.rerender({ connected, resumed: resumption.count })
    }
  }
}

/** The state of a session's draft in the book. */
function stateOf(book: DraftBook, sessionId: string): DraftState | undefined {
  return book.snapshot().drafts.find((draft) => draft.target.sessionId === sessionId)?.state
}

/** Moves the clock to `ms` after the host was made, and lets every answer on the way run to its end. */
async function atMs(host: Scripted, ms: number): Promise<void> {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(ms - host.elapsed())
    for (let turn = 0; turn < 60; turn += 1) await Promise.resolve()
  })
}

/** Settles the first call that is waiting, for a stated method and session. */
function settle(
  host: Scripted,
  method: Method,
  how: 'answer' | 'moved' | 'fail' | 'unknown',
  sessionId = SESSION_MAIN,
  nth = 0
): void {
  const found = host.held.find(
    (each) => each.call.method === method && each.call.sessionId === sessionId && each.call.nth === nth
  )
  if (found === undefined) throw new Error(`no ${method} call of the session is waiting`)
  found.settle(how)
}

let visibility: MockInstance<() => DocumentVisibilityState> | undefined

/** The page's own visibility, as a minimised window or a phone app in the background changes it. */
function showing(state: 'hidden' | 'visible'): void {
  visibility ??= vi.spyOn(document, 'visibilityState', 'get')
  visibility.mockReturnValue(state)
  act(() => {
    document.dispatchEvent(new Event('visibilitychange'))
  })
}

beforeEach(() => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'setInterval', 'clearInterval', 'Date'] })
})

afterEach(() => {
  cleanup()
  vi.restoreAllMocks()
  visibility = undefined
  vi.useRealTimers()
})

describe('a detached draft is read for again until it binds (KR-ACC-012)', () => {
  it('offers the book the rebind once, when the first read answers', async () => {
    const host = scriptedHost()
    const { book } = mount(host, [draftFor(SESSION_MAIN)])
    const offered = vi.spyOn(book, 'setDrafts')

    await atMs(host, 0)
    expect(offered).toHaveBeenCalledTimes(1)
    expect(stateOf(book, SESSION_MAIN)).toBe('bound')
    await atMs(host, 60_000)
    expect(host.starts()).toEqual(seconds(0))
  })

  it('asks again after a read that failed, with a pause that grows, until it binds', async () => {
    const host = scriptedHost(({ method, nth }) => (method === 'sessionRead' && nth < 2 ? 'fail' : 'answer'))
    const { book } = mount(host, [draftFor(SESSION_MAIN)])

    await atMs(host, 500)
    expect(stateOf(book, SESSION_MAIN)).toBe('detached')
    await atMs(host, 2_000)
    expect(stateOf(book, SESSION_MAIN)).toBe('detached')
    await atMs(host, 2_900)
    expect(stateOf(book, SESSION_MAIN)).toBe('detached')
    await atMs(host, 3_000)
    expect(stateOf(book, SESSION_MAIN)).toBe('bound')
    await atMs(host, 63_000)
    expect(host.starts()).toEqual(seconds(0, 1, 3))
  })

  it('moves none of the text, the revision or the files of a draft across failed reads and the bind', async () => {
    const file: DraftAttachment = {
      localId: 'file-1',
      transferId: null,
      name: 'notes.txt',
      byteLen: 12,
      mediaType: 'text/plain',
      presentedAsImage: false,
      upload: 'failed',
      acceptedUpstream: false,
      handle: null
    }
    const host = scriptedHost(({ method, nth }) => (method === 'sessionRead' && nth < 3 ? 'fail' : 'answer'))
    const { book } = mount(host, [{ ...draftFor(SESSION_MAIN), attachments: [file] }])
    const before = book.snapshot().drafts[0]

    await atMs(host, 7_000)
    const after = book.snapshot().drafts[0]
    expect(after?.state).toBe('bound')
    expect(after?.text).toBe(before?.text)
    expect(after?.revision).toBe(before?.revision)
    expect(after?.attachments).toEqual([file])
    expect(host.controls.actions).toEqual([])
    expect(host.controls.submissions).toBe(0)
  })

  it('keeps what was typed while a read was on its way', async () => {
    const host = scriptedHost(({ method, nth }) => (method === 'sessionRead' && nth === 0 ? 'hang' : 'answer'))
    const { book } = mount(host, [draftFor(SESSION_MAIN)])
    const before = book.snapshot().drafts[0]

    await atMs(host, 100)
    act(() => {
      book.update(SESSION_MAIN, (draft) => edit(draft, 'written before the break, and more', 2))
    })
    settle(host, 'sessionRead', 'answer')
    await atMs(host, 100)

    const after = book.snapshot().drafts[0]
    expect(after?.state).toBe('bound')
    expect(after?.text).toBe('written before the break, and more')
    expect(after?.revision).toBe((before?.revision ?? 0) + 1)
  })
})

describe.each(METHODS)('when the %s read of a session', (failing) => {
  const when = (way: Way) => (call: Call): Way => (call.method === failing ? way : 'answer')

  it('fails each time, the draft is asked for every five seconds at most and nothing in between', async () => {
    const host = scriptedHost(when('fail'))
    const { book } = mount(host, [draftFor(SESSION_MAIN)])

    await atMs(host, 60_000)
    expect(host.starts()).toEqual(seconds(0, 1, 3, 7, 12, 17, 22, 27, 32, 37, 42, 47, 52, 57))
    expect(stateOf(book, SESSION_MAIN)).toBe('detached')
  })

  it('never answers, a second observation starts after the round and no third while two wait', async () => {
    const host = scriptedHost(when('hang'))
    const { book } = mount(host, [draftFor(SESSION_MAIN)])

    await atMs(host, 60_000)
    expect(host.starts()).toEqual(seconds(0, 6))
    expect(stateOf(book, SESSION_MAIN)).toBe('detached')
  })

  it('never answers and one of two fails at 30 seconds, the next round asks again', async () => {
    const host = scriptedHost(when('hang'))
    const { book } = mount(host, [draftFor(SESSION_MAIN)])

    await atMs(host, 30_000)
    expect(host.starts()).toEqual(seconds(0, 6))
    settle(host, failing, 'fail')
    await atMs(host, 60_000)
    expect(host.starts()).toEqual(seconds(0, 6, 32))
    expect(stateOf(book, SESSION_MAIN)).toBe('detached')
  })
})

describe('an answer that comes late', () => {
  it('binds when it comes after the round that asked has given up, while a later read still waits', async () => {
    const host = scriptedHost(({ method, nth }) => (method === 'sessionRead' && nth < 2 ? 'hang' : 'answer'))
    const { book } = mount(host, [draftFor(SESSION_MAIN)])

    await atMs(host, 6_900)
    expect(host.starts()).toEqual(seconds(0, 6))
    expect(stateOf(book, SESSION_MAIN)).toBe('detached')
    await atMs(host, 7_000)
    settle(host, 'sessionRead', 'answer')
    await atMs(host, 7_000)
    expect(stateOf(book, SESSION_MAIN)).toBe('bound')
  })

  it('binds the draft of a session at once and asks the one that never answers a second time', async () => {
    const other = session(1)
    const host = scriptedHost(({ method, sessionId }) =>
      method === 'sessionRead' && sessionId === other ? 'hang' : 'answer'
    )
    const { book } = mount(host, [draftFor(SESSION_MAIN), draftFor(other)])

    await atMs(host, 0)
    expect(stateOf(book, SESSION_MAIN)).toBe('bound')
    expect(stateOf(book, other)).toBe('detached')
    await atMs(host, 60_000)
    expect(host.starts(SESSION_MAIN)).toEqual(seconds(0))
    expect(host.starts(other)).toEqual(seconds(0, 6))
  })

  it('does not bind when it fails after the round that asked has given up', async () => {
    const host = scriptedHost(({ method, nth }) => (method === 'sessionRead' && nth < 2 ? 'hang' : 'answer'))
    const { book } = mount(host, [draftFor(SESSION_MAIN)])

    await atMs(host, 8_000)
    settle(host, 'sessionRead', 'fail')
    await atMs(host, 8_000)
    expect(stateOf(book, SESSION_MAIN)).toBe('detached')
  })

  it('is dropped when it comes after contact was lost', async () => {
    const host = scriptedHost(({ method, nth }) =>
      method === 'agentCapabilities' && nth === 0 ? 'hang' : 'answer'
    )
    const { book, rerender } = mount(host, [draftFor(SESSION_MAIN)])
    const offered = vi.spyOn(book, 'setDrafts')

    await atMs(host, 3_000)
    rerender({ connected: false, resumed: 0 })
    await atMs(host, 8_000)
    settle(host, 'agentCapabilities', 'answer')
    await atMs(host, 8_000)
    expect(offered).not.toHaveBeenCalled()
    expect(stateOf(book, SESSION_MAIN)).toBe('detached')
  })

  it('answers in time and is at once in the book, and nothing asks again', async () => {
    const host = scriptedHost(({ method, nth }) =>
      method === 'sessionRead' && nth === 0 ? { after: 4_900 } : 'answer'
    )
    const { book } = mount(host, [draftFor(SESSION_MAIN)])

    await atMs(host, 4_899)
    expect(stateOf(book, SESSION_MAIN)).toBe('detached')
    await atMs(host, 4_900)
    expect(stateOf(book, SESSION_MAIN)).toBe('bound')
    await atMs(host, 60_000)
    expect(host.starts()).toEqual(seconds(0))
  })
})

/** The first call of `method` waits for the test; every other call answers. */
const heldAt = (method: Method) => (call: Call): Way =>
  call.method === method && call.nth === 0 ? 'hang' : 'answer'

describe.each(['sessionRead', 'sessionAgents'] as const)('a page hidden while the %s read waits', (method) => {
  it('makes no further call, and asks again at once when it is shown', async () => {
    const host = scriptedHost(heldAt(method))
    const { book } = mount(host, [draftFor(SESSION_MAIN)])

    await atMs(host, 1_000)
    const made = host.calls.length
    showing('hidden')
    settle(host, method, 'answer')
    await atMs(host, 60_000)
    expect(host.calls).toHaveLength(made)
    expect(stateOf(book, SESSION_MAIN)).toBe('detached')

    showing('visible')
    await atMs(host, 60_000)
    expect(host.starts()).toEqual([0, 60_000])
  })
})

describe('a page hidden while the agentCapabilities read waits', () => {
  it('binds the answer of that read, and asks nothing more', async () => {
    const host = scriptedHost(heldAt('agentCapabilities'))
    const { book } = mount(host, [draftFor(SESSION_MAIN)])

    await atMs(host, 1_000)
    const made = host.calls.length
    showing('hidden')
    settle(host, 'agentCapabilities', 'answer')
    await atMs(host, 60_000)
    expect(stateOf(book, SESSION_MAIN)).toBe('bound')
    expect(host.calls).toHaveLength(made)
  })
})

describe.each(METHODS)('a page closed while the %s read waits', (method) => {
  it('leaves no timer and makes no further call', async () => {
    const baseline = vi.getTimerCount()
    const host = scriptedHost(heldAt(method))
    const { unmount } = mount(host, [draftFor(SESSION_MAIN)])

    await atMs(host, 1_000)
    expect(vi.getTimerCount()).toBeGreaterThan(baseline)
    const made = host.calls.length
    unmount()
    expect(vi.getTimerCount()).toBe(baseline)
    settle(host, method, 'answer')
    await atMs(host, 60_000)
    expect(host.calls).toHaveLength(made)
    expect(vi.getTimerCount()).toBe(baseline)
  })
})

describe('sessions in different states', () => {
  it('keeps asking for the one that is detached and asks nothing for the others after their answers', async () => {
    const [detached, conflicting, gone, fresh, bound] = [1, 2, 3, 4, 5].map(session)
    const host = scriptedHost(({ method, sessionId, at }) => {
      if (sessionId === gone && method === 'sessionRead') return 'unknown'
      if (sessionId === detached && method === 'sessionRead') return at === 57_000 ? 'hang' : 'fail'
      return 'answer'
    })
    const baseline = vi.getTimerCount()
    const { book } = mount(host, [
      draftFor(detached),
      draftFor(conflicting, 'detached', 'an instance from before', '1'),
      draftFor(gone),
      draftFor(fresh),
      draftFor(bound, 'bound')
    ])

    await atMs(host, 59_999)
    expect(stateOf(book, conflicting)).toBe('conflicted')
    expect(stateOf(book, gone)).toBe('orphaned')
    expect(stateOf(book, fresh)).toBe('bound')
    expect(stateOf(book, bound)).toBe('bound')
    expect(host.starts(detached)).toEqual(seconds(0, 1, 3, 7, 12, 17, 22, 27, 32, 37, 42, 47, 52, 57))
    for (const settled of [conflicting, gone, fresh]) expect(host.starts(settled)).toEqual(seconds(0))
    expect(host.starts(bound)).toEqual([])

    await atMs(host, 60_000)
    settle(host, 'sessionRead', 'answer', detached, host.starts(detached).length - 1)
    await atMs(host, 60_000)
    expect(stateOf(book, detached)).toBe('bound')
    await atMs(host, 180_000)
    expect(host.starts(detached)).toHaveLength(14)
    expect(host.calls.filter((call) => call.at > 0 && call.sessionId !== detached)).toEqual([])
    expect(vi.getTimerCount()).toBe(baseline)
    expect(host.controls.actions).toEqual([])
  })
})

describe('the worst case of a dead path, then a live one', () => {
  it('asks at 0, 1, 3, 7, 12 and 22 seconds, and binds when the third call answers at 26.8', async () => {
    // Four rounds fail at once and the read of 12 s never ends; from 12.1 s every call answers
    // after 1.6 s, so only the observation of 22 s, the first after the round of 12 s gave up, binds.
    const host = scriptedHost(({ method, at }) => {
      if (at > 12_100) return { after: 1_600 }
      if (method !== 'sessionRead') return 'answer'
      return at === 12_000 ? 'hang' : 'fail'
    })
    const { book } = mount(host, [draftFor(SESSION_MAIN)])

    await atMs(host, 26_700)
    expect(host.starts()).toEqual(seconds(0, 1, 3, 7, 12, 22))
    expect(host.starts().filter((at) => at > 12_100 && at < 22_000)).toEqual([])
    expect(stateOf(book, SESSION_MAIN)).toBe('detached')
    await atMs(host, 26_800)
    expect(stateOf(book, SESSION_MAIN)).toBe('bound')
    await atMs(host, 60_000)
    expect(host.starts()).toEqual(seconds(0, 1, 3, 7, 12, 22))
  })
})

describe('what the page has done since a read began', () => {
  it('drops an answer read before the application came back again, though the page has not rendered that', async () => {
    const host = scriptedHost(({ method, nth }) => (method === 'sessionRead' && nth === 0 ? 'hang' : 'answer'))
    const { book, resumeWithoutRender } = mount(host, [draftFor(SESSION_MAIN)])
    const offered = vi.spyOn(book, 'setDrafts')

    resumeWithoutRender()
    settle(host, 'sessionRead', 'answer')
    await atMs(host, 0)
    expect(offered).not.toHaveBeenCalled()
    expect(stateOf(book, SESSION_MAIN)).toBe('detached')

    await atMs(host, 1_000)
    expect(stateOf(book, SESSION_MAIN)).toBe('bound')
    expect(host.starts()).toEqual(seconds(0, 1))
  })

  it('asks nothing while the host is out of contact', async () => {
    const host = scriptedHost()
    const { book } = mount(host, [draftFor(SESSION_MAIN)], false)
    const offered = vi.spyOn(book, 'setDrafts')

    await atMs(host, 60_000)
    expect(host.calls).toEqual([])
    expect(offered).not.toHaveBeenCalled()
  })

  it('asks nothing for a session whose two reads still wait, through a flip and a resumption', async () => {
    const host = scriptedHost(({ method }) => (method === 'sessionRead' ? 'hang' : 'answer'))
    const { rerender, resume } = mount(host, [draftFor(SESSION_MAIN)])

    await atMs(host, 8_000)
    expect(host.starts()).toEqual(seconds(0, 6))
    rerender({ connected: false, resumed: 0 })
    rerender({ connected: true, resumed: 0 })
    resume()
    await atMs(host, 8_500)
    expect(host.starts()).toEqual(seconds(0, 6))

    settle(host, 'sessionRead', 'fail')
    await atMs(host, 9_000)
    expect(host.starts()).toEqual(seconds(0, 6, 9))
  })
})

describe.each(['bound', 'conflicted', 'orphaned'] as const)(
  'an older answer that comes after a newer one that left the draft %s',
  (newer) => {
    it('leaves the draft as the newer one left it, and another session detached', async () => {
      const other = session(1)
      const host = scriptedHost(({ method, sessionId, nth }) => {
        if (sessionId === other) return method === 'sessionRead' ? 'hang' : 'answer'
        if (method === 'agentCapabilities' && nth === 0) return 'hang'
        if (method === 'sessionRead' && nth === 1 && newer === 'orphaned') return 'unknown'
        if (method === 'agentCapabilities' && nth === 1 && newer === 'conflicted') return 'moved'
        return 'answer'
      })
      const now = await host.current()
      const { book } = mount(host, [
        draftFor(SESSION_MAIN, 'detached', now.instance, now.binding),
        draftFor(other)
      ])

      await atMs(host, 6_000)
      expect(stateOf(book, SESSION_MAIN)).toBe(newer)
      // The older read answers late: with a binding that moved over a draft that bound, and with
      // the conversation the draft was written for over one that conflicted or orphaned.
      settle(host, 'agentCapabilities', newer === 'bound' ? 'moved' : 'answer')
      await atMs(host, 8_000)
      expect(stateOf(book, SESSION_MAIN)).toBe(newer)
      expect(stateOf(book, other)).toBe('detached')
    })
  }
)

describe('a draft that replaced the one a read began for', () => {
  it('binds under its own target when the answer finds no agent, not under the target of the draft it replaced', async () => {
    const host = scriptedHost(({ method, nth }) => (method === 'sessionRead' && nth === 0 ? 'hang' : 'answer'))
    // Another device's draft of the session is in the store, and so in the book's list of kept drafts.
    host.controls.drafts.arrive({ of: 'a draft of the other device', sessionId: SESSION_MAIN, text: 'the kept draft put here' })
    const { book } = mount(host, [draftFor(SESSION_MAIN, 'detached', 'the instance it was written for', '4')])
    await act(async () => {
      await book.hydrate()
    })
    const kept = book.snapshot().kept.find((each) => each.text === 'the kept draft put here')
    expect(kept).toBeDefined()
    await atMs(host, 100)
    expect(host.starts()).toEqual([0])
    // The person puts it in the composer while the read waits: the draft in the book is then a
    // detached one that names no conversation of its own, and the read began for the one it replaced.
    await act(async () => {
      await book.useHere(kept?.id ?? '', kept?.revision ?? '')
    })
    const put = book.snapshot().drafts[0]
    expect(put?.text).toBe('the kept draft put here')
    expect(put?.state).toBe('detached')
    expect(put?.target.applicationInstanceId).toBeNull()
    host.withoutAgent()
    settle(host, 'sessionRead', 'answer')
    await atMs(host, 100)

    const after = book.snapshot().drafts[0]
    expect(after?.state).toBe('bound')
    expect(after?.text).toBe('the kept draft put here')
    expect(after?.target).toEqual({ sessionId: SESSION_MAIN, applicationInstanceId: null, agentBindingRevision: null })
  })
})

describe('a page brought to the front during a retry’s pause', () => {
  it('asks at once, though the observation the old run started as the page was shown has not ended', async () => {
    const host = scriptedHost(({ method, nth }) => (method === 'sessionRead' && nth === 0 ? 'fail' : 'answer'))
    const { book, resume } = mount(host, [draftFor(SESSION_MAIN)])

    await atMs(host, 500)
    expect(host.starts()).toEqual([0])
    expect(stateOf(book, SESSION_MAIN)).toBe('detached')

    // The old run's listener starts a round as the page is shown, and the render that ends that run
    // comes after: that observation still holds one of the session's places when the new run asks.
    showing('visible')
    resume()
    await atMs(host, 500)
    expect(host.starts()).toEqual(seconds(0, 0.5, 0.5))
    expect(stateOf(book, SESSION_MAIN)).toBe('bound')
  })
})
