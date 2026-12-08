/**
 * An agent's question, answered on a phone at the largest text size on the narrowest screen, and an
 * answer kept while the host cannot be reached.
 *
 * The question is the worker's, the answer commits on a completed press, and a kept answer is said
 * to be kept. At the largest size nothing runs past the screen's edge, every control a person
 * touches is at least a finger tall and wide, and every choice is a whole row rather than a small
 * circle.
 */

import { expect, test, type Page } from '@playwright/test'

import { pressAnswer } from './answer-press'
import { PRESENTATION_DEADLINE } from './bounds'
import { overrunning, stopWrapping } from './layout'
import { defineSeenRoom, type SeenRoom } from './seen-room'

/** The largest accessibility size's body text, 53 points, against 17 at the default setting. */
const LARGEST = 53 / 17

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
 * Notes, in the page, what each press, release and click lands on from now on, so that a sheet that
 * stays open can say whether the press reached its control.
 */
async function notePresses(page: Page): Promise<void> {
  await page.evaluate(() => {
    const seen: string[] = []
    Object.assign(window, { pressesNoted: seen })
    for (const type of ['pointerdown', 'pointerup', 'click']) {
      document.addEventListener(
        type,
        (event) => {
          const target = event.target instanceof Element ? event.target : null
          const close = document.querySelector('[data-sheet-close]')?.getBoundingClientRect()
          const where = close === undefined ? 'none' : `${String(Math.round(close.left))},${String(Math.round(close.top))}`
          seen.push(
            `${type} on ${
              target === null ? 'nothing' : `${target.tagName.toLowerCase()}.${target.getAttribute('class') ?? ''}`
            } (Close item at ${where})`
          )
        },
        true
      )
    }
  })
}

/** Where the sheet is, in one line: 'gone' once it is taken away, else how it stands and what it met. */
function sheetState(page: Page): Promise<string> {
  return page.evaluate(() => {
    const sheet = document.querySelector<HTMLElement>('[data-testid="sheet"]')
    if (sheet === null) return 'gone'
    const box = sheet.querySelector('[data-sheet-close]')?.getBoundingClientRect()
    const centre =
      box === undefined ? null : document.elementFromPoint(box.left + box.width / 2, box.top + box.height / 2)
    const presses = (window as unknown as { pressesNoted?: string[] }).pressesNoted ?? []
    const at =
      centre === null ? 'nothing' : `${centre.tagName.toLowerCase()}.${centre.getAttribute('class') ?? ''}`
    return [
      `presentation ${sheet.getAttribute('data-presentation') ?? 'none'}`,
      `transform ${sheet.style.transform === '' ? 'none' : sheet.style.transform}`,
      `message in passing ${String(sheet.querySelector('.toast-text') !== null)}`,
      `at the centre of Close item: ${at}`,
      `presses: ${presses.join('; ')}`
    ].join(' | ')
  })
}

/** Opens the phone's inbox and the sheet of the question waiting in the build session. */
async function openQuestion(page: Page, surface: 'ios' | 'android'): Promise<void> {
  await page.setViewportSize({ width: 320, height: 720 })
  await page.goto(`/harness.html?surface=${surface}&tab=attention`)
  await page.locator('[data-attention^="attention.pending_input"]').click()
  await expect(page.getByTestId('question').first()).toBeVisible()
  // The sheet that holds it arrives on a spring, and a browser that has to draw it for the first
  // time can take seconds over the first frame: nothing is measured or pressed until it is at rest.
  await expect(page.getByTestId('sheet')).toHaveAttribute('data-presentation', 'here', { timeout: PRESENTATION_DEADLINE })
}

for (const surface of ['ios', 'android'] as const) {
  const finger = surface === 'ios' ? 44 : 48

  test.describe(`a question on ${surface} at the largest text size`, () => {
    test('keeps every line inside the screen and every control a finger in both directions', async ({
      page
    }) => {
      await withSystemTextScale(page, LARGEST)
      await openQuestion(page, surface)
      await defineSeenRoom(page)

      const across = await page.evaluate(() => ({
        page: document.documentElement.scrollWidth,
        screen: window.innerWidth
      }))
      expect(across.page, 'the page is no wider than the screen').toBeLessThanOrEqual(across.screen)

      // The sheet that holds the question is one scroll that a finger has, down its height; no finger
      // scrolls it sideways, so it holds everything in it across its width. It shows the question's
      // first line by that scroll, whole in the room that a person sees.
      const sheetBox = () =>
        page.locator('.sheet').evaluate((element) => ({
          wide: element.scrollWidth,
          across: element.clientWidth,
          left: element.scrollLeft
        }))
      const sheet = await sheetBox()
      expect(sheet.wide, 'the sheet holds everything in it across its width').toBeLessThanOrEqual(sheet.across + 1)
      const reached = await page.evaluate(() => {
        const { seen } = window as unknown as { seen: SeenRoom }
        const text = document.querySelector<HTMLElement>('[data-testid="question-text"]')
        const scroller = document.querySelector<HTMLElement>('.sheet')
        if (text === null || scroller === null) throw new Error('the question is not drawn')
        scroller.scrollTop = 0
        const range = document.createRange()
        range.selectNodeContents(text)
        const first = range.getClientRects()[0]
        if (first === undefined) throw new Error('the question has no line')
        const view = seen.room(text)
        if (first.top < view.top - 1 || first.bottom > view.bottom + 1) {
          scroller.scrollTop += (first.top + first.bottom) / 2 - (view.top + view.bottom) / 2
        }
        const range2 = document.createRange()
        range2.selectNodeContents(text)
        const line = range2.getClientRects()[0]
        return line !== undefined && seen.inside(line, text)
      })
      expect(reached, "the question's first line is reached by the sheet's scroll, whole in the room that a person sees").toBe(true)
      expect(await overrunning(page, '.dialog-header'), 'lines of the sheet header that run past it').toEqual([])
      expect(await overrunning(page, '.dialog-footer'), 'lines of the sheet footer that run past it').toEqual([])

      // Everything in a question, and every line of its text, lies inside the screen and inside
      // the question's own box.
      expect(
        await overrunning(page, '[data-testid="question"]'),
        'lines of the question that run past the screen or its box'
      ).toEqual([])

      // Each thing a finger presses: a choice is its whole row, and so is Send.
      const small = await page.evaluate((least) => {
        const pressed = document.querySelectorAll<HTMLElement>(
          '[data-testid="question"] .question-choice, [data-testid="question"] button, [data-testid="question"] textarea, [data-testid="needs-you-foot"] .question-send button'
        )
        return [...pressed]
          .map((element) => ({ box: element.getBoundingClientRect(), name: element.textContent?.slice(0, 30) ?? '' }))
          .filter(({ box }) => box.height + 0.5 < least || box.width + 0.5 < least)
          .map(({ box, name }) => `${name}: ${Math.round(box.width)}×${Math.round(box.height)}`)
      }, finger)
      expect(small, `controls under ${finger} points`).toEqual([])

      // Every enabled control can be reached and pressed: a trial press stops short of the press.
      const controls = page.locator(
        '[data-testid="question"] input:visible:not([disabled]), [data-testid="question"] button:visible:not([disabled]), [data-testid="question"] textarea:visible:not([disabled]), [data-testid="needs-you-foot"] .question-send button:visible:not([disabled])'
      )
      const count = await controls.count()
      expect(count, 'controls found on the question').toBeGreaterThan(0)
      for (let index = 0; index < count; index += 1) {
        await controls.nth(index).click({ trial: true, timeout: PRESENTATION_DEADLINE })
      }

      // No press needed the sheet to be scrolled sideways: a finger could not have done it. (Down its
      // height the sheet is the one scroll that a finger has, so a press may bring a control into view.)
      const afterwards = await sheetBox()
      expect(afterwards.left, 'the sheet was not scrolled sideways to reach a control').toBe(0)

      // The controls: with the text kept from wrapping, the same measure sees it run out of its box. The
      // head's line under the title is short in this page, so it is given a long name to hold: an engine
      // that sets it narrower must still have text that cannot fit.
      await page.evaluate(() => {
        const note = document.querySelector('.dialog-header p')
        if (note !== null) note.textContent = `${'desk '.repeat(11)}lastword`
      })
      await stopWrapping(page, ['[data-testid="question"]', '.dialog-header', '.nu-foot-pair'])
      // The part of the foot where Send answer stands holds its label on one line at its capped size,
      // so keeping the text from wrapping alone cannot overrun it: the fault forced there is a part
      // narrower than the label as well.
      await page.addStyleTag({ content: '.nu-foot-pair { inline-size: 40px !important }' })
      for (const root of ['[data-testid="question"]', '.dialog-header', '.nu-foot-pair']) {
        expect(await overrunning(page, root), `the measure sees text of ${root} that cannot wrap`).not.toEqual([])
      }
    })

    test('sends nothing until Send is pressed after a choice, and keeps an answer given out of contact', async ({
      page
    }) => {
      await withSystemTextScale(page, LARGEST)
      await openQuestion(page, surface)
      const question = page.getByTestId('question').first()
      // Send stands in the block that commits: at the sheet's lower edge where the block fits the room, else at
      // the end of the sheet's scroll.
      const send = page.getByTestId('needs-you-foot').getByRole('button', { name: 'Send answer' })
      await expect(send).toBeDisabled()
      // The answers of the foot take a press only after they have stood still.
      await expect(page.getByTestId('needs-you-sheet')).toHaveAttribute('data-settled', 'true')
      await question.getByRole('radio').first().check()
      await expect(send).toBeEnabled()
      expect(await page.evaluate(() => window.krTestHost?.questions.sent.length)).toBe(0)

      // The session's worker goes before the press: the answer is kept, and nothing is sent.
      await page.evaluate(() => {
        window.krTestHost?.questions.setReachable(false)
      })
      await pressAnswer(page, send)
      // The place only counts the kept answers: they are read, and sent, in a sheet of their own.
      await expect(page.getByTestId('kept-answers-summary')).toBeVisible()
      await notePresses(page)
      const before = await sheetState(page)
      await page.getByRole('button', { name: 'Close item' }).click()
      // The sheet leaves on a spring, and what stands under it can be pressed only once it is gone:
      // the case waits for the sheet's own state, and a sheet that stays says how it stands, what the
      // press landed on, and how it stood before the press.
      await expect
        .poll(() => sheetState(page), {
          message: `the question sheet after Close item (before the press: ${before})`,
          timeout: PRESENTATION_DEADLINE
        })
        .toBe('gone')
      await page
        .getByTestId('kept-answers-summary')
        .getByRole('button', { name: 'Review' })
        .click({ timeout: PRESENTATION_DEADLINE })
      await expect(page.getByTestId('kept-answer')).toBeVisible()
      await expect(page.getByTestId('kept-answer')).toContainText('Answers kept on this device')
      expect(await page.evaluate(() => window.krTestHost?.questions.sent.length)).toBe(0)

      const kept = await page.evaluate(() => {
        const row = document.querySelector<HTMLElement>('[data-testid="kept-answer"]')
        const edge = window.innerWidth
        return {
          past: row === null ? 1 : Math.max(0, row.getBoundingClientRect().right - edge),
          buttons: [...(row?.querySelectorAll('button') ?? [])].map((button) => {
            const box = button.getBoundingClientRect()
            return [Math.round(box.width), Math.round(box.height)]
          })
        }
      })
      expect(kept.past, 'the kept answer runs past the screen').toBeLessThanOrEqual(0.5)
      for (const [width, height] of kept.buttons) {
        expect(Math.min(width ?? 0, height ?? 0), 'a kept answer’s button').toBeGreaterThanOrEqual(finger)
      }
    })
  })
}
