/**
 * Whether the host serves a conversation in the session a screen shows.
 *
 * The record is folded from events that name the opening they were asked under: an answer of
 * `served` latches, an answer of nothing (a refusal, a failure, the bound) leaves the value where it
 * was and settles, and an event of another opening changes nothing. The hook reads on a clock that
 * only the test moves, so what a case counts are the hook's own calls, at stated milliseconds.
 */

import { act, cleanup, renderHook } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { createElement, type ReactNode } from 'react'

import { AppProvider } from '../../src/app/state'
import { fakeHost, type FakeHostControls } from '../../src/host/fake'
import type { HostPort } from '../../src/host/port'
import { foldServed, NOTHING_SERVED, type ServedRecord } from '../../src/mobile/session/served'
import {
  SERVED_FAST_READS,
  SERVED_STEADY_MS,
  useServed,
  type ServedGate
} from '../../src/mobile/session/use-served'

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const FAST_MS = 1_500
const BOUND_MS = 2_000

const opened = (opening: string): ServedRecord => foldServed(NOTHING_SERVED, { kind: 'opening', opening })

describe('the record of the host’s conversation service', () => {
  it('drops an event of another opening', () => {
    const record = opened('one')
    const next = foldServed(record, { kind: 'answer', opening: 'two', state: 'served' })
    expect(next).toEqual(record)
  })

  it('never takes `served` back, whatever answers later', () => {
    let record = opened('one')
    record = foldServed(record, { kind: 'answer', opening: 'one', state: 'served' })
    record = foldServed(record, { kind: 'answer', opening: 'one', state: 'absent' })
    record = foldServed(record, { kind: 'none', opening: 'one' })
    expect(record.served).toBe('served')
  })

  it('allows `absent` and then `served`', () => {
    let record = opened('one')
    record = foldServed(record, { kind: 'answer', opening: 'one', state: 'absent' })
    expect(record.served).toBe('absent')
    record = foldServed(record, { kind: 'answer', opening: 'one', state: 'served' })
    expect(record.served).toBe('served')
  })

  it('takes a refusal, a failure and the bound as no answer: the value stays unknown and the opening settles', () => {
    const none = foldServed(opened('one'), { kind: 'none', opening: 'one' })
    const bound = foldServed(opened('one'), { kind: 'bound', opening: 'one' })
    expect([none.served, none.settled, none.waited]).toEqual(['unknown', true, false])
    expect([bound.served, bound.settled, bound.waited]).toEqual(['unknown', true, true])
  })

  it('keeps an answer across a new opening and settles again only on that opening’s own event', () => {
    let record = opened('one')
    record = foldServed(record, { kind: 'answer', opening: 'one', state: 'served' })
    record = foldServed(record, { kind: 'opening', opening: 'two' })
    expect([record.served, record.settled, record.opening]).toEqual(['served', false, 'two'])
  })
})

type Way = 'served' | 'absent' | 'refuse' | 'fail' | 'hang'

interface Call {
  readonly at: number
  readonly opening: string | undefined
}

interface Scripted {
  readonly port: HostPort
  /** The host's own controls: the connection is lost and restored through them, as the screen hears it. */
  readonly controls: FakeHostControls
  readonly calls: Call[]
  /** The answers of the calls that wait, to settle by hand, oldest first. */
  readonly held: ((state: 'absent' | 'served') => void)[]
}

/** A host whose read of the conversation service follows `script`, by the number of the call. */
function scriptedHost(script: (nth: number) => Way): Scripted {
  const base = fakeHost()
  const begun = Date.now()
  const calls: Call[] = []
  const held: ((state: 'absent' | 'served') => void)[] = []
  const port: HostPort = {
    ...base.port,
    sessionConversation: (_sessionId, opening) => {
      const nth = calls.length
      calls.push({ at: Date.now() - begun, opening })
      const way = script(nth)
      if (way === 'served' || way === 'absent') return Promise.resolve({ state: way })
      if (way === 'refuse') {
        return Promise.reject({ code: 'PERMISSION_DENIED', message: 'Not allowed.', user_action: 'none' })
      }
      if (way === 'fail') {
        return Promise.reject({ code: 'UNAVAILABLE', message: 'The host did not answer.', user_action: 'retry' })
      }
      return new Promise<{ readonly state: 'absent' | 'served' }>((resolve) => {
        held.push((state) => {
          resolve({ state })
        })
      })
    }
  }
  return { port, controls: base.controls, calls, held }
}

interface Props {
  readonly gate: ServedGate
  readonly signature: string
}

const gate = (token: string | null): ServedGate => ({ token, running: token !== null, over: false })

function mount(host: Scripted, initial: Props) {
  const wrapper = ({ children }: { readonly children: ReactNode }): ReactNode =>
    createElement(AppProvider, { port: host.port, children })
  return renderHook(
    (props: Props) =>
      useServed(SESSION, props.gate, props.signature, {
        boundMs: BOUND_MS,
        fastMs: FAST_MS,
        steadyMs: SERVED_STEADY_MS
      }),
    { initialProps: initial, wrapper }
  )
}

/** Moves the clock `ms` on, and lets every answer on the way run to its end. */
async function advance(ms: number): Promise<void> {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(ms)
    for (let turn = 0; turn < 60; turn += 1) await Promise.resolve()
  })
}

beforeEach(() => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'setInterval', 'clearInterval', 'Date'] })
})

afterEach(() => {
  cleanup()
  vi.restoreAllMocks()
  vi.useRealTimers()
})

describe('the read of the host’s conversation service', () => {
  it('reads at once, then every 1.5 s for twenty reads, then every 15 s, while the host says absent', async () => {
    const host = scriptedHost(() => 'absent')
    mount(host, { gate: gate('one'), signature: 'a' })
    await advance(0)
    expect(host.calls.map((call) => call.at)).toEqual([0])
    await advance(FAST_MS * (SERVED_FAST_READS - 1))
    expect(host.calls).toHaveLength(SERVED_FAST_READS)
    await advance(SERVED_STEADY_MS - 1)
    expect(host.calls).toHaveLength(SERVED_FAST_READS)
    await advance(1)
    expect(host.calls).toHaveLength(SERVED_FAST_READS + 1)
    expect(host.calls.at(-1)?.opening).toBe('one')
  })

  it('stops reading once the host has said served', async () => {
    const host = scriptedHost((nth) => (nth < 2 ? 'absent' : 'served'))
    const view = mount(host, { gate: gate('one'), signature: 'a' })
    await advance(FAST_MS * 2)
    expect(host.calls).toHaveLength(3)
    expect(view.result.current.served).toBe('served')
    await advance(SERVED_STEADY_MS * 4)
    expect(host.calls).toHaveLength(3)
  })

  it('settles on a refusal and a failure with the value still unknown, and reads again at the steady pace', async () => {
    const host = scriptedHost((nth) => (nth === 0 ? 'refuse' : nth === 1 ? 'fail' : 'absent'))
    const view = mount(host, { gate: gate('one'), signature: 'a' })
    await advance(0)
    expect([view.result.current.served, view.result.current.settled]).toEqual(['unknown', true])
    await advance(SERVED_STEADY_MS - 1)
    expect(host.calls).toHaveLength(1)
    await advance(1)
    expect(host.calls).toHaveLength(2)
    expect(view.result.current.served).toBe('unknown')
    await advance(SERVED_STEADY_MS)
    expect(host.calls).toHaveLength(3)
    expect(view.result.current.served).toBe('absent')
  })

  it('settles when a read stays silent past its bound, never as absent, and has waited', async () => {
    const host = scriptedHost(() => 'hang')
    const view = mount(host, { gate: gate('one'), signature: 'a' })
    await advance(BOUND_MS - 1)
    expect([view.result.current.served, view.result.current.settled, view.result.current.waited]).toEqual([
      'unknown',
      false,
      false
    ])
    await advance(1)
    expect([view.result.current.served, view.result.current.settled, view.result.current.waited]).toEqual([
      'unknown',
      true,
      true
    ])
  })

  it('drops the answer of a read made under an opening that was replaced', async () => {
    const host = scriptedHost(() => 'hang')
    const view = mount(host, { gate: gate('one'), signature: 'a' })
    await advance(0)
    view.rerender({ gate: gate('two'), signature: 'a' })
    await advance(0)
    expect(host.calls.map((call) => call.opening)).toEqual(['one', 'two'])
    await act(async () => {
      host.held[0]?.('served')
      for (let turn = 0; turn < 20; turn += 1) await Promise.resolve()
    })
    expect(view.result.current.served).toBe('unknown')
    await act(async () => {
      host.held[1]?.('served')
      for (let turn = 0; turn < 20; turn += 1) await Promise.resolve()
    })
    expect(view.result.current.served).toBe('served')
  })

  it('reads nothing while the opening is not open, and settles at once where it is over', async () => {
    const host = scriptedHost(() => 'absent')
    const waiting = mount(host, { gate: { token: 'one', running: false, over: false }, signature: 'a' })
    await advance(SERVED_STEADY_MS)
    expect(host.calls).toHaveLength(0)
    expect(waiting.result.current.settled).toBe(false)
    const over = mount(host, { gate: { token: 'two', running: false, over: true }, signature: 'a' })
    await advance(0)
    expect(host.calls).toHaveLength(0)
    expect([over.result.current.served, over.result.current.settled]).toEqual(['unknown', true])
  })

  it('starts the fast pace again when the session’s live instance or binding changes', async () => {
    const host = scriptedHost(() => 'absent')
    const view = mount(host, { gate: gate('one'), signature: 'instance-1:1' })
    await advance(FAST_MS * (SERVED_FAST_READS - 1))
    expect(host.calls).toHaveLength(SERVED_FAST_READS)
    view.rerender({ gate: gate('one'), signature: 'instance-2:1' })
    await advance(0)
    expect(host.calls).toHaveLength(SERVED_FAST_READS + 1)
    await advance(FAST_MS)
    expect(host.calls).toHaveLength(SERVED_FAST_READS + 2)
  })

  it('reads once when contact is restored after the fast reads are spent, and is back at the fast pace', async () => {
    const host = scriptedHost(() => 'absent')
    mount(host, { gate: gate('one'), signature: 'a' })
    await advance(FAST_MS * (SERVED_FAST_READS - 1))
    expect(host.calls).toHaveLength(SERVED_FAST_READS)
    // The fast reads are spent: a fast pace later there is no read yet, for the steady pace is 15 s.
    await advance(FAST_MS)
    expect(host.calls, 'reads once the fast reads are spent, a fast pace on').toHaveLength(SERVED_FAST_READS)
    // The loss of contact reads nothing: it is the contact restored that does.
    await act(async () => {
      host.controls.setConnected(false)
      await Promise.resolve()
    })
    await advance(0)
    expect(host.calls, 'reads at the loss of contact').toHaveLength(SERVED_FAST_READS)
    await act(async () => {
      host.controls.setConnected(true)
      await Promise.resolve()
    })
    await advance(0)
    expect(host.calls, 'reads at once when contact is restored').toHaveLength(SERVED_FAST_READS + 1)
    await advance(FAST_MS - 1)
    expect(host.calls, 'reads before the fast pace after contact was restored').toHaveLength(SERVED_FAST_READS + 1)
    await advance(1)
    expect(host.calls, 'reads at the fast pace after contact was restored').toHaveLength(SERVED_FAST_READS + 2)
  })

  it('reads once when the page is shown again after the fast reads are spent, and is back at the fast pace', async () => {
    const host = scriptedHost(() => 'absent')
    mount(host, { gate: gate('one'), signature: 'a' })
    await advance(FAST_MS * (SERVED_FAST_READS - 1))
    expect(host.calls).toHaveLength(SERVED_FAST_READS)
    await advance(FAST_MS)
    expect(host.calls, 'reads once the fast reads are spent, a fast pace on').toHaveLength(SERVED_FAST_READS)
    // The page goes to the background and a steady pace passes: a hidden page reads nothing.
    const visibility = vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('hidden')
    await act(async () => {
      document.dispatchEvent(new Event('visibilitychange'))
      await Promise.resolve()
    })
    await advance(SERVED_STEADY_MS)
    expect(host.calls, 'reads while the page is hidden').toHaveLength(SERVED_FAST_READS)
    visibility.mockReturnValue('visible')
    await act(async () => {
      document.dispatchEvent(new Event('visibilitychange'))
      await Promise.resolve()
    })
    await advance(0)
    expect(host.calls, 'reads at once when the page is shown again').toHaveLength(SERVED_FAST_READS + 1)
    await advance(FAST_MS - 1)
    expect(host.calls, 'reads before the fast pace after the page was shown again').toHaveLength(SERVED_FAST_READS + 1)
    await advance(1)
    expect(host.calls, 'reads at the fast pace after the page was shown again').toHaveLength(SERVED_FAST_READS + 2)
  })
})
