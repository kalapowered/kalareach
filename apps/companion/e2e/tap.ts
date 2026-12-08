/**
 * A press the way a finger makes it. A press of two milliseconds is no person's: a finger holds a tap for
 * a tenth of a second or more, and the control it presses takes its pressed look for that long.
 */

import type { Locator, Page } from '@playwright/test'

/** How long a finger holds a tap, in milliseconds. */
export const TAP = 100

/**
 * Presses an answer: with a pointer at its centre, held for the length of a tap, where the element at that
 * point is the answer; else as an activation with no pointer (what an assistive technology does for an
 * answer out of view). Says whether a pointer made the press.
 */
export async function press(page: Page, answer: Locator): Promise<boolean> {
  const point = await answer.evaluate((element) => {
    const at = element.getBoundingClientRect()
    const x = at.left + at.width / 2
    const y = at.top + at.height / 2
    const found = document.elementFromPoint(x, y)
    return { x, y, lands: found !== null && element.contains(found) }
  })
  if (point.lands) await page.mouse.click(point.x, point.y, { delay: TAP })
  else await answer.evaluate((element) => (element as HTMLElement).click())
  return point.lands
}
