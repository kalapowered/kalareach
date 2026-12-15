import { act, cleanup, fireEvent, renderHook } from '@testing-library/react'
import { afterEach, beforeEach, expect, it, vi } from 'vitest'

import { fakeHost } from '../src/host/fake'
import { useDescriptions } from '../src/model/describe'

let visibility: DocumentVisibilityState

beforeEach(() => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'Date'] })
  visibility = 'visible'
  vi.spyOn(document, 'visibilityState', 'get').mockImplementation(() => visibility)
})

afterEach(() => {
  cleanup()
  vi.restoreAllMocks()
  vi.useRealTimers()
})

async function show(state: 'hidden' | 'visible') {
  visibility = state
  fireEvent(document, new Event('visibilitychange'))
  await act(async () => {
    await vi.advanceTimersByTimeAsync(0)
  })
}

it('recovers a missed wake when the old read fails without rereading the other session', async () => {
  const { port, controls } = fakeHost()
  const slow = controls.addWorkingSession()
  const other = controls.addShellSession()
  controls.describe(other, { source: 'pinned', title: 'Notes' })
  let fail: () => void = () => {
    throw new Error('The first read did not start.')
  }
  const read = vi.spyOn(port, 'sessionDescribe').mockImplementationOnce(
    () => new Promise<never>((_, reject) => {
      fail = () => reject(new Error('The old read failed.'))
    })
  )
  const { result } = renderHook(() => useDescriptions(port, [slow, other], 'sessions'))
  await act(async () => {
    await vi.advanceTimersByTimeAsync(0)
  })
  await show('hidden')
  expect(result.current.get(other)?.title).toBe('Notes')
  controls.describe(slow, { source: 'generated', title: 'Checks', activity_text: 'Checks the installer' })
  await show('visible')
  expect(read.mock.calls.map(([params]) => params.session_id)).toEqual([slow, other, other])
  await act(async () => fail())
  expect(read.mock.calls.map(([params]) => params.session_id)).toEqual([slow, other, other, slow])
  expect(result.current.get(slow)?.activity_text).toBe('Checks the installer')
  expect(result.current.get(other)?.title).toBe('Notes')
})

it('does not requeue a failed wake refresh and keeps the title until the next round', async () => {
  const { port, controls } = fakeHost()
  const id = controls.addWorkingSession()
  controls.describe(id, { source: 'generated', title: 'Archive', activity_text: 'Packing files' })
  const read = vi.spyOn(port, 'sessionDescribe')
  const { result, rerender } = renderHook((list: number) => useDescriptions(port, [id], list), { initialProps: 1 })
  await act(async () => {
    await vi.advanceTimersByTimeAsync(0)
  })
  expect(result.current.get(id)?.activity_text).toBe('Packing files')
  const held = controls.hold('sessionDescribe')
  rerender(2)
  expect(held.count).toBe(1)
  await show('hidden')
  controls.describe(id, { activity_text: 'Checking files' })
  await show('visible')
  read.mockRejectedValueOnce(new Error('The refresh failed.'))
  await act(async () => held.release())
  expect(read).toHaveBeenCalledTimes(3)
  expect(result.current.get(id)).toMatchObject({ title: 'Archive', source: 'generated', activity_text: null })
  await act(async () => {
    await vi.advanceTimersByTimeAsync(30_000)
  })
  expect(read).toHaveBeenCalledTimes(4)
  expect(result.current.get(id)?.activity_text).toBe('Checking files')
})

it('refreshes only the rows still visible when all four slots were busy at sleep', async () => {
  const { port, controls } = fakeHost()
  const ids = Array.from({ length: 6 }, () => controls.addShellSession())
  const held = controls.hold('sessionDescribe')
  const { rerender } = renderHook((shown: string[]) => useDescriptions(port, shown, 'sessions'), { initialProps: ids })
  expect(controls.described).toEqual(ids.slice(0, 4))
  await show('hidden')
  // The fourth row was in flight and the fifth was still in the queue. Both leave the screen.
  const visible = [ids[0], ids[1], ids[2], ids[5]]
  rerender(visible)
  await show('visible')
  expect(held.count).toBe(4)
  await act(async () => held.answer(3))
  expect(controls.described.slice(4)).toEqual([ids[5]])
  await act(async () => held.release())
  expect(controls.described.slice(4).sort()).toEqual([...visible].sort())
})

it('defers a queued row that scrolls away until it returns', async () => {
  const { port, controls } = fakeHost()
  const ids = Array.from({ length: 5 }, () => controls.addShellSession())
  const held = controls.hold('sessionDescribe')
  const { rerender } = renderHook((shown: string[]) => useDescriptions(port, shown, 'sessions'), { initialProps: ids })
  rerender(ids.slice(0, 4))
  await act(async () => held.answer(0))
  expect(held.count).toBe(4)
  rerender(ids)
  expect(controls.described).toEqual(ids)
  await act(async () => held.release())
})

for (const state of ['hidden', 'visible'] as const) {
  it(`recovers after a second sleep when the retry settles while ${state}`, async () => {
    const { port, controls } = fakeHost()
    const id = controls.addWorkingSession()
    const held = controls.hold('sessionDescribe')
    const { result } = renderHook(() => useDescriptions(port, [id], id))
    await show('hidden')
    await show('visible')
    await act(async () => held.answer(0))
    expect(held.count).toBe(2)
    await show('hidden')
    controls.describe(id, { source: 'generated', title: 'Archive', activity_text: 'Checking files' })
    if (state === 'visible') await show('visible')
    await act(async () => held.answer(1))
    expect(result.current.has(id)).toBe(false)
    expect(held.count).toBe(2)
    if (state === 'hidden') {
      await show('visible')
    } else {
      await act(async () => {
        await vi.advanceTimersByTimeAsync(30_000)
      })
    }
    expect(held.count).toBe(3)
    await act(async () => held.release())
    expect(port.connectionLatest()).toBeNull()
    expect(result.current.get(id)?.activity_text).toBe('Checking files')
  })
}

it('rejects a wake reply that names another session', async () => {
  const { port, controls } = fakeHost()
  const id = controls.addWorkingSession()
  const held = controls.hold('sessionDescribe')
  const { result } = renderHook(() => useDescriptions(port, [id], id))
  await show('hidden')
  controls.describe(id, { session_id: controls.addShellSession(), title: 'Other', source: 'pinned' })
  await show('visible')
  await act(async () => held.release())
  expect(controls.described).toEqual([id, id])
  expect(result.current.size).toBe(0)
})

it('releases all four slots on hidden success and rejection without publishing the old answer', async () => {
  const { port, controls } = fakeHost()
  // The host rejects the unknown session. Its other three answers arrive in the same turn.
  const missing = '00000000-0000-4000-8000-000000000000'
  const active = controls.addWorkingSession()
  const ids = [missing, active, ...Array.from({ length: 3 }, () => controls.addShellSession())]
  controls.describe(active, { source: 'generated', title: 'Archive', activity_text: 'Packing files' })
  const read = vi.spyOn(port, 'sessionDescribe')
  const old = controls.hold('sessionDescribe')
  const { result } = renderHook(() => useDescriptions(port, ids, 'sessions'))
  expect(old.count).toBe(4)
  expect(controls.described).toEqual(ids.slice(1, 4))
  await show('hidden')
  controls.describe(active, { activity_text: 'Checking files' })
  await act(async () => {
    old.release()
    await vi.advanceTimersByTimeAsync(0)
  })
  expect(result.current.size).toBe(0)
  expect(read).toHaveBeenCalledTimes(4)

  const next = controls.hold('sessionDescribe')
  await show('visible')
  expect(next.count).toBe(4)
  expect(result.current.has(active)).toBe(false)
  await act(async () => next.answer(0))
  expect(next.count, 'the rejected read freed a slot for the fifth row').toBe(5)
  await act(async () => next.release())
  expect(read.mock.calls.slice(4).map(([params]) => params.session_id)).toEqual(ids)
  expect(result.current.has(missing)).toBe(false)
  expect(result.current.size).toBe(4)
  expect(result.current.get(active)?.activity_text).toBe('Checking files')
})
