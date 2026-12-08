/**
 * An answer shown to a press, and pressed, as a person does it, whatever form the sheet takes at the size
 * of the case. The sheet reports its form: 'fits' where the block that commits stands at its lower edge and
 * the answers are in view as it opens, 'scrolls' where the block is the last part of the scroll and the
 * request's first line is in view instead. A case never assumes the form at a size: where the form is
 * 'scrolls' the answer is brought into view by a wheel over the sheet (no script scroll, and no scroll by
 * the driver's own click), left to stand still for the settle time, and found whole in the room before the
 * press, which is held for the length of a tap.
 */

import { expect, type Locator, type Page } from '@playwright/test'

import { defineSeenRoom, type SeenRoom } from './seen-room'
import { press } from './tap'

/** How long a press is left to stand still before it comes: the settle time, with room to spare. */
const AFTER_THE_TIME = 700

/** The farthest an edge of a rectangle may differ between two frames for the answer to count as standing still. */
const SAME_PLACE = 0.25

/** How long a scroll is given to end before the answer counts as still moving. */
const SCROLL_BOUND = 6000

/** One step of a wheel, in pixels, and the most steps a person is given to reach what a press needs. */
const WHEEL_STEP = 160
const MOST_STEPS = 60

/** The form that the sheet reports. */
export type Form = 'fits' | 'scrolls'

/** What was done to show the answer: the form it began in, the wheel's steps, and where the answer moved. */
export interface Shown {
  readonly form: Form
  readonly steps: number
  /** Where the answer was at each frame in which it moved (the first twelve), as time since the call and top. */
  readonly moves: readonly string[]
}

/** The form that the open sheet reports. */
export async function formOf(page: Page): Promise<Form> {
  const form = await page.getByTestId('needs-you-sheet').getAttribute('data-fit')
  expect(form, 'the sheet reports its form').toMatch(/^(fits|scrolls)$/)
  return form === 'scrolls' ? 'scrolls' : 'fits'
}

/** Which way a person's scroll must go for the element to be whole in its room: 1 down, -1 up, 0 none. */
const wayOf = (element: Locator) =>
  element.evaluate((node) => {
    const { seen } = window as unknown as { seen: SeenRoom }
    const at = node.getBoundingClientRect()
    const view = seen.room(node)
    if (at.bottom > view.bottom + 1) return 1
    if (at.top < view.top - 1) return -1
    return 0
  })

/** Wheels over the sheet, step by step, until every element is whole in its room; says how many steps it took. */
async function wheelUntilWhole(page: Page, elements: readonly Locator[]): Promise<number> {
  const sheet = await page.locator('.sheet').boundingBox()
  if (sheet === null) throw new Error('the sheet has no box')
  await page.mouse.move(sheet.x + sheet.width / 2, sheet.y + sheet.height / 2)
  for (let step = 0; step < MOST_STEPS; step += 1) {
    let way = 0
    for (const element of elements) {
      const one = await wayOf(element)
      if (one === 1) way = 1
      else if (one === -1 && way === 0) way = -1
    }
    if (way === 0) return step
    await page.mouse.wheel(0, way * WHEEL_STEP)
    await page.waitForTimeout(60)
  }
  return MOST_STEPS
}

/**
 * Waits, frame by frame, until the answer's own rectangle has stood still for `AFTER_THE_TIME`, as a person
 * waits for a scroll to end before a tap; gives up after `SCROLL_BOUND`. It says whether the answer stood
 * still, and where it was at each frame in which it moved (the first twelve).
 */
function standStill(answer: Locator): Promise<{ readonly still: boolean; readonly moves: string[] }> {
  return answer.evaluate(
    (element, { rest, bound, same }) =>
      new Promise<{ still: boolean; moves: string[] }>((done) => {
        const moves: string[] = []
        const began = performance.now()
        let at = element.getBoundingClientRect()
        let movedAt = began
        const look = (time: number): void => {
          const now = element.getBoundingClientRect()
          if (Math.abs(now.top - at.top) > same || Math.abs(now.bottom - at.bottom) > same) {
            movedAt = time
            at = now
            if (moves.length < 12) moves.push(`${(time - began).toFixed(0)} ms: ${now.top.toFixed(2)}`)
          }
          if (time - movedAt >= rest) done({ still: true, moves })
          else if (time - began >= bound) done({ still: false, moves })
          else requestAnimationFrame(look)
        }
        requestAnimationFrame(look)
      }),
    { rest: AFTER_THE_TIME, bound: SCROLL_BOUND, same: SAME_PLACE }
  )
}

/**
 * Shows the answer to a press: reads the form that the sheet reports; in 'scrolls' brings the answer and each
 * of `needs` (what its press needs, by name: for an approval's answer the safety sentence and the pair's other
 * answer) into view by a wheel; waits until the answer's rectangle has stood still for the settle time; then
 * asserts that the answer and each of `needs` is whole in the room that a person sees and that a finger at the
 * answer's centre finds it.
 */
export async function showAnswer(
  page: Page,
  answer: Locator,
  needs: Readonly<Record<string, Locator>> = {}
): Promise<Shown> {
  await defineSeenRoom(page)
  const form = await formOf(page)
  const steps = form === 'scrolls' ? await wheelUntilWhole(page, [answer, ...Object.values(needs)]) : 0
  const rest = await standStill(answer)
  expect(rest.still, `the answer stands still after the scroll; it moved at ${rest.moves.join(', ')}`).toBe(true)
  await expect(page.getByTestId('needs-you-sheet')).toHaveAttribute('data-settled', 'true')
  const wholeness: Record<string, boolean> = {}
  for (const [name, element] of Object.entries({ answer, ...needs })) {
    wholeness[name] = await element.evaluate((node) => (window as unknown as { seen: SeenRoom }).seen.whole(node))
  }
  expect(wholeness, `the answer and what its press needs are whole in the room, at rest, in the form '${form}'`).toEqual(
    Object.fromEntries(Object.keys(wholeness).map((name) => [name, true]))
  )
  const found = await answer.evaluate((node) => (window as unknown as { seen: SeenRoom }).seen.found(node))
  expect(found, 'a finger at the answer finds it').toBe(true)
  return { form, steps, moves: rest.moves }
}

/** Shows the answer to a press (see `showAnswer`), then presses it with a pointer, held for the length of a tap. */
export async function pressAnswer(
  page: Page,
  answer: Locator,
  needs: Readonly<Record<string, Locator>> = {}
): Promise<Shown> {
  const shown = await showAnswer(page, answer, needs)
  expect(await press(page, answer), 'a pointer made the press').toBe(true)
  return shown
}
