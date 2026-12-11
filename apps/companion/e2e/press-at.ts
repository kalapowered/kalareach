/**
 * A press of the mouse at the middle of an element, made only where the press can land.
 *
 * A case that reads an element's box and then presses at its middle presses where the box was, not
 * where it is. A scroll can follow the read (an engine brings a focused control into view after the
 * call that moved focus has returned), and a point below the window is taken by no element: the press
 * does nothing, and the case waits for an answer that cannot come. `pressAtCentre` brings the element
 * into the window, reads its box a frame at a time until two frames that follow each other agree, and
 * asks that the middle lies inside the window and that the element drawn there is the element or
 * inside it. Where one of these does not hold it fails in words that say which, and the mouse does
 * not move.
 */

import type { Locator, Page } from '@playwright/test'

import { PRESENTATION_DEADLINE } from './bounds'

/** How far, in pixels, an edge of two readings may differ and the box still read the same. */
const SAME_WITHIN = 0.5

/** What the last frame read of an element, taken in the page. */
interface Reading {
  /** The middle of the element's box. */
  readonly x: number
  readonly y: number
  /** Whether the box read the same in two frames that follow each other. */
  readonly stood: boolean
  /** How many frames were read, and how long they took, in milliseconds. */
  readonly frames: number
  readonly took: number
  /** The window's size, in pixels. */
  readonly width: number
  readonly height: number
  /** Whether the middle lies inside the window. */
  readonly inside: boolean
  /** What the page draws at the middle, as its tag and class; null where nothing is drawn there. */
  readonly found: string | null
  /** Whether what is drawn at the middle is the element or inside it. */
  readonly lands: boolean
}

/**
 * Moves the mouse to the middle of `target` and presses it down, once the press can land: the element
 * is brought into the window, its box has read the same in two frames that follow each other, the
 * middle lies inside the window, and the element drawn at the middle is `target` or inside it. The
 * caller lifts the mouse. `what` names the element in the words of a failure.
 */
export async function pressAtCentre(page: Page, target: Locator, what: string): Promise<void> {
  const reading = await target.evaluate(
    (element, { within, same }) =>
      new Promise<Reading>((done) => {
        const began = performance.now()
        let before: DOMRect | null = null
        let frames = 0
        const read = (time: number): void => {
          // A no-op where the element is whole in the window; a scroll to the nearest edge where it is not.
          element.scrollIntoView({ block: 'nearest', inline: 'nearest' })
          const now = element.getBoundingClientRect()
          frames += 1
          const stood =
            before !== null &&
            Math.abs(now.left - before.left) <= same &&
            Math.abs(now.top - before.top) <= same &&
            Math.abs(now.width - before.width) <= same &&
            Math.abs(now.height - before.height) <= same
          if (!stood && time - began < within) {
            before = now
            requestAnimationFrame(read)
            return
          }
          const x = now.left + now.width / 2
          const y = now.top + now.height / 2
          const inside = x >= 0 && x < window.innerWidth && y >= 0 && y < window.innerHeight
          const at = inside ? document.elementFromPoint(x, y) : null
          const classes = at?.getAttribute('class')?.trim() ?? ''
          done({
            x,
            y,
            stood,
            frames,
            took: time - began,
            width: window.innerWidth,
            height: window.innerHeight,
            inside,
            found: at === null ? null : at.tagName.toLowerCase() + (classes === '' ? '' : `.${classes.split(/\s+/).join('.')}`),
            lands: at !== null && element.contains(at)
          })
        }
        requestAnimationFrame(read)
      }),
    { within: PRESENTATION_DEADLINE, same: SAME_WITHIN }
  )

  const middle = `x ${reading.x.toFixed(1)}, y ${reading.y.toFixed(1)}`
  const failures: string[] = []
  if (!reading.stood) {
    failures.push(
      `its box was still moving after ${String(reading.frames)} frames in ${reading.took.toFixed(0)} ms (its middle was at ${middle})`
    )
  }
  if (!reading.inside) {
    failures.push(
      `its middle, ${middle}, lies outside the window, which is ${String(reading.width)} by ${String(reading.height)}`
    )
  } else if (!reading.lands) {
    failures.push(
      `the element at its middle, ${middle}, is ${reading.found ?? 'nothing'}, which is neither it nor inside it`
    )
  }
  if (failures.length > 0) throw new Error(`${what} was not pressed: ${failures.join('; ')}`)

  await page.mouse.move(reading.x, reading.y)
  await page.mouse.down()
}
