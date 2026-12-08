/**
 * The watch of the answers' places runs only while the sheet is open: while it is shut no frame is
 * pending and none is asked for, and each opening starts it again with no place stored, so it sees a
 * movement of an answer after a reopen. The page has no layout, so the case gives it one rectangle for
 * the page and one for the answer, and counts the frame requests that the watch makes.
 */

import { cleanup, render } from '@testing-library/react'
import { useEffect, useRef, type ReactNode } from 'react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import { ANSWERS_SETTLE_MS } from '../../src/mobile/needs-you/settle'
import { useAnswerWatch } from '../../src/mobile/needs-you/watch'

afterEach(() => {
  cleanup()
  vi.restoreAllMocks()
  vi.unstubAllGlobals()
})

/** The frame requests of the page, counted: each stands until it runs or is cancelled. */
function countedFrames() {
  let last = 0
  let asked = 0
  const pending = new Map<number, FrameRequestCallback>()
  vi.stubGlobal('requestAnimationFrame', (callback: FrameRequestCallback): number => {
    last += 1
    asked += 1
    pending.set(last, callback)
    return last
  })
  vi.stubGlobal('cancelAnimationFrame', (id: number): void => {
    pending.delete(id)
  })
  return {
    pending: () => pending.size,
    asked: () => asked,
    /** Runs the callbacks that stand now, at this time; each of them asks for the next frame. */
    run: (time: number): void => {
      const standing = Array.from(pending.values())
      pending.clear()
      for (const callback of standing) callback(time)
    }
  }
}

/** A rectangle whose top is `top`, the size of an answer on a phone. */
function rectAt(top: number): DOMRect {
  return {
    left: 24,
    top,
    right: 366,
    bottom: top + 44,
    width: 342,
    height: 44,
    x: 24,
    y: top,
    toJSON: () => ({})
  }
}

/** What the probe's watch says of a press: kept here for the case to ask. */
const asking: { quiet: ((began: number, answer: string) => boolean) | null } = { quiet: null }

function Probe({ open }: { readonly open: boolean }): ReactNode {
  const host = useRef<HTMLDivElement | null>(null)
  const { quiet } = useAnswerWatch(host, open)
  useEffect(() => {
    asking.quiet = quiet
  }, [quiet])
  return (
    <div className="sheet">
      <div ref={host}>
        <button type="button" data-option="accept">
          Allow once
        </button>
      </div>
    </div>
  )
}

beforeEach(() => {
  asking.quiet = null
  // The page has a layout to read: it has a width.
  vi.spyOn(document.documentElement, 'getBoundingClientRect').mockReturnValue({ ...rectAt(0), width: 390 })
})

describe('the watch of the answers while the sheet is shut', () => {
  it('has no frame pending and asks for none after the close, and sees a movement again after a reopen', () => {
    const frames = countedFrames()
    const top = { current: 700 }
    const view = render(<Probe open />)
    const control = view.container.querySelector<HTMLElement>('[data-option]')
    if (control === null) throw new Error('the probe draws no answer')
    vi.spyOn(control, 'getBoundingClientRect').mockImplementation(() => rectAt(top.current))
    expect(frames.pending(), 'an open sheet asks for its frames').toBe(1)
    frames.run(0)
    expect(frames.pending(), 'each frame asks for the next while the sheet is open').toBe(1)

    view.rerender(<Probe open={false} />)
    expect(frames.pending(), 'no callback of the watch is pending after the close').toBe(0)
    const askedAtClose = frames.asked()
    for (const time of [1000, 2000, 3000]) frames.run(time)
    expect(frames.asked(), 'no frame is asked for while the sheet is shut').toBe(askedAtClose)

    // The answer is somewhere else when the sheet opens again: the first frame stores that place.
    top.current = 650
    view.rerender(<Probe open />)
    expect(frames.pending(), 'an opening asks for its frames again').toBe(1)
    frames.run(6000)
    top.current = 600
    frames.run(6016)
    const quiet = asking.quiet
    if (quiet === null) throw new Error('the probe has no watch')
    expect(quiet(6016 + ANSWERS_SETTLE_MS - 1, 'accept'), 'a press inside the time after the movement sends nothing').toBe(false)
    expect(quiet(6016 + ANSWERS_SETTLE_MS, 'accept'), 'a press a whole time after the movement is taken').toBe(true)
  })
})
