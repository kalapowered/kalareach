/**
 * A message in passing covers no control.
 *
 * An answer given out of contact is kept, and the app says so in a message that stands for a few
 * seconds: first inside the sheet that holds the question, then, once the sheet is closed, over the
 * place. While it stands, what lies at the centre of each control is that control, at the largest text
 * on a screen 390 and on one 320 points wide: the sheet's close control, the controls of its body and
 * of its foot, the message's own Dismiss, and, in the place, 'Review' of the kept answers and a card's
 * action. A control is first brought into view by scrolling the box that holds it, as a finger or the
 * focus does.
 */

import { expect, test, type Page } from '@playwright/test'

import { PRESENTATION_DEADLINE } from './bounds'

/** The largest accessibility size's body text, 53 points, against 17 at the default setting. */
const LARGEST = 53 / 17

const SCREENS = [
  { width: 390, height: 844 },
  { width: 320, height: 568 }
] as const

/** What a person presses or focuses under a root. */
const CONTROLS = ':is(button, input, textarea, summary, [tabindex="0"])'

/** The ratio the system gives the page, set before it loads, as a phone that already had it opens it. */
async function withSystemTextScale(page: Page, ratio: number): Promise<void> {
  await page.addInitScript((value) => {
    const apply = (): boolean => {
      const root = document.documentElement as HTMLElement | null
      if (root === null) return false
      root.style.setProperty('--text-scale', String(value))
      return true
    }
    if (!apply()) {
      new MutationObserver((_, observer) => {
        if (apply()) observer.disconnect()
      }).observe(document, { childList: true })
    }
  }, ratio)
}

/**
 * How many controls `selector` finds, and which of them have something else at their centre, each with
 * what lies there. Each is first brought into view, in the box that scrolls it, as a finger would: to
 * the nearest edge ('nearest') or to the top of the box ('start'); with 'none' nothing is scrolled,
 * for what is fixed.
 */
function hitTest(
  page: Page,
  selector: string,
  align: 'nearest' | 'start' | 'none'
): Promise<{ readonly count: number; readonly covered: string[] }> {
  return page.evaluate(
    ({ selector: controls, align: block }) => {
      const covered: string[] = []
      const name = (element: Element): string =>
        `${element.tagName.toLowerCase()}.${element.getAttribute('class') ?? ''}[${(element.getAttribute('aria-label') ?? element.textContent ?? '').trim().slice(0, 24)}]`
      let count = 0
      for (const element of Array.from(document.querySelectorAll<HTMLElement>(controls))) {
        const size = element.getBoundingClientRect()
        // What has no box is not drawn: it has no place to be covered in.
        if (size.width === 0 && size.height === 0) continue
        count += 1
        if (block !== 'none') element.scrollIntoView({ block, inline: 'nearest' })
        const box = element.getBoundingClientRect()
        const at = document.elementFromPoint(box.left + box.width / 2, box.top + box.height / 2)
        if (at === null || !(at === element || element.contains(at))) {
          covered.push(`${name(element)} has ${at === null ? 'nothing' : name(at)} at its centre`)
        }
      }
      return { count, covered }
    },
    { selector, align }
  )
}

for (const surface of ['ios', 'android'] as const) {
  for (const screen of SCREENS) {
    test(`the message of a kept answer covers no control, on ${surface} at ${String(screen.width)} by ${String(screen.height)} with the largest text`, async ({
      page
    }) => {
      await withSystemTextScale(page, LARGEST)
      await page.setViewportSize(screen)
      await page.goto(`/harness.html?surface=${surface}&tab=attention`)
      await page.locator('[data-attention^="attention.pending_input"]').click()
      await expect(page.getByTestId('question').first()).toBeVisible()
      await expect(page.getByTestId('sheet')).toHaveAttribute('data-presentation', 'here', {
        timeout: PRESENTATION_DEADLINE
      })

      // The answer is given while the host cannot be reached: it is kept, and the message says so.
      await page.getByTestId('question').first().getByRole('radio').first().check()
      await page.evaluate(() => {
        window.krTestHost?.questions.setReachable(false)
      })
      await page.getByTestId('needs-you-foot').getByRole('button', { name: 'Send answer' }).click()
      const message = page.locator('.sheet .toast')
      await expect(message, 'the message stands in the sheet').toContainText('The host did not confirm that')
      await expect(message.getByRole('button', { name: 'Dismiss' })).toBeVisible()
      // The pointer on the message keeps it standing while the hit tests run.
      await message.locator('.toast-text').hover()

      // The close control, the radios, Send, 'Open the session' and the message's Dismiss at least.
      const inSheet = await hitTest(page, `.sheet ${CONTROLS}`, 'nearest')
      expect(inSheet.count, 'controls found in the sheet').toBeGreaterThanOrEqual(5)
      expect(inSheet.covered, 'controls of the sheet with something else at their centre').toEqual([])

      // The sheet is closed, and the message goes on to stand over the place.
      await page.getByRole('button', { name: 'Close item' }).click()
      await expect
        .poll(() => page.evaluate(() => document.querySelector('[data-testid="sheet"]') === null), {
          message: 'the question sheet is taken away after Close item',
          timeout: PRESENTATION_DEADLINE
        })
        .toBe(true)
      const over = page.locator('.m-shell > .toast')
      await expect(over, 'the message stands over the place').toContainText('The host did not confirm that')
      await over.locator('.toast-text').hover()

      // What is fixed is clear of the message with no scroll: the top bar, the tab bar and the
      // message's own controls.
      const fixed = await hitTest(
        page,
        '.m-topbar button, .m-tabbar button, .m-shell > .toast :is(button, [tabindex="0"])',
        'none'
      )
      expect(fixed.count, 'fixed controls found').toBeGreaterThanOrEqual(4)
      expect(fixed.covered, 'fixed controls with something else at their centre').toEqual([])

      // What the place holds is reached by a scroll, as under any message that lies over a page: with
      // its centre at the top of the scroller, 'Review' of the kept answers and each chip are clear.
      const top = await hitTest(page, '[data-testid="kept-answers-summary"] button, .m-filters button', 'start')
      expect(top.count, 'controls found at the top of the place').toBeGreaterThanOrEqual(2)
      expect(top.covered, 'controls at the top of the place with something else at their centre').toEqual([])

      // And the action of the last card is brought into view as the focus brings it, to the nearest
      // edge of the scroller: the scroller keeps the room that the message takes, so it lands in the
      // visible part above the message, and what lies at its centre is the action itself.
      const last = await page.evaluate(() => {
        const action = document.querySelector<HTMLElement>('[data-testid="needs-you-list"] > li:last-child [data-review]')
        const main = document.querySelector<HTMLElement>('.m-main')
        const message = document.querySelector<HTMLElement>('.m-shell > .toast')
        if (action === null || main === null || message === null) return null
        action.scrollIntoView({ block: 'nearest', inline: 'nearest' })
        const box = action.getBoundingClientRect()
        const view = main.getBoundingClientRect()
        const over = message.getBoundingClientRect()
        const x = box.left + box.width / 2
        const y = box.top + box.height / 2
        const at = document.elementFromPoint(x, y)
        const round = (rect: DOMRect): number[] =>
          [rect.left, rect.top, rect.right, rect.bottom].map((value) => Math.round(value))
        return {
          inView: x >= view.left && x <= view.right && y >= view.top && y <= view.bottom,
          aboveMessage: y < over.top,
          found: at !== null && (at === action || action.contains(at)),
          numbers: JSON.stringify({
            action: round(box),
            scroller: round(view),
            message: round(over),
            window: [window.innerWidth, window.innerHeight],
            scrolled: [main.scrollLeft, main.scrollTop, main.scrollHeight, main.clientHeight],
            room: getComputedStyle(document.documentElement).getPropertyValue('--toast-room')
          })
        }
      })
      expect(last, 'the action of the last card, the scroller and the message are drawn').not.toBeNull()
      expect(last?.inView, `the centre of the last card's action is in the scroller's box ${last?.numbers ?? ''}`).toBe(true)
      expect(last?.aboveMessage, `the centre of the last card's action is above the message ${last?.numbers ?? ''}`).toBe(true)
      expect(last?.found, `the last card's action is what lies at its own centre ${last?.numbers ?? ''}`).toBe(true)
    })
  }
}
