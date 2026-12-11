/**
 * The wait that a read of the launch surface makes for the close of a terminal view, whose link may still hold the
 * input until the close ends: for one cadence at most, and for each close once.
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import { closeWaiter, LAUNCH_SURFACE_CADENCE_MS } from '../src/app/launch-surface'

beforeEach(() => {
  vi.useFakeTimers()
})

afterEach(() => {
  vi.useRealTimers()
})

/** The close of a view that still holds the input: held until the case ends it, or fails it with the lease left. */
function heldClose() {
  let end: () => void = () => undefined
  let fail: (why: Error) => void = () => undefined
  const closing = new Promise<void>((resolve, reject) => {
    end = resolve
    fail = reject
  })
  return { closing, end, fail }
}

/** A read's wait for `closing`, and whether it has ended. */
function waiting(wait: (closing: Promise<void>) => Promise<void>, closing: Promise<void>) {
  const state = { ended: false }
  void wait(closing).then(() => {
    state.ended = true
  })
  return state
}

describe('the wait for the close of a terminal view that holds the input', () => {
  it('does_not_open_the_read_inside_the_bound_while_the_close_is_held', async () => {
    const view = heldClose()
    const read = waiting(closeWaiter(), view.closing)
    await vi.advanceTimersByTimeAsync(LAUNCH_SURFACE_CADENCE_MS - 1)
    expect(read.ended).toBe(false)
  })

  it('opens_the_read_at_the_bound_though_the_close_is_still_held', async () => {
    const view = heldClose()
    const read = waiting(closeWaiter(), view.closing)
    await vi.advanceTimersByTimeAsync(LAUNCH_SURFACE_CADENCE_MS - 1)
    expect(read.ended).toBe(false)
    await vi.advanceTimersByTimeAsync(1)
    expect(read.ended).toBe(true)
  })

  it('does_not_delay_the_second_read_for_the_same_close_and_adds_no_timer', async () => {
    const wait = closeWaiter()
    const view = heldClose()
    const first = waiting(wait, view.closing)
    await vi.advanceTimersByTimeAsync(LAUNCH_SURFACE_CADENCE_MS)
    expect(first.ended).toBe(true)
    const second = waiting(wait, view.closing)
    await vi.advanceTimersByTimeAsync(0)
    expect(second.ended).toBe(true)
    expect(vi.getTimerCount()).toBe(0)
  })

  it('opens_the_read_at_once_where_the_close_fails_and_leaves_the_lease_and_does_not_wait_again', async () => {
    const wait = closeWaiter()
    const view = heldClose()
    const first = waiting(wait, view.closing)
    view.fail(new Error('The close failed.'))
    await vi.advanceTimersByTimeAsync(0)
    expect(first.ended).toBe(true)
    const second = waiting(wait, view.closing)
    await vi.advanceTimersByTimeAsync(0)
    expect(second.ended).toBe(true)
  })

  it('waits_again_for_a_newer_close_that_is_held', async () => {
    const wait = closeWaiter()
    const older = heldClose()
    const first = waiting(wait, older.closing)
    await vi.advanceTimersByTimeAsync(LAUNCH_SURFACE_CADENCE_MS)
    expect(first.ended).toBe(true)
    const newer = heldClose()
    const second = waiting(wait, newer.closing)
    await vi.advanceTimersByTimeAsync(LAUNCH_SURFACE_CADENCE_MS - 1)
    expect(second.ended).toBe(false)
    newer.end()
    await vi.advanceTimersByTimeAsync(0)
    expect(second.ended).toBe(true)
  })
})
