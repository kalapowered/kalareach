/**
 * What a sheet's motion does on frames that each case hands out itself and on a fake timer.
 *
 * No case waits on a real timer or on a real frame. A case that moves a sheet gives out the frames
 * one at a time, with the time each carries, and moves the fake clock by the milliseconds it names.
 */

import { act, cleanup, render, screen } from '@testing-library/react'
import type { ReactNode } from 'react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import { Sheet } from '../src/components/ui'
import { SHEET_SPRING, stepSpring } from '../src/motion'

interface Frame {
  readonly call: (time: number) => void
  ran: boolean
  cancelled: boolean
}

let frames: Frame[] = []
let quiet = 0

beforeEach(() => {
  frames = []
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
  quiet = vi.getTimerCount()
  vi.stubGlobal('requestAnimationFrame', (callback: FrameRequestCallback): number => {
    const frame: Frame = {
      call: (time) => {
        frame.ran = true
        callback(time)
      },
      ran: false,
      cancelled: false
    }
    frames.push(frame)
    return frames.length
  })
  vi.stubGlobal('cancelAnimationFrame', (handle: number): void => {
    const frame = frames[handle - 1]
    if (frame) frame.cancelled = true
  })
})

afterEach(() => {
  cleanup()
  vi.useRealTimers()
  vi.unstubAllGlobals()
})

const onClose = vi.fn()

function Page({ open }: { readonly open: boolean }): ReactNode {
  return (
    <>
      <button type="button">Opener</button>
      <Sheet open={open} title="A sheet" closeLabel="Close the sheet" onClose={onClose}>
        <p>The sheet’s body.</p>
      </Sheet>
    </>
  )
}

/** The frame that the sheet's spring asked for and has not had, or none. */
function waiting(): Frame[] {
  return frames.filter((candidate) => !candidate.ran && !candidate.cancelled)
}

/** Hands out the frame that the sheet's spring asked for, with the time it carries. */
function give(time: number): void {
  const frame = waiting()[0]
  expect(frame, `a frame to give out at ${time}`).toBeDefined()
  act(() => {
    frame?.call(time)
  })
}

/** Moves the fake clock. */
function pass(milliseconds: number): void {
  act(() => {
    vi.advanceTimersByTime(milliseconds)
  })
}

/** Where the sheet is drawn, in pixels from where it sits. */
function drawnAt(sheet: HTMLElement): number {
  return Number(/^translate3d\(0, (-?[\d.e+-]+)px, 0\)$/.exec(sheet.style.transform)?.[1])
}

/** A pointer event at a height, with the time it happened. */
function gesture(type: string, clientY: number, timeStamp: number): PointerEvent {
  const event = new PointerEvent(type, { bubbles: true, clientY })
  Object.defineProperty(event, 'timeStamp', { value: timeStamp })
  return event
}

/** Opens the sheet with the focus on the opener, and gives it the two frames that bring it to rest. */
function openAtRest() {
  const { rerender, unmount } = render(<Page open={false} />)
  const opener = screen.getByRole('button', { name: 'Opener' })
  opener.focus()
  rerender(<Page open />)
  const sheet = screen.getByTestId('sheet')
  give(0)
  give(1_000)
  expect(sheet).toHaveAttribute('data-presentation', 'here')
  expect(vi.getTimerCount()).toBe(quiet)
  return { rerender, unmount, sheet, opener }
}

describe('a sheet that is closed and opened again while it leaves', () => {
  it('goes on from the velocity the leave had, and holds one timer, the new motion’s', () => {
    const { rerender, sheet } = openAtRest()
    rerender(<Page open={false} />)
    expect(vi.getTimerCount()).toBe(quiet + 1)
    give(2_000)
    give(2_100)
    const leaving = stepSpring({ value: 0, velocity: 0 }, 400, SHEET_SPRING, 0.1)
    expect(drawnAt(sheet)).toBeCloseTo(leaving.value, 6)
    pass(500)

    rerender(<Page open />)
    expect(vi.getTimerCount()).toBe(quiet + 1)
    give(3_000)
    give(3_050)
    const arriving = stepSpring(leaving, 0, SHEET_SPRING, 0.05)
    expect(drawnAt(sheet)).toBeCloseTo(arriving.value, 6)

    pass(540)
    expect(screen.getByTestId('sheet')).toBe(sheet)
    expect(sheet).toHaveAttribute('data-open', 'true')
  })
})

describe('a sheet that leaves and is given no frame', () => {
  it('is in the page at 1,039 ms, gone at 1,040 ms, and the focus is back on the opener', () => {
    const { rerender, opener } = openAtRest()
    rerender(<Page open={false} />)
    expect(screen.getByTestId('sheet')).toHaveAttribute('data-open', 'false')

    pass(1_039)
    expect(screen.queryByTestId('sheet')).not.toBeNull()
    pass(1)
    expect(screen.queryByTestId('sheet')).toBeNull()
    expect(opener).toHaveFocus()
  })
})

describe('a sheet under a finger in the middle of its arrival', () => {
  it('returns to rest after a stationary tap on the grip during arrival', () => {
    const { rerender } = render(<Page open={false} />)
    rerender(<Page open />)
    const sheet = screen.getByTestId('sheet')
    const grip = screen.getByTestId('sheet-grip')
    give(0)
    give(64)
    const caught = drawnAt(sheet)
    expect(caught).toBeGreaterThan(0)
    act(() => {
      grip.dispatchEvent(gesture('pointerdown', 300, 1_000))
    })
    pass(250)
    act(() => {
      grip.dispatchEvent(gesture('pointerup', 300, 1_250))
    })
    expect(drawnAt(sheet)).toBe(caught)
    expect(waiting(), 'the interrupted spring resumes').toHaveLength(1)
    give(1_250)
    give(1_314)
    expect(drawnAt(sheet)).toBeLessThan(caught)
    give(2_250)
    expect(drawnAt(sheet)).toBe(0)
    expect(sheet).toHaveAttribute('data-presentation', 'here')
    expect(vi.getTimerCount()).toBe(quiet)
  })

  it('stays as it was and is not moved by the time that passes', () => {
    const { rerender } = render(<Page open={false} />)
    rerender(<Page open />)
    const sheet = screen.getByTestId('sheet')
    give(0)
    give(64)
    expect(sheet).toHaveAttribute('data-presentation', 'arriving')
    const placed = sheet.style.transform

    act(() => {
      screen.getByTestId('sheet-grip').dispatchEvent(gesture('pointerdown', 300, 1_000))
    })
    expect(vi.getTimerCount()).toBe(quiet)
    pass(2_000)
    expect(screen.getByTestId('sheet')).toBe(sheet)
    expect(sheet).toHaveAttribute('data-presentation', 'arriving')
    expect(sheet.style.transform).toBe(placed)
  })
})

describe('a sheet that is taken away from the page while it leaves', () => {
  it('stops its motion, and the frame and the timer it left behind do nothing', () => {
    const errors = vi.spyOn(console, 'error')
    const asked = vi.spyOn(globalThis, 'setTimeout')
    try {
      const { rerender, unmount } = openAtRest()
      const before = asked.mock.calls.length
      rerender(<Page open={false} />)
      const timers = asked.mock.calls.slice(before).filter((call) => call[1] === 1_040)
      expect(timers).toHaveLength(1)
      give(2_000)
      const stale = waiting()
      expect(stale).toHaveLength(1)

      unmount()
      expect(stale[0]?.cancelled).toBe(true)
      expect(vi.getTimerCount()).toBe(quiet)

      errors.mockClear()
      expect(() => {
        act(() => {
          stale[0]?.call(2_100)
          ;(timers[0]?.[0] as () => void)()
        })
      }).not.toThrow()
      expect(errors).not.toHaveBeenCalled()
    } finally {
      asked.mockRestore()
      errors.mockRestore()
    }
  })
})
