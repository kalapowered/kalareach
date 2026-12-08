/**
 * An answer shown to a press, and pressed, as a person does it, whatever form the sheet takes at the size
 * of the case. The sheet reports its form: 'fits' where the block that commits stands at its lower edge and
 * the answers are in view as it opens, 'scrolls' where the block is the last part of the scroll and the
 * request's first line is in view instead. A case never assumes the form at a size: where the form is
 * 'scrolls' the answer is brought into view by a wheel over the sheet (no script scroll, and no scroll by
 * the driver's own click), left to stand still for the settle time, and found whole in the room before the
 * press, which is held for the length of a tap.
 */

import { expect, test, type Locator, type Page } from '@playwright/test'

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

/**
 * Brings the answer and each of `needs` into view by a wheel over the sheet, as a person scrolls to them, and
 * waits for nothing more: a press may follow at once, inside the settle time. Says how many steps it took.
 */
export async function bringIntoView(
  page: Page,
  answer: Locator,
  needs: Readonly<Record<string, Locator>> = {}
): Promise<number> {
  await defineSeenRoom(page)
  return wheelUntilWhole(page, [answer, ...Object.values(needs)])
}

/** The room left over for the request's first line above the block, as the sheet draws it now (the form's own measure). */
export const spareOf = (page: Page) =>
  page.evaluate(() => {
    const sheet = document.querySelector<HTMLElement>('.sheet')
    const block = sheet?.querySelector<HTMLElement>(':scope > .dialog-footer')
    const heading = document.querySelector<HTMLElement>('[data-testid="approval"] h3, [data-testid="question-text"]')
    if (!sheet || !block || !heading) throw new Error('the sheet is not drawn')
    const range = document.createRange()
    range.selectNodeContents(heading)
    const line = range.getClientRects()[0]
    if (line === undefined) throw new Error('the request has no line')
    const cap = Number.parseFloat(getComputedStyle(sheet).maxHeight)
    const seen = window.visualViewport?.height ?? window.innerHeight
    const room = Number.isFinite(cap) ? Math.min(cap, seen) : seen
    return room - block.offsetHeight - (line.bottom - (sheet.getBoundingClientRect().top - sheet.scrollTop))
  })

/** The cases that have printed the figures of their form, so that each prints them once. */
const printed = new Set<string>()

/**
 * Asserts the form that the sheet reports and, the first time in each case, prints the form's figures
 * (`FORM-ROW`: the size, the text size, the form and the room left over for the first line above the block).
 * It makes up to three calls to the page (the form, the text size and the room left over). A case whose press
 * must begin inside the settle time calls it BEFORE the trigger that draws the answers, and presses with
 * `pressBy` after the trigger: between the answers' drawing and the pointer's press there then stand three
 * calls, the press's own reading of the answer and the pointer's move and its going down.
 */
export async function noteForm(page: Page, form: Form): Promise<void> {
  expect(await formOf(page), `the sheet is in the form '${form}' when the press comes`).toBe(form)
  const id = test.info().testId
  if (printed.has(id)) return
  printed.add(id)
  const size = page.viewportSize()
  const text = await page.evaluate(() => getComputedStyle(document.documentElement).getPropertyValue('--text-scale').trim() || '1')
  const spare = await spareOf(page).then(
    (pixels) => `${(Math.round(pixels * 100) / 100).toFixed(2)} px`,
    (failure: unknown) => `not measured (${String(failure)})`
  )
  console.log(
    `FORM-ROW ${test.info().project.name} ${String(size?.width)}x${String(size?.height)} text scale ${text}: ${form}, spare ${spare}: ${test.info().title}`
  )
}

/**
 * Presses an answer and says what made the press: `'a pointer'` (the answer is under a finger at its centre) or
 * `'no pointer'` (an activation, as an assistive technology makes it for an answer that lies out of view). It
 * reads nothing else from the page, so that a press that must begin inside the settle time begins as soon as the
 * answer stands.
 */
export async function pressBy(page: Page, answer: Locator, by: 'a pointer' | 'no pointer' = 'a pointer'): Promise<void> {
  expect(await press(page, answer), `the press was made by ${by}`).toBe(by === 'a pointer')
}

/**
 * Presses an answer that the case names the form and the way for: the form that the sheet reports is asserted
 * (and printed, see `noteForm`) before the press, which is made by `pressBy`. A press that must begin inside
 * the settle time does not go through here (see `noteForm`).
 */
export async function pressIn(
  page: Page,
  answer: Locator,
  form: Form,
  by: 'a pointer' | 'no pointer' = 'a pointer'
): Promise<void> {
  await noteForm(page, form)
  await pressBy(page, answer, by)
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
