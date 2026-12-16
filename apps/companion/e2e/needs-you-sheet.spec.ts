/**
 * The phone's place "Needs you" and its sheet, measured in a page: the decisions of an approval do
 * not move when a second request arrives, the one-line form of a waiting item wraps at the largest
 * text size, and the sheet that holds a question stays above a software keyboard.
 */

import { expect, test, type Page } from './page-errors'
import type { PendingResource } from '@kalareach/protocol'

import { ANSWERS_SETTLE_MS } from '../src/mobile/needs-you/settle'
import { PRESENTATION_DEADLINE } from './bounds'
import { screenshotPath } from './evidence'
import { formOf } from './answer-press'
import { overrunning } from './layout'
import { defineSeenRoom, type SeenRoom } from './seen-room'

const SESSION_MAIN = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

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

/** Has every read that happens while the page is shown happen now. */
async function readNow(page: Page): Promise<void> {
  await page.evaluate(() => {
    document.dispatchEvent(new Event('visibilitychange'))
  })
}

/** Opens the phone's inbox at a size and the sheet of the item that `rule` raised. */
async function openSheet(
  page: Page,
  size: { readonly width: number; readonly height: number },
  rule: 'attention.pending_approval' | 'attention.pending_input'
): Promise<void> {
  await page.setViewportSize(size)
  await page.goto('/harness.html?surface=ios&tab=attention')
  await page.locator(`[data-attention^="${rule}"]`).first().click()
  // The sheet arrives on a spring, and nothing is measured or pressed until it is at rest.
  await expect(page.getByTestId('sheet')).toHaveAttribute('data-presentation', 'here', {
    timeout: PRESENTATION_DEADLINE
  })
  await defineSeenRoom(page)
}

for (const scale of [1, 2]) {
  test(`the decisions of an approval stand still when a second request arrives, at text ${scale * 100}%`, async ({
    page
  }) => {
    await withSystemTextScale(page, scale)
    await openSheet(page, { width: 390, height: 844 }, 'attention.pending_approval')
    await expect(page.getByTestId('approval')).toBeVisible()

    /** Where the answers stand on the screen, and whether they stand in the foot and nowhere else. */
    const placed = () =>
      page.evaluate(() => {
        const foot = document.querySelector<HTMLElement>('[data-testid="needs-you-foot"]')
        const decisions = document.querySelector<HTMLElement>('.approval-decisions')
        const first = document.querySelector<HTMLElement>('.approval-decisions [data-option]')
        if (foot === null || decisions === null || first === null) throw new Error('the answers are not drawn')
        return {
          inFoot: foot.contains(decisions) && document.querySelectorAll('.approval-decisions').length === 1,
          foot: foot.getBoundingClientRect().height,
          decisions: decisions.getBoundingClientRect().top,
          first: first.getBoundingClientRect().top
        }
      })
    const before = await placed()
    expect(before.inFoot, 'the answers stand in the foot and nowhere else').toBe(true)
    // The sheet holds the form it took as it opened. Where the block stands at the sheet's lower edge ('fits')
    // nothing that arrives in the body moves it; where it is the last part of the scroll ('scrolls') a line that
    // arrives above it moves it with the scroll, and its parts keep their places within it.
    const form = await formOf(page)

    // A second request of the session arrives and the sheet reads the session's requests again.
    await page.evaluate((session) => {
      const requests = window.krTestHost?.records.agentOf(session).resources as unknown as PendingResource[] | undefined
      const first = requests?.find((each) => each.kind === 'approval' && each.state === 'pending')
      if (requests === undefined || first === undefined) throw new Error('the session holds no approval')
      requests.push({ ...first, resource_id: 'second-request', recorded_at: String(Number(first.recorded_at) + 1000) })
    }, SESSION_MAIN)
    await readNow(page)
    await expect(page.getByTestId('needs-you-step')).toHaveText('Request 1 of 2')

    const after = await placed()
    expect(after.foot, 'the foot keeps its height while a request is open').toBeCloseTo(before.foot, 0)
    expect(after.first - after.decisions, 'the decisions keep their places in the foot').toBeCloseTo(
      before.first - before.decisions,
      0
    )
    expect(await formOf(page), 'the sheet keeps the form it took as it opened').toBe(form)
    if (form === 'fits') {
      expect(after.decisions, 'the decisions have not moved').toBeCloseTo(before.decisions, 0)
      expect(after.first, 'the first decision has not moved').toBeCloseTo(before.first, 0)
    }
  })
}

test('nothing above the decisions of an approval changes as the minute passes, at text 200%', async ({ page }) => {
  await withSystemTextScale(page, 2)
  await openSheet(page, { width: 390, height: 844 }, 'attention.pending_approval')
  await expect(page.getByTestId('approval')).toBeVisible()

  /** Has the request been made `ago` milliseconds ago by the host's record, and the sheet read it again. */
  const madeAgo = async (ago: number): Promise<void> => {
    await page.evaluate(
      ({ session, before }) => {
        const requests = window.krTestHost?.records.agentOf(session).resources as unknown as PendingResource[] | undefined
        const first = requests?.find((each) => each.kind === 'approval' && each.state === 'pending')
        if (first === undefined) throw new Error('the session holds no approval')
        first.recorded_at = String(Date.now() - before)
      },
      { session: SESSION_MAIN, before: ago }
    )
    await readNow(page)
  }
  /** The words that stand above the decisions, and where the decisions stand in the sheet's body. */
  const above = () =>
    page.evaluate(() => {
      const approval = document.querySelector<HTMLElement>('[data-testid="approval"]')
      const decisions = document.querySelector<HTMLElement>('[data-testid="needs-you-foot"] .approval-decisions')
      if (approval === null || decisions === null) throw new Error('the approval is not drawn')
      // What the request says above the answers: the time it has waited is read under Details.
      const words = Array.from(approval.children)
        .filter((child) => !child.matches('.approval-details'))
        .map((child) => child.textContent)
      return {
        words: words.join(' | '),
        decisions: decisions.getBoundingClientRect().top
      }
    })

  await madeAgo(50_000)
  await expect(page.getByTestId('approval-asked')).toHaveText(/^Asked 5\d seconds ago$/)
  const before = await above()

  // The minute passes, and the words of the time change: the words above the decisions do not.
  await madeAgo(70_000)
  await expect(page.getByTestId('approval-asked')).toHaveText('Asked 1 minute ago')
  const after = await above()
  expect(after.words, 'the words above the decisions are the same after the minute').toBe(before.words)
  expect(after.decisions, 'the decisions have not moved').toBeCloseTo(before.decisions, 0)
})

test('the one-line form of a waiting item wraps at the largest text size and runs past nothing', async ({ page }) => {
  await withSystemTextScale(page, LARGEST)
  await page.setViewportSize({ width: 320, height: 720 })
  await page.goto('/harness.html?surface=ios&tab=attention')
  await page.locator('.nu-card').first().waitFor()
  // The host holds one more item that waits, with words long enough to need more than one line.
  await page.evaluate(() => {
    const item = window.krTestHost?.records.attentionItem('attention.application_notice') as unknown as
      | { rule: string; summary: string | null; trusted: boolean }
      | undefined
    if (item === undefined) throw new Error('the host holds no notice')
    item.rule = 'attention.pending_approval'
    item.trusted = true
    item.summary = 'A request that the host worded at some length, with scripts/release-candidate-publish.sh in it'
  })
  await readNow(page)
  // Three waiting requests are the first as a card and the other two as lines.
  await expect(page.locator('.nu-line')).toHaveCount(2)
  expect(await overrunning(page, '.nu-line'), 'lines of a waiting item that run past it or the screen').toEqual([])
  const across = await page.evaluate(() => ({
    page: document.documentElement.scrollWidth,
    screen: window.innerWidth,
    wrapping: Array.from(document.querySelectorAll<HTMLElement>('.nu-line-title, .nu-line-ask')).every(
      (each) => getComputedStyle(each).whiteSpace !== 'nowrap' && getComputedStyle(each).textOverflow !== 'ellipsis'
    )
  }))
  expect(across.page, 'the page is no wider than the screen').toBeLessThanOrEqual(across.screen)
  expect(across.wrapping, 'no part of a line is kept to one line').toBe(true)
})

test('the sheet of a question rests above a software keyboard, with its send control in reach', async ({ page }) => {
  await openSheet(page, { width: 390, height: 844 }, 'attention.pending_input')
  const question = page.getByTestId('question').first()
  await expect(question).toBeVisible()
  // The keyboard covers the lower part of the screen, as the phone measures it.
  const keyboard = 320
  await page.evaluate((height) => {
    document.documentElement.style.setProperty('--keyboard', `${height}px`)
  }, keyboard)
  const send = page.getByTestId('needs-you-foot').getByRole('button', { name: 'Send answer' })
  // The sheet's one scroll brings the control into view, as a finger does; the sheet follows the keyboard
  // by a measure, so the control is read until it stands whole in the room that a person sees.
  await expect
    .poll(
      () =>
        send.evaluate((element) => {
          const { seen } = window as unknown as { seen: SeenRoom }
          seen.reach(element)
          return { whole: seen.whole(element), found: seen.found(element) }
        }),
      { message: 'the send control is whole in the room that a person sees and found at its centre' }
    )
    .toEqual({ whole: true, found: true })
  const screen = page.viewportSize()
  if (screen === null) throw new Error('the page has no size')
  const sheet = await page.locator('.sheet').boundingBox()
  const control = await send.boundingBox()
  if (sheet === null || control === null) throw new Error('the sheet or its send control has no box')
  const keyboardTop = screen.height - keyboard
  expect(sheet.y + sheet.height, 'the sheet ends above the keyboard').toBeLessThanOrEqual(keyboardTop + 1)
  expect(control.y + control.height, 'the send control is above the keyboard').toBeLessThanOrEqual(keyboardTop + 1)
})

/** The rectangles of a sheet that holds a question with its field drawn, and what the keyboard has done to it. */
const questionLooks = (page: Page) =>
  page.evaluate(() => {
    const need = (selector: string): HTMLElement => {
      const found = document.querySelector<HTMLElement>(selector)
      if (found === null) throw new Error(`the page draws no ${selector}`)
      return found
    }
    const box = (element: Element) => {
      const { top, bottom, left, right, height } = element.getBoundingClientRect()
      return { top, bottom, left, right, height }
    }
    const hits = (element: Element): boolean => {
      const where = element.getBoundingClientRect()
      const found = document.elementFromPoint((where.left + where.right) / 2, (where.top + where.bottom) / 2)
      return found?.closest('button') === element
    }
    const sheet = need('.sheet')
    const heading = need('.sheet > .dialog-header h2')
    const field = need('.question-sheet textarea')
    const style = getComputedStyle(field)
    const fieldBox = box(field)
    // The caret of an empty field is on its first line.
    const first =
      fieldBox.top + Number.parseFloat(style.borderTopWidth) + Number.parseFloat(style.paddingTop)
    const lineHeight = Number.parseFloat(style.lineHeight) || Number.parseFloat(style.fontSize) * 1.2
    const send = need('[data-testid="question-send"]')
    const close = need('[data-sheet-close]')
    const foot = need('[data-testid="needs-you-foot"]')
    const footStyle = getComputedStyle(foot)
    const request = need('[data-testid="needs-you-sheet"]')
    const { seen } = window as unknown as { seen: SeenRoom }
    return {
      state: request.getAttribute('data-keyboard'),
      // Whether the block that commits fits the room that a person sees: it then sticks at the sheet's
      // lower edge; where it does not it is the last part of the sheet's one scroll.
      fit: request.getAttribute('data-fit'),
      // The foot's lower padding: the one it has and the one that the style file declares, and where the
      // last part of the block (the line's room) ends against the foot's lower edge.
      foot: {
        top: foot.getBoundingClientRect().top,
        bottom: foot.getBoundingClientRect().bottom,
        end: Number.parseFloat(footStyle.paddingBottom),
        declared: Number.parseFloat(footStyle.getPropertyValue('--nu-foot-end')),
        lineBottom: need('[data-testid="needs-you-line"]').getBoundingClientRect().bottom
      },
      // The room that a person sees for the field (the block that sticks at the lower edge is out of it).
      room: seen.room(field),
      sheet: box(sheet),
      header: box(need('.sheet > .dialog-header')),
      heading: {
        ...box(heading),
        text: heading.textContent,
        named: sheet.getAttribute('aria-labelledby') === heading.id,
        font: Number.parseFloat(getComputedStyle(heading).fontSize),
        cut: getComputedStyle(heading).textOverflow,
        wraps: getComputedStyle(heading).whiteSpace
      },
      field: fieldBox,
      line: { top: first, bottom: first + lineHeight },
      send: { ...box(send), hit: hits(send), whole: seen.whole(send) },
      close: { ...box(close), hit: hits(close), whole: seen.whole(close) }
    }
  })

type QuestionLooks = Awaited<ReturnType<typeof questionLooks>>

const within = (box: { top: number; bottom: number }, frame: { top: number; bottom: number }): boolean =>
  box.top >= frame.top - 0.5 && box.bottom <= frame.bottom + 0.5

// Focus and the first resize both reveal the caret. A short pause between them is not
// enough. Check the full range of positions over one answer settle interval.
const sheetScrollStill = (page: Page) =>
  page.evaluate(
    ({ bound, interval }) =>
      new Promise<void>((done, fail) => {
        const answers = document.querySelector('[data-testid="needs-you-sheet"]')
        const sheet = answers?.closest('.sheet')
        if (!answers || !sheet) throw new Error('the sheet is not drawn')
        let low = sheet.scrollTop
        let high = low
        let since = performance.now()
        let frames = 0
        let next = 0
        const gaveUp = setTimeout(() => {
          cancelAnimationFrame(next)
          fail(new Error(
            `Sheet scroll did not settle within ${bound} ms: ${low} to ${high} px in ${frames} frames, ` +
            `answers settled: ${answers.getAttribute('data-settled')}`
          ))
        }, bound)
        const look = (time: number): void => {
          if (!answers.isConnected || answers.closest('.sheet') !== sheet || sheet.getAttribute('data-presentation') !== 'here') {
            clearTimeout(gaveUp)
            fail(new Error('the question sheet left while its scroll settled'))
            return
          }
          const now = sheet.scrollTop
          low = Math.min(low, now)
          high = Math.max(high, now)
          frames += 1
          if (high - low > 0.5) {
            low = now
            high = now
            since = time
            frames = 0
          }
          if (frames >= 3 && time - since >= interval && answers.getAttribute('data-settled') === 'true') {
            clearTimeout(gaveUp)
            done()
          } else next = requestAnimationFrame(look)
        }
        next = requestAnimationFrame(look)
      }),
    { bound: PRESENTATION_DEADLINE, interval: ANSWERS_SETTLE_MS }
  )

// On a screen 320 by 568 a keyboard of 270 leaves 298 above it. The sheet is one scroll above the
// keyboard, with the head's words whole (the heading is cut by nothing and still the sheet's name):
// 'Send answer' is reached by that scroll and lies whole above the keyboard, the line of the field that
// holds the caret lies whole in the room that a person sees, and the foot has its declared lower padding,
// at every text size. When the keyboard goes the head is as it was and 'Send answer' stands where it stood
// in the foot.
for (const scale of [1, 1.5, LARGEST]) {
  test(`the sheet of a question keeps Send answer and the caret's line whole above a keyboard on a screen 320 by 568, at text ${String(Math.round(scale * 100))}%`, async ({
    page
  }, info) => {
    await withSystemTextScale(page, scale)
    await openSheet(page, { width: 320, height: 568 }, 'attention.pending_input')
    await expect(page.getByTestId('question').first()).toBeVisible()
    // 'Something else' draws the field that is typed in.
    await page.getByRole('radio', { name: 'Something else' }).last().check()
    const field = page.getByLabel('What you would say instead')
    await expect(field).toBeVisible()
    const resting = await questionLooks(page)
    expect(resting.state, 'no keyboard, no state').toBeNull()
    await page.screenshot({
      path: screenshotPath(`needs-you-question-rest-${String(Math.round(scale * 100))}-light-${info.project.name}`)
    })
    const keyboard = 270
    const keyboardTop = 568 - keyboard
    const setKeyboard = (height: number): Promise<void> =>
      page.evaluate((value) => {
        document.documentElement.style.setProperty('--keyboard', `${value}px`)
      }, height)
    await setKeyboard(keyboard)
    await expect(page.getByTestId('needs-you-sheet')).toHaveAttribute('data-keyboard', 'up')
    await field.focus()
    // The caret's line is brought into the room that a person sees once the engine has made its own scroll.
    // The poll gives 'whole', or the rectangles that stand when it gives up, so that a failure prints them.
    await expect
      .poll(
        async () => {
          const now = await questionLooks(page)
          if (within(now.line, now.room)) return 'whole'
          return JSON.stringify({
            sheet: [now.sheet.top, now.sheet.bottom],
            header: [now.header.top, now.header.bottom],
            room: [now.room.top, now.room.bottom],
            field: [now.field.top, now.field.bottom],
            line: [now.line.top, now.line.bottom],
            send: [now.send.top, now.send.bottom]
          })
        },
        { message: "the caret's line lies whole inside the room that a person sees" }
      )
      .toBe('whole')
    // The sheet reveals the caret's line again in the frame after the focus (`sheetScrollStill`): the case
    // scrolls away from that line only after the sheet's own scroll has come to rest.
    await sheetScrollStill(page)
    const caret = await questionLooks(page)
    await page.screenshot({
      path: screenshotPath(`needs-you-question-keyboard-${String(Math.round(scale * 100))}-light-${info.project.name}`)
    })
    const numbersOf = (now: QuestionLooks) =>
      JSON.stringify({
        fit: [resting.fit, now.fit],
        padding: [resting.foot.end, now.foot.end, resting.foot.declared],
        foot: [now.foot.top, now.foot.bottom, now.foot.lineBottom],
        sheet: [now.sheet.top, now.sheet.bottom],
        header: [now.header.top, now.header.height],
        room: [caret.room.top, caret.room.bottom],
        field: [now.field.top, now.field.height],
        line: [caret.line.top, caret.line.bottom],
        send: [now.send.top, now.send.height]
      })
    // 'Send answer' is reached by the sheet's one scroll, as a finger reaches it. The block can still move
    // under that scroll while the layout settles after the keyboard rose (it changes from sticking at the
    // sheet's lower edge to being the last part of the scroll): a finger that finds it moved scrolls again,
    // so the scroll is made again until 'Send answer' is whole, and the poll's own bound ends it.
    // What decides whether a failure repeats for the scroll margin or for something else: the form at each
    // poll, where the sheet's scroll stands, and the margin that the field keeps at its end.
    const forms: (string | null)[] = []
    const factsNow = async (): Promise<string> => {
      const scrollTop = await page.evaluate(() => document.querySelector<HTMLElement>('.sheet')?.scrollTop ?? null)
      const margin = await field.evaluate((element) => getComputedStyle(element).scrollMarginBlockEnd)
      return JSON.stringify({ forms, scrollTop, margin })
    }
    await expect
      .poll(
        async () => {
          await page.evaluate(() => {
            const { seen } = window as unknown as { seen: SeenRoom }
            const send = document.querySelector('[data-testid="question-send"]')
            if (send === null) throw new Error('the page draws no Send answer')
            seen.reach(send)
          })
          const now = await questionLooks(page)
          forms.push(now.fit)
          return now.send.whole ? 'whole' : `${numbersOf(now)} ${await factsNow()}`
        },
        { message: "the sheet's scroll brings Send answer whole into the room that a person sees" }
      )
      .toBe('whole')
    const up = await questionLooks(page)
    const numbers = `${numbersOf(up)} ${await factsNow()}`
    expect(up.sheet.bottom, `the sheet ends above the keyboard ${numbers}`).toBeLessThanOrEqual(keyboardTop + 1)
    expect(up.sheet.top, `the sheet starts inside the screen ${numbers}`).toBeGreaterThanOrEqual(0)
    expect(up.send.whole, `Send answer lies whole in the room that a person sees ${numbers}`).toBe(true)
    expect(up.send.bottom, `Send answer is above the keyboard ${numbers}`).toBeLessThanOrEqual(keyboardTop + 1)
    expect(up.send.hit, `at the centre of Send answer lies Send answer ${numbers}`).toBe(true)
    // The close control is in the head: the sheet's scroll to its start brings it into view.
    await page.evaluate(() => {
      const { seen } = window as unknown as { seen: SeenRoom }
      const close = document.querySelector('[data-sheet-close]')
      if (close === null) throw new Error('the page draws no close control')
      seen.reach(close)
    })
    const closed = await questionLooks(page)
    expect(closed.close.whole, `the close control is reached by the scroll, whole in the room that a person sees ${numbers}`).toBe(true)
    expect(closed.close.hit, `at the centre of the close control lies the close control ${numbers}`).toBe(true)
    // The head's words are whole: the heading is cut by nothing, and it is still the sheet's name.
    expect(up.heading.cut, 'the heading is not cut with an ellipsis').not.toBe('ellipsis')
    expect(up.heading.wraps, 'the heading is allowed to wrap').not.toBe('nowrap')
    expect(up.heading.text, 'the heading keeps its whole text').toBe(resting.heading.text)
    expect(up.heading.named, "the heading is still the sheet's name").toBe(true)
    expect(within(caret.line, caret.room), `the caret's line lies inside the room that a person sees ${numbers}`).toBe(true)
    // The foot's lower padding is the one value that the style file declares, at rest and above the
    // keyboard; the block's last part, the room of the line that says why a press sent nothing, ends that
    // padding above the foot's lower edge, so nothing is squeezed out of the foot and nothing stands under it.
    expect(resting.foot.declared, `the style file declares the foot's lower padding ${numbers}`).toBeGreaterThan(0)
    expect(resting.foot.end, `at rest the foot has its declared lower padding ${numbers}`).toBeCloseTo(resting.foot.declared, 0)
    expect(up.foot.end, `above the keyboard the foot has its declared lower padding ${numbers}`).toBeCloseTo(up.foot.declared, 0)
    expect(up.foot.bottom - up.foot.lineBottom, `the block's last part ends the declared padding above the foot's edge ${numbers}`).toBeCloseTo(
      up.foot.declared,
      0
    )
    // Where the block fits the room it sticks at the sheet's lower edge, with the keyboard up and at rest,
    // and 'Send answer' keeps its place from that edge through both changes.
    const fromEdge = (now: QuestionLooks): number => now.sheet.bottom - now.send.bottom
    if (resting.fit === 'fits' && up.fit === 'fits') {
      expect(up.sheet.bottom - up.foot.bottom, `the foot ends at the sheet's lower edge ${numbers}`).toBeCloseTo(0, 0)
      expect(fromEdge(up), `Send answer keeps its place at the lower edge with the keyboard up ${numbers}`).toBeCloseTo(
        fromEdge(resting),
        0
      )
    }

    // The keyboard goes: the head is as it was, and 'Send answer' stands where it stood in the foot.
    await setKeyboard(0)
    await expect(page.getByTestId('needs-you-sheet')).not.toHaveAttribute('data-keyboard', 'up')
    await expect
      .poll(async () => {
        const now = await questionLooks(page)
        return [now.header.height, now.foot.bottom - now.send.bottom].map((value) => Math.round(value))
      })
      .toEqual([resting.header.height, resting.foot.bottom - resting.send.bottom].map((value) => Math.round(value)))
  })
}

// An approval's sheet never has the state: with the keyboard variable set its head, its safety
// sentence and its pair stand as they do with no keyboard.
/**
 * The line of the typed field that holds the caret, as the case knows it by construction (`index`, the
 * line counted from the field's first), and the room that a person sees for the field, with the field's
 * own scroll counted.
 */
const caretAt = (page: Page, index: number) =>
  page.evaluate((line) => {
    const field = document.querySelector<HTMLTextAreaElement>('.question-sheet textarea')
    if (field === null) throw new Error('the page draws no field')
    const { seen } = window as unknown as { seen: SeenRoom }
    const style = getComputedStyle(field)
    const height = Number.parseFloat(style.lineHeight) || Number.parseFloat(style.fontSize) * 1.2
    const where = field.getBoundingClientRect()
    const top =
      where.top + Number.parseFloat(style.borderTopWidth) + Number.parseFloat(style.paddingTop) + line * height - field.scrollTop
    const view = seen.room(field)
    return { line: { top, bottom: top + height }, body: { top: view.top, bottom: view.bottom } }
  }, index)

/** Opens a question's field on a screen 320 by 568 with a keyboard up, the focus in the field. */
async function questionFieldUp(page: Page): Promise<void> {
  await openSheet(page, { width: 320, height: 568 }, 'attention.pending_input')
  await expect(page.getByTestId('question').first()).toBeVisible()
  await page.getByRole('radio', { name: 'Something else' }).last().check()
  const field = page.getByLabel('What you would say instead')
  await expect(field).toBeVisible()
  await page.evaluate(() => {
    document.documentElement.style.setProperty('--keyboard', '270px')
  })
  await expect(page.getByTestId('needs-you-sheet')).toHaveAttribute('data-keyboard', 'up')
  await field.focus()
}

test("the caret's line is the line of the whole text when the caret stands inside a word that wraps", async ({ page }) => {
  await questionFieldUp(page)
  // A word that does not fit the line before it wraps whole, though a part of it would fit: the text up
  // to a caret inside the word then ends on a line that the caret is not on. The case finds the least
  // filler that wraps the word, and puts the caret two characters from the word's end.
  const made = await page.evaluate(() => {
    const field = document.querySelector<HTMLTextAreaElement>('.question-sheet textarea')
    if (field === null) throw new Error('the page draws no field')
    const style = getComputedStyle(field)
    const height = Number.parseFloat(style.lineHeight) || Number.parseFloat(style.fontSize) * 1.2
    const padding = Number.parseFloat(style.paddingTop) || 0
    const mirror = document.createElement('div')
    for (const name of ['font-family', 'font-size', 'font-weight', 'font-style', 'letter-spacing', 'word-spacing', 'line-height', 'padding-top', 'padding-right', 'padding-bottom', 'padding-left']) {
      mirror.style.setProperty(name, style.getPropertyValue(name))
    }
    mirror.style.cssText += `;position:absolute;visibility:hidden;left:-9999px;top:0;box-sizing:border-box;width:${String(field.clientWidth)}px;white-space:pre-wrap;overflow-wrap:break-word`
    document.body.append(mirror)
    const lineOf = (text: string, at: number): number => {
      mirror.textContent = text
      const node = mirror.firstChild
      if (node === null) throw new Error('the mirror holds no text')
      const range = document.createRange()
      range.setStart(node, at)
      range.setEnd(node, at + 1)
      const rect = range.getClientRects()[0]
      if (rect === undefined) throw new Error('the character has no rectangle')
      return Math.floor((rect.top + rect.height / 2 - mirror.getBoundingClientRect().top - padding) / height)
    }
    const word = 'internationalization'
    let found: { text: string; caret: number; line: number } | null = null
    for (let filler = 1; filler < 120 && found === null; filler += 1) {
      const text = `${'x'.repeat(filler)} ${word}`
      if (lineOf(text, filler + 1) === 1 && lineOf(text, 0) === 0) {
        const caret = text.length - 2
        found = { text, caret, line: lineOf(text, caret) }
      }
    }
    mirror.remove()
    return found
  })
  if (made === null) throw new Error('no filler makes the word wrap')
  expect(made.line, 'the caret stands on the second line of the whole text').toBe(1)
  await page.getByLabel('What you would say instead').fill(made.text)
  // The body is read from its start, so that the caret's line has to be revealed; then the caret moves
  // inside the word, a change of the selection alone.
  await page.evaluate((caret) => {
    const sheet = document.querySelector<HTMLElement>('.sheet')
    if (sheet !== null) sheet.scrollTop = 0
    document.querySelector<HTMLTextAreaElement>('.question-sheet textarea')?.setSelectionRange(caret, caret)
  }, made.caret)
  await expect
    .poll(
      async () => {
        const now = await caretAt(page, made.line)
        return now.line.top >= now.body.top - 0.5 && now.line.bottom <= now.body.bottom + 0.5
      },
      { message: "the caret's line, the second of the field, lies whole inside the room that a person sees" }
    )
    .toBe(true)
})

test("the caret's line is revealed on a later line of a field of several lines", async ({ page }) => {
  await questionFieldUp(page)
  const lines = ['one', 'two', 'three', 'four', 'five', 'six', 'seven', 'eight']
  await page.getByLabel('What you would say instead').fill(lines.join('\n'))
  // The caret at the start of 'six', the sixth line: a change of the selection alone, with no input.
  const caret = lines.slice(0, 5).join('\n').length + 1
  await page.evaluate((at) => {
    const sheet = document.querySelector<HTMLElement>('.sheet')
    if (sheet !== null) sheet.scrollTop = 0
    document.querySelector<HTMLTextAreaElement>('.question-sheet textarea')?.setSelectionRange(at, at)
  }, caret)
  await expect
    .poll(
      async () => {
        const now = await caretAt(page, 5)
        return now.line.top >= now.body.top - 0.5 && now.line.bottom <= now.body.bottom + 0.5
      },
      { message: "the caret's line, the sixth of the field, lies whole inside the room that a person sees" }
    )
    .toBe(true)
})

test("the sheet of an approval is the same with the keyboard's measure set", async ({ page }) => {
  await openSheet(page, { width: 390, height: 844 }, 'attention.pending_approval')
  await expect(page.getByTestId('approval')).toBeVisible()
  const looks = () =>
    page.evaluate(() => {
      const need = (selector: string): HTMLElement => {
        const found = document.querySelector<HTMLElement>(selector)
        if (found === null) throw new Error(`the page draws no ${selector}`)
        return found
      }
      const box = (element: Element) => {
        const { top, bottom, height } = element.getBoundingClientRect()
        return { top, bottom, height }
      }
      const sentence = box(need('[data-testid="approval-authority"]'))
      const rows = box(need('[data-testid="needs-you-foot-rows"]'))
      const foot = box(need('[data-testid="needs-you-foot"]'))
      const lower = need('.sheet').getBoundingClientRect().bottom
      // Every answer of the foot, as high as it is and as far from the sheet's lower edge as it stands.
      const answers = Array.from(document.querySelectorAll<HTMLElement>('[data-testid="needs-you-foot"] [data-option]')).map(
        (each) => [Math.round(box(each).height * 2) / 2, Math.round((lower - box(each).bottom) * 2) / 2]
      )
      return {
        state: need('[data-testid="needs-you-sheet"]').getAttribute('data-keyboard'),
        header: box(need('.sheet > .dialog-header')).height,
        rows: rows.height,
        // The sentence stands in the foot, the block that commits: whole inside the foot and the sheet.
        sentenceShown: sentence.top >= foot.top - 0.5 && sentence.bottom <= Math.min(foot.bottom, lower) + 0.5,
        answers
      }
    })
  const resting = await looks()
  expect(resting.sentenceShown, 'the safety sentence is shown with no keyboard').toBe(true)
  expect(resting.answers.length, 'the answers are drawn').toBeGreaterThan(0)
  await page.evaluate(() => {
    document.documentElement.style.setProperty('--keyboard', '160px')
  })
  await expect
    .poll(async () => page.getByTestId('sheet').boundingBox().then((box) => (box === null ? 0 : box.y + box.height)))
    .toBeLessThanOrEqual(844 - 160 + 1)
  const raised = await looks()
  expect(raised.state, 'an approval has no keyboard state').toBeNull()
  expect(raised.header, 'its head is as it was').toBeCloseTo(resting.header, 0)
  expect(raised.sentenceShown, 'its safety sentence is shown').toBe(true)
  expect(raised.rows, 'its rows are as they were').toBeCloseTo(resting.rows, 0)
  expect(raised.answers, 'its answers are as they were').toEqual(resting.answers)
})

test.describe('Focus after a question', () => {
  test.use({ hasTouch: true, viewport: { width: 375, height: 568 } })

  for (const removed of [false, true]) {
    test(removed ? 'keeps the inbox in place after the question leaves' : 'returns to the tapped Review control', async ({ page }) => {
      await page.goto('/harness.html?surface=ios&tab=attention')
      const main = page.locator('.m-main')
      const reviews = page.getByTestId('needs-you-list').locator('[data-review]')
      await page.getByTestId('needs-you-list').waitFor()
      const key = await page.evaluate((session) => {
        const host = window.krTestHost
        if (!host || '__TAURI_INTERNALS__' in window) throw new Error('Expected the scripted host')
        const { records } = host
        const question = records.attentionItem('attention.pending_input')
        records.raiseNotices(session, 17)
        for (let i = 0; i < 18; i++) {
          const item = records.attentionItem('attention.application_notice')
          const time = String(Number(question.last_seen_ms) + (i < 9 ? 1 : -1) * (i + 1) * 100)
          Object.assign(item, {
            rule: 'attention.input_idle_reminder', source: 'questions', trusted: true,
            first_seen_ms: time, last_seen_ms: time, session_id: session
          })
        }
        return question.key
      }, SESSION_MAIN)
      await readNow(page)
      await expect(reviews).toHaveCount(20)
      const opener = page.locator(`[data-review][data-attention="${key}"]`)
      await opener.evaluate(async (button, missing) => {
        await document.fonts.ready
        button.scrollIntoView({ block: 'center', behavior: 'instant' })
        // A tap in WKWebView can give focus to main before the click.
        if (!missing) {
          button.addEventListener('click', () => button.closest('main')?.focus({ preventScroll: true }), { once: true })
        }
      }, removed)
      await expect(opener).toBeInViewport({ ratio: 1 })
      await opener.tap()
      const close = page.getByRole('button', { name: 'Close item', exact: true })
      await expect(page.getByTestId('sheet')).toHaveAttribute('data-presentation', 'here')
      await expect(page.getByTestId('question')).toBeVisible()
      await expect(close).toBeFocused()
      if (removed) {
        await page.evaluate(() => {
          const question = window.krTestHost!.records.attentionItem('attention.pending_input')
          Object.assign(question, { acknowledged: true })
        })
        await readNow(page)
        await expect(opener).toHaveCount(0)
      }
      await expect(reviews.first()).not.toBeInViewport()
      const before = await main.evaluate((el) => el.scrollTop)
      expect(before).toBeGreaterThan(100)
      await close.tap()
      await expect(page.getByTestId('sheet')).toHaveCount(0)
      await expect(removed ? main : opener).toBeFocused()
      expect(await main.evaluate((el) => el.scrollTop)).toBe(before)
      expect(await page.evaluate(() => window.krTestHost!.questions.sent.length)).toBe(0)
    })
  }
})
