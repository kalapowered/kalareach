import { act, renderHook, waitFor } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'

import { AppProvider, useApp } from '../src/app/state'
import { Sheet } from '../src/components/ui'
import { fakeHost } from '../src/host/fake'
import type { ConfirmationRequest, OwnerView } from '../src/host/port'
import { ConfirmationStore } from '../src/pairing/confirmationStore'

function request(reference: string): ConfirmationRequest {
  return {
    reference, host_name: 'studio', title: 'Add a device', detail: null, value: null,
    facts: [], notice: null, statement: null, placement: null, reading: null,
    expires_at_ms: Date.now() + 1000, checkable: true
  }
}

function setup() {
  vi.useFakeTimers()
  const { port, controls } = fakeHost()
  const actions: (() => boolean)[] = []
  const callbacks: ((view: OwnerView) => void)[] = []
  vi.spyOn(port, 'onConfirmations').mockImplementation((listen) => {
    callbacks.push(listen)
    return Promise.resolve(() => undefined)
  })
  const store = new ConfirmationStore(port, (_arrived, _waiting, review) => actions.push(review))
  const watch = () => store.subscribe(() => undefined)
  const stop = watch()
  const publish = (...requests: ConfirmationRequest[]) => {
    callbacks.at(-1)!({ ceremony: 'touch_id', hosts_known: true, requests })
  }
  const first = request('first')
  publish(first)
  return { store, actions, first, publish, stop, watch, callbacks, controls }
}

afterEach(() => {
  vi.useRealTimers()
  vi.restoreAllMocks()
})

describe('Review of an owner confirmation', () => {
  it('rejects the previous target even when its request still waits', () => {
    const { store, actions, publish, first, controls } = setup()
    const second = request('second')
    publish(first, second)
    expect(actions[0]()).toBe(false)
    expect(store.current().focusing).toBeNull()
    publish(first, { ...second })
    expect(actions).toHaveLength(2)
    expect(actions[1]()).toBe(true)
    expect(store.takeFocus(first)).toBe(false)
    expect(store.takeFocus(second)).toBe(true)
    expect(store.takeFocus(second)).toBe(false)
    expect(actions[1]()).toBe(false)
    expect(controls.reviewed).toEqual([])
  })

  it('rejects a returned reference and does not announce it again', () => {
    const { store, actions, publish, first } = setup()
    publish()
    publish(first)
    expect(actions).toHaveLength(1)
    expect(actions[0]()).toBe(false)
    expect(store.current().focusing).toBeNull()
  })

  it('rejects a stale watch and its updates', () => {
    const { store, actions, publish, first, watch, stop, callbacks } = setup()
    stop()
    watch()
    publish(first)
    callbacks[0]({ ceremony: 'touch_id', hosts_known: true, requests: [request('stale')] })
    expect(store.current().shown).toEqual([first])
    expect(actions[0]()).toBe(false)
    expect(actions).toHaveLength(1)
  })

  it('checks the deadline at the press and again before focus, even with timers suspended', () => {
    const { store, actions, publish, first } = setup()
    vi.setSystemTime(first.expires_at_ms)
    expect(actions[0]()).toBe(false)
    const second = request('second')
    publish(second)
    expect(actions[1]()).toBe(true)
    vi.setSystemTime(second.expires_at_ms)
    expect(store.takeFocus(second)).toBe(false)
    expect(store.current().focusing).toBeNull()
  })

  it.each(['expiry', 'withdrawal', 'replacement', 'leaving', 'disconnect'])(
    'forgets pending focus on %s',
    (reason) => {
      const { store, actions, first, publish, stop } = setup()
      expect(actions[0]()).toBe(true)
      expect(store.current().focusing).toBe(first)
      if (reason === 'expiry') vi.advanceTimersByTime(1000)
      if (reason === 'withdrawal') publish()
      if (reason === 'replacement') publish(request('second'))
      if (reason === 'leaving') store.cancelFocus()
      if (reason === 'disconnect') stop()
      expect(store.current().focusing).toBeNull()
      publish(first)
      expect(store.takeFocus(first)).toBe(false)
    }
  )
})

it.each(['held', 'withdrawn', 'live'])('checks the %s request before closing any sheet or changing place', async (state) => {
  const { port, controls } = fakeHost()
  const close = vi.fn()
  const { result } = renderHook(useApp, {
    wrapper: ({ children }) => (
      <AppProvider port={port} initialPlace={{ view: 'sessions' }}>
        {children}
        <Sheet open title="Settings" closeLabel="Close settings" onClose={close}>Settings</Sheet>
        <Sheet open held={state === 'held'} title="Actions" closeLabel="Close actions" onClose={close}>Actions</Sheet>
      </AppProvider>
    )
  })
  const store = result.current.confirmations
  const stop = store.subscribe(() => undefined)
  try {
    const first = { ...request('first'), expires_at_ms: Date.now() + 60_000 }
    controls.setConfirmations({ ceremony: 'touch_id', requests: [first] })
    await waitFor(() => expect(result.current.toast?.action).toBeDefined())
    const review = result.current.toast!.action!.act
    act(() => {
      if (state === 'withdrawn') controls.setConfirmations({ ceremony: 'touch_id', requests: [] })
      review()
    })
    expect(controls.reviewed, 'Review must not answer').toEqual([])
    expect(close).toHaveBeenCalledTimes(state === 'live' ? 2 : 0)
    expect(result.current.place.view).toBe(state === 'live' ? 'attention' : 'sessions')
    expect(store.current().focusing).toEqual(state === 'live' ? first : null)
    act(() => result.current.go({ view: 'sessions' }))
    expect(store.current().focusing).toBeNull()
  } finally {
    stop()
  }
})
