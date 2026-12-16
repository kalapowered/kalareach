/**
 * The clock of each answer of the phone's answer sheet, through the real sheet in a page. After each
 * movement that the sheet itself or a person makes (the end of the opening motion, a drag of the grip and
 * its return, the sheet's own scroll to the answers, a person's scroll of a part that holds an answer, a
 * change of the keyboard's height, a scroll of the request that leaves the block where it is), a press
 * inside the settle time sends nothing and the line says why, and a press well after it sends exactly one.
 * A refused press starts the clocks again, so a press soon after a refusal sends nothing as well, and a
 * press after the time, with nothing moved, commits. Each case asserts its claim last: the count of answers
 * that the host was given, and the line.
 */

import { expect, test, type Locator, type Page } from './page-errors'

import { PRESENTATION_DEADLINE } from './bounds'
import { moveTheRequestOutOfTheTable, nameTheRequest } from './named-request'
import { defineSeenRoom, type SeenRoom } from './seen-room'
import { noteForm, pressIn, showAnswer, type Form } from './answer-press'
import { TAP } from './tap'

const APPROVAL = 'attention.pending_approval'
const QUESTION = 'attention.pending_input'

/** The largest accessibility size's body text, 53 points, against 17 at the default setting. */
const LARGEST = 53 / 17

/** A press this long after a movement lies inside the settle time (500 ms) with room to spare. */
const INSIDE = 100

/** A press this long after the last movement or refusal comes after the settle time with room to spare. */
const AFTER = 700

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

/** Records every answer that the page gives the host. */
async function recordAnswers(page: Page): Promise<void> {
  await page.evaluate(() => {
    const records = window.krTestHost?.records as unknown as
      | { respond: (params: { resource_id: string; option_id: string }, unconfirmed: boolean) => unknown }
      | undefined
    if (records === undefined) throw new Error('the host is not held')
    const given: string[] = []
    Object.assign(window, { answersGiven: given })
    const respond = records.respond.bind(records)
    records.respond = (params, unconfirmed) => {
      given.push(`${params.resource_id}:${params.option_id}`)
      return respond(params, unconfirmed)
    }
  })
}

const sent = (page: Page) =>
  page.evaluate(() => (window as unknown as { answersGiven?: string[] }).answersGiven?.length ?? 0)

const sentQuestions = (page: Page) => page.evaluate(() => window.krTestHost?.questions.sent.length ?? 0)

const refusedLine = (page: Page) => page.getByTestId('needs-you-refused')

/** The line that a press inside the settle time is refused with. */
const MOVED = /the sheet had just moved/

/** Opens the inbox at a size and the sheet of the item that `rule` raised, at rest and its answers still. */
async function openSheet(page: Page, size: { readonly width: number; readonly height: number }, rule: string): Promise<void> {
  await page.setViewportSize(size)
  await page.goto('/harness.html?surface=ios&tab=attention')
  // An approval is drawn with its pair only where the table names the request.
  if (rule === APPROVAL) await nameTheRequest(page)
  await page.locator(`[data-attention^="${rule}"]`).first().click()
  await expect(page.getByTestId('sheet')).toHaveAttribute('data-presentation', 'here', { timeout: PRESENTATION_DEADLINE })
  await expect(page.getByTestId('needs-you-sheet')).toHaveAttribute('data-settled', 'true')
  await defineSeenRoom(page)
}

/** Resolves in the page as soon as the sheet has come to rest over the screen: no polling from outside. */
const comesToRest = (page: Page) =>
  page.evaluate(
    () =>
      new Promise<void>((resolve) => {
        const sheet = document.querySelector('[data-testid="sheet"]')
        if (sheet === null) throw new Error('the sheet is not drawn')
        if (sheet.getAttribute('data-presentation') === 'here') {
          resolve()
          return
        }
        const watch = new MutationObserver(() => {
          if (sheet.getAttribute('data-presentation') === 'here') {
            watch.disconnect()
            resolve()
          }
        })
        watch.observe(sheet, { attributes: true, attributeFilter: ['data-presentation'] })
      })
  )

/**
 * Presses the allowing answer of the pair, held for the length of a tap, in the form that the sheet has at the size of
 * the case ('fits' unless the case says so): the press is asserted to come in that form and from a pointer, or from no
 * pointer where the case says that the answer lies out of view.
 */
const pressAllow = (page: Page, form: Form = 'fits', by: 'a pointer' | 'no pointer' = 'a pointer') =>
  pressIn(page, page.locator('.approval-pair [data-option]').last(), form, by)

/** What the press at `INSIDE` and the press at `AFTER` do, asserted last: nothing, then exactly one. */
async function pressInsideThenAfter(page: Page, form: Form = 'fits'): Promise<void> {
  await page.waitForTimeout(INSIDE)
  await pressAllow(page, form)
  await expect(refusedLine(page), 'the press inside the time says why nothing was sent').toBeVisible()
  await expect(refusedLine(page)).toContainText(MOVED)
  expect(await sent(page), 'the press inside the time sent nothing').toBe(0)
  await page.waitForTimeout(AFTER)
  await pressAllow(page, form)
  await expect.poll(() => sent(page), { message: 'the press after the time sends the pressed answer once' }).toBe(1)
}

test('the end of the opening motion: a press inside the time sends nothing, and one after it sends one', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 })
  await page.goto('/harness.html?surface=ios&tab=attention')
  await nameTheRequest(page)
  await recordAnswers(page)
  await page.locator(`[data-attention^="${APPROVAL}"]`).first().click()
  await page.getByTestId('sheet').waitFor()
  const answer = page.locator('.approval-pair [data-option]').last()
  await pressAfterRefusal(page, answer, await pressAfterOpening(page, answer), 'fits')
})

test('a stationary tap on the grip during arrival lets the answers settle', async ({ page }) => {
  const from = Date.now()
  await page.clock.install({ time: new Date(from - 60_000) })
  await page.clock.pauseAt(new Date(from))
  await page.setViewportSize({ width: 390, height: 844 })
  await page.goto('/harness.html?surface=android&tab=attention')
  await nameTheRequest(page)
  await recordAnswers(page)
  await page.locator(`[data-attention^="${APPROVAL}"]`).first().click()
  const sheet = page.getByTestId('sheet')
  await expect(sheet).toHaveAttribute('data-presentation', 'arriving')
  await page.clock.runFor(96)
  const grip = await page.getByTestId('sheet-grip').boundingBox()
  if (grip === null) throw new Error('the grip has no rectangle')
  const offset = () => sheet.evaluate((node) => {
    const transform = getComputedStyle(node).transform
    return transform === 'none' ? 0 : new DOMMatrix(transform).m42
  })
  const held = await offset()
  expect(held).toBeGreaterThan(1)
  await page.mouse.move(grip.x + grip.width / 2, grip.y + grip.height / 2)
  await page.mouse.down()
  await page.clock.runFor(160)
  expect(await offset()).toBeCloseTo(held, 2)
  await page.mouse.up()
  await page.clock.runFor(1_100)
  await expect(sheet, 'The grip resumes the interrupted arrival').toHaveAttribute('data-presentation', 'here')
  expect(await offset()).toBe(0)
  await page.clock.resume()
  await expect(page.getByTestId('needs-you-sheet')).toHaveAttribute('data-settled', 'true')
  expect(await sent(page)).toBe(0)
})

test('a drag of the grip and its return: the grip moves the sheet, and a press inside the time sends nothing', async ({ page }) => {
  await openSheet(page, { width: 390, height: 844 }, APPROVAL)
  await recordAnswers(page)
  await page.waitForTimeout(AFTER)
  const grip = await page.locator('.sheet-grip').boundingBox()
  if (grip === null) throw new Error('the grip has no rectangle')
  const x = grip.x + grip.width / 2
  const y = grip.y + grip.height / 2
  const before = await page.locator('.sheet').evaluate((element) => element.getBoundingClientRect().top)
  await page.mouse.move(x, y)
  await page.mouse.down()
  await page.mouse.move(x, y + 40, { steps: 5 })
  const during = await page.locator('.sheet').evaluate((element) => element.getBoundingClientRect().top)
  expect(during, 'a drag of the grip moves the sheet').toBeGreaterThan(before + 10)
  // A finger that stops before it lifts has no speed to throw the sheet away with: the release lets it return.
  await page.waitForTimeout(250)
  await page.mouse.up()
  await comesToRest(page)
  await pressInsideThenAfter(page)
})

test('the sheet scrolls to the answers by itself after a refused press: a press inside the time sends nothing', async ({ page }) => {
  await withSystemTextScale(page, LARGEST)
  await openSheet(page, { width: 320, height: 568 }, APPROVAL)
  await recordAnswers(page)
  await page.evaluate(() => {
    const sheet = document.querySelector<HTMLElement>('.sheet')
    if (sheet !== null) sheet.scrollTop = 0
  })
  await page.waitForTimeout(AFTER)
  const atStart = await page.evaluate(() => {
    const { seen } = window as unknown as { seen: SeenRoom }
    const allow = document.querySelector('.approval-pair [data-option]:last-child')
    return allow !== null && seen.whole(allow)
  })
  expect(atStart, 'the allowing answer is out of view at the sheet start').toBe(false)

  const answer = page.locator('.approval-pair [data-option]').last()
  await watchScroll(page, answer)
  // The offscreen activation must reveal the whole pair without sending the answer.
  await pressAllow(page, 'scrolls', 'no pointer')
  await expect(refusedLine(page), 'the first press says why nothing was sent').toBeVisible()
  expect(await sent(page), 'the first press sent nothing').toBe(0)

  const id = await pressAfterScroll(page, answer)
  expect(await sent(page), 'a press inside the time after the sheet scrolled by itself sent nothing').toBe(0)
  await pressAfterRefusal(page, answer, id, 'scrolls')
})

test('a person scrolls a part that holds an answer, and no list names it: a press inside the time sends nothing', async ({
  page
}) => {
  await withSystemTextScale(page, LARGEST)
  await openSheet(page, { width: 320, height: 568 }, APPROVAL)
  await recordAnswers(page)
  expect(
    await page.getByTestId('needs-you-sheet').getAttribute('data-fit'),
    'the block does not fit here, so the sheet scroll carries the answers'
  ).toBe('scrolls')
  // The sheet stands at its end with the whole set in view and the answers still.
  await page.evaluate(() => {
    const sheet = document.querySelector<HTMLElement>('.sheet')
    if (sheet !== null) sheet.scrollTop = sheet.scrollHeight - sheet.clientHeight
  })
  await page.waitForTimeout(AFTER)
  const set = await page.evaluate(() => {
    const { seen } = window as unknown as { seen: SeenRoom }
    return ['.approval-pair [data-option]:first-child', '.approval-pair [data-option]:last-child', '[data-testid="approval-authority"]'].map(
      (selector) => {
        const found = document.querySelector(selector)
        return found !== null && seen.whole(found)
      }
    )
  })
  expect(set, 'the set is whole at the sheet end before the person scrolls').toEqual([true, true, true])
  // The person scrolls the sheet up a little and back, each in its own frame; every answer is where it was.
  await page.evaluate(async () => {
    const sheet = document.querySelector<HTMLElement>('.sheet')
    if (sheet === null) return
    const end = sheet.scrollTop
    const frame = () => new Promise<void>((resolve) => requestAnimationFrame(() => resolve()))
    sheet.scrollTop = end - 40
    await frame()
    await frame()
    sheet.scrollTop = end
    await frame()
  })
  await pressInsideThenAfter(page, 'scrolls')
})

test('a keyboard of another height under a question: a press on Send answer inside the time sends nothing', async ({ page }) => {
  await openSheet(page, { width: 390, height: 844 }, QUESTION)
  await page.getByTestId('question').first().getByRole('radio').first().check()
  const send = page.getByTestId('question-send')
  await expect(send).toBeEnabled()
  await page.evaluate(() => document.documentElement.style.setProperty('--keyboard', '200px'))
  await showAnswer(page, send)
  await noteForm(page, 'fits')

  // A click with a hold first waits for a pointer move. Park the pointer at
  // the future centre before the keyboard grows, then verify the actual hit.
  const rise = 60
  const point = await send.evaluate((button, delta) => {
    const box = button.getBoundingClientRect()
    return { x: box.left + box.width / 2, y: box.top + box.height / 2 - delta }
  }, rise)
  await page.mouse.move(point.x, point.y)
  const timing = await send.evaluate(async (button, { inside, rise, point }) => {
    const { seen } = window as unknown as { seen: SeenRoom }
    const before = button.getBoundingClientRect().top
    const root = document.documentElement
    if (root.style.getPropertyValue('--keyboard') !== '200px') throw new Error('The first keyboard moved')
    const changed = performance.now()
    root.style.setProperty('--keyboard', `${String(200 + rise)}px`)
    const moved = await new Promise<number>((resolve) => requestAnimationFrame(resolve))
    const top = button.getBoundingClientRect().top
    if (Math.abs(before - top - rise) > 1) throw new Error(`Send moved from ${before} to ${top}`)

    // A slow frame can already account for the whole interval. Waiting for
    // another frame would make a late press indistinguishable from a bad guard.
    const remaining = Math.ceil(moved + inside - performance.now())
    if (remaining > 0) await new Promise<void>((resolve) => setTimeout(resolve, remaining))
    const box = button.getBoundingClientRect()
    if (box.top !== top || !seen.whole(button) || !seen.found(button) ||
        Math.abs(box.left + box.width / 2 - point.x) > 1 || Math.abs(box.top + box.height / 2 - point.y) > 1 ||
        !button.contains(document.elementFromPoint(point.x, point.y))) {
      throw new Error('Send did not stay under the pointer above the second keyboard')
    }
    button.addEventListener('pointerdown', (event) => {
      const sheet = document.querySelector('[data-testid="needs-you-sheet"]')
      Object.assign(window, { answerPress: {
        moved, stamp: event.timeStamp, received: performance.now(), trusted: event.isTrusted,
        form: sheet?.getAttribute('data-fit'), settled: sheet?.getAttribute('data-settled'),
        top: button.getBoundingClientRect().top
      } })
    }, { once: true, capture: true })
    return { changed, moved, top, ready: performance.now() }
  }, { inside: INSIDE, rise, point })
  await page.mouse.down()
  await page.waitForTimeout(TAP)
  await page.mouse.up()
  const press = await page.evaluate(() => (window as unknown as {
    answerPress: { moved: number; stamp: number; received: number; trusted: boolean; form: string; settled: string; top: number }
  }).answerPress)
  console.log('Send answer timing', { ...timing, ...press })
  expect(press).toMatchObject({ trusted: true, form: 'fits', top: timing.top })
  expect(press.stamp - press.moved).toBeGreaterThanOrEqual(INSIDE)
  expect(press.stamp - press.moved, 'pointer down before the 500 ms settle time').toBeLessThan(500)
  expect(press.received - press.moved, 'the page received the press inside the time').toBeLessThan(500)
  await expect(refusedLine(page), 'the press inside the time says why nothing was sent').toBeVisible()
  await expect(refusedLine(page)).toContainText(MOVED)
  expect(await sentQuestions(page), 'the press inside the time sent nothing').toBe(0)
  await showAnswer(page, send)
  expect(await sentQuestions(page), 'the refusal did not send a delayed answer').toBe(0)
  await pressIn(page, send, 'fits')
  await expect.poll(() => sentQuestions(page), { message: 'the press after the time sends the answer once' }).toBe(1)
})

test('a scroll of the request that leaves the block where it is starts no clock: a press at once sends one', async ({ page }) => {
  await openSheet(page, { width: 390, height: 600 }, APPROVAL)
  await recordAnswers(page)
  const room = await page.evaluate(() => {
    const sheet = document.querySelector<HTMLElement>('.sheet')
    return {
      fit: document.querySelector('[data-testid="needs-you-sheet"]')?.getAttribute('data-fit') ?? null,
      scrollable: sheet === null ? 0 : sheet.scrollHeight - sheet.clientHeight
    }
  })
  expect(room.fit, 'the block fits, so it stands where it is while the request goes by').toBe('fits')
  expect(room.scrollable, 'the request has more than the room shows').toBeGreaterThan(20)
  await page.waitForTimeout(AFTER)
  await page.evaluate(async () => {
    const sheet = document.querySelector<HTMLElement>('.sheet')
    if (sheet === null) return
    sheet.scrollTop = 40
    await new Promise<void>((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve())))
  })
  await page.waitForTimeout(INSIDE)
  await pressAllow(page)
  await expect.poll(() => sent(page), { message: 'a press inside the time after a scroll of the request sends one' }).toBe(1)
  await expect(refusedLine(page), 'the press was not refused').toHaveCount(0)
})

/** Takes the sentence's top out of the room that a person sees, by a visual viewport that begins below it. */
async function cutSentence(page: Page): Promise<void> {
  await page.evaluate(() => {
    const target = document.querySelector('[data-testid="approval-authority"]')
    if (target === null) throw new Error('the sentence is not drawn')
    const at = target.getBoundingClientRect()
    Object.defineProperty(window, 'visualViewport', {
      configurable: true,
      value: {
        offsetLeft: 0,
        offsetTop: at.top + 3,
        width: window.innerWidth,
        height: window.innerHeight,
        scale: 1,
        addEventListener: () => undefined,
        removeEventListener: () => undefined
      }
    })
  })
}

/** Puts the whole screen back as the visual viewport, with nothing on the page moved. */
async function putRoomBack(page: Page): Promise<void> {
  await page.evaluate(() => {
    Object.defineProperty(window, 'visualViewport', {
      configurable: true,
      value: {
        offsetLeft: 0,
        offsetTop: 0,
        width: window.innerWidth,
        height: window.innerHeight,
        scale: 1,
        addEventListener: () => undefined,
        removeEventListener: () => undefined
      }
    })
  })
}

/**
 * Notes, at every pointer down and pointer up on the page, the allowing answer's rectangle, the room that the
 * refusal's line has and the line itself, so that a press which is refused twice says what moved under it.
 */
async function notePresses(page: Page): Promise<void> {
  await page.evaluate(() => {
    const notes: string[] = []
    Object.assign(window, { pressNotes: notes })
    const note = (when: string) => {
      const answers = Array.from(document.querySelectorAll<HTMLElement>('.approval-pair [data-option]'))
      const answer = answers[answers.length - 1]
      const slot = document.querySelector('[data-testid="needs-you-line"]')
      const line = document.querySelector('[data-testid="needs-you-refused"]')
      const at = answer?.getBoundingClientRect()
      const settled = document.querySelector('[data-testid="needs-you-sheet"]')?.getAttribute('data-settled')
      notes.push(
        `${when} at ${performance.now().toFixed(0)} ms, settled ${String(settled)}: answer top ${String(at?.top.toFixed(2))} bottom ${String(
          at?.bottom.toFixed(2)
        )}, slot height ${String(slot?.getBoundingClientRect().height.toFixed(2))}, line ${
          line === null ? 'none' : `${line.getBoundingClientRect().height.toFixed(2)} high: ${JSON.stringify(line.textContent)}`
        }`
      )
    }
    document.addEventListener('pointerdown', () => note('pointer down'), true)
    document.addEventListener('pointerup', () => note('pointer up'), true)
  })
}

/** What `notePresses` noted, and the line that stands at the end. */
const pressNotes = (page: Page) =>
  page.evaluate(() => {
    const notes = (window as unknown as { pressNotes?: string[] }).pressNotes ?? []
    const line = document.querySelector('[data-testid="needs-you-refused"]')
    return [...notes, `at the end: line ${line === null ? 'none' : JSON.stringify(line.textContent)}`].join('\n')
  })

/** A press that is refused for a cut sentence, with the room put back and nothing on the page moved. */
async function refusedOnce(page: Page): Promise<void> {
  await openSheet(page, { width: 390, height: 844 }, APPROVAL)
  await recordAnswers(page)
  await notePresses(page)
  await page.waitForTimeout(AFTER)
  await cutSentence(page)
  await pressAllow(page)
  await expect(refusedLine(page), 'the first press says why nothing was sent').toBeVisible()
  // The room is cut on an upright screen with no keyboard, and the sheet has the way to the terminal.
  await expect(refusedLine(page), 'an upright screen with no keyboard and no room says so').toContainText('There is no room to answer here.')
  await expect(refusedLine(page).getByRole('button', { name: 'Open terminal' }), 'the way to the terminal stands in the line').toBeVisible()
  expect(await sent(page), 'the first press sent nothing').toBe(0)
  await putRoomBack(page)
}

test('a press less than the settle time after a refusal sends nothing and shows its line', async ({ page }) => {
  await refusedOnce(page)
  await page.waitForTimeout(INSIDE)
  await pressAllow(page)
  await expect(refusedLine(page), 'the second press shows a line').toBeVisible()
  expect(await sent(page), 'a press inside the time after a refusal sent nothing').toBe(0)
})

test('a press at the settle time after a refusal, with nothing moved, commits', async ({ page }) => {
  await refusedOnce(page)
  await page.waitForTimeout(AFTER)
  await pressAllow(page)
  try {
    await expect.poll(() => sent(page), { message: 'a person who waits is never refused twice for one movement' }).toBe(1)
  } catch (error) {
    throw new Error(`${String(error)}\nwhat the presses saw:\n${await pressNotes(page)}`, { cause: error })
  }
})

test('a refused press, then three rounds of a held press at the settle time: the held press is never refused, and each sends one', async ({
  page
}) => {
  test.setTimeout(90_000)
  for (const round of [1, 2, 3]) {
    // Each round is a sheet of its own: the press that commits closes the sheet.
    await refusedOnce(page)
    await page.waitForTimeout(AFTER)
    await pressAllow(page)
    try {
      await expect.poll(() => sent(page), { message: `round ${String(round)}: a held press at the settle time after a refusal is never refused` }).toBe(1)
    } catch (error) {
      throw new Error(`${String(error)}\nwhat the presses saw:\n${await pressNotes(page)}`, { cause: error })
    }
  }
})

/** A rectangle by its four edges. */
interface Edges {
  readonly left: number
  readonly top: number
  readonly right: number
  readonly bottom: number
}

/** How far an edge may differ between two readings of one rectangle: the quarter of a pixel that the sheet declares. */
const SAME_PLACE = 0.25

/** What the page holds for a case that reads the allowing answer's place: its readings and the reading itself. */
interface Readings {
  readonly resting: () => Edges
  readonly slot: () => number
  readonly kept: Record<string, Edges | undefined>
}

/**
 * Defines in the page the reading of the allowing answer at its resting size (a pressed answer is drawn a
 * little smaller about its centre, and the sheet judges it at the size it has at rest), the reading of the
 * line's slot, and a note of the answer's place at the start and at the release of the next press.
 */
async function defineReadings(page: Page): Promise<void> {
  await page.evaluate(() => {
    const resting = (): Edges => {
      const answers = Array.from(document.querySelectorAll<HTMLElement>('.approval-pair [data-option]'))
      const answer = answers[answers.length - 1]
      if (answer === undefined) throw new Error('the allowing answer is not drawn')
      const at = answer.getBoundingClientRect()
      const { a, d } = new DOMMatrixReadOnly(getComputedStyle(answer).transform)
      const across = at.width / (a > 0 ? a : 1) / 2
      const down = at.height / (d > 0 ? d : 1) / 2
      const x = (at.left + at.right) / 2
      const y = (at.top + at.bottom) / 2
      return { left: x - across, top: y - down, right: x + across, bottom: y + down }
    }
    const slot = (): number => document.querySelector('[data-testid="needs-you-line"]')?.getBoundingClientRect().height ?? Number.NaN
    const kept: Record<string, Edges | undefined> = {}
    Object.assign(window, { readings: { resting, slot, kept } satisfies Readings })
  })
}

/** Notes the allowing answer's place at the start and at the release of the next press, before the sheet reacts to either. */
async function noteTheNextPress(page: Page): Promise<void> {
  await page.evaluate(() => {
    const { readings } = window as unknown as { readings: Readings }
    document.addEventListener(
      'pointerdown',
      () => {
        readings.kept.start = readings.resting()
      },
      { capture: true, once: true }
    )
    document.addEventListener(
      'pointerup',
      () => {
        readings.kept.release = readings.resting()
      },
      { capture: true, once: true }
    )
  })
}

const readAnswer = (page: Page) => page.evaluate(() => (window as unknown as { readings: Readings }).readings.resting())
const readSlot = (page: Page) => page.evaluate(() => (window as unknown as { readings: Readings }).readings.slot())
const readNoted = (page: Page) => page.evaluate(() => (window as unknown as { readings: Readings }).readings.kept)

/** The largest distance by which an edge of `now` lies from the same edge of `was`. */
const farthest = (was: Edges, now: Edges): number =>
  Math.max(
    Math.abs(was.left - now.left),
    Math.abs(was.top - now.top),
    Math.abs(was.right - now.right),
    Math.abs(was.bottom - now.bottom)
  )

/**
 * Takes the left edge of the room that a person sees to the pair's left edge, plus three pixels: both
 * answers are cut at the side, which no scroll mends, so the room needs no keyboard and no turn.
 */
async function cutSideways(page: Page): Promise<void> {
  await page.evaluate(() => {
    const pair = document.querySelector('.approval-pair')
    if (pair === null) throw new Error('the pair is not drawn')
    Object.defineProperty(window, 'visualViewport', {
      configurable: true,
      value: {
        offsetLeft: pair.getBoundingClientRect().left + 3,
        offsetTop: 0,
        width: window.innerWidth,
        height: window.innerHeight,
        scale: 1,
        addEventListener: () => undefined,
        removeEventListener: () => undefined
      }
    })
  })
}

for (const size of [
  { width: 390, height: 844, scale: 1, bring: false, form: 'fits' },
  { width: 320, height: 568, scale: LARGEST, bring: true, form: 'scrolls' }
] as const) {
  test(`a refusal's line, with the way to the terminal in it, moves no answer at ${String(size.width)} by ${String(size.height)}: the next press sees the answer where it stood, and commits once`, async ({
    page
  }) => {
    await withSystemTextScale(page, size.scale)
    await openSheet(page, size, APPROVAL)
    await recordAnswers(page)
    await defineReadings(page)
    const allow = page.locator('.approval-pair [data-option]').last()
    if (size.bring) {
      // At this size the set is out of view at the sheet's start: a press with no pointer brings it in.
      await page.evaluate(() => {
        const sheet = document.querySelector<HTMLElement>('.sheet')
        if (sheet !== null) sheet.scrollTop = 0
      })
      await page.waitForTimeout(AFTER)
      await allow.evaluate((element) => (element as HTMLElement).click())
      await expect(refusedLine(page), 'the set is brought into view').toContainText(/now show in full/)
    }
    await page.waitForTimeout(AFTER)
    const before = await readAnswer(page)
    const slotBefore = await readSlot(page)
    // The refusal, by a pointer: the room is cut at the side, where no scroll helps.
    await cutSideways(page)
    await pressAllow(page, size.form)
    await expect(refusedLine(page), 'the refusal says that there is no room').toContainText('There is no room to answer here.')
    await expect(refusedLine(page).getByRole('button', { name: 'Open terminal' }), 'the way to the terminal stands in the line').toBeVisible()
    const standing = await readAnswer(page)
    const slotStanding = await readSlot(page)
    // The next press: the room is whole again, the settle time has run, and the press is held.
    await putRoomBack(page)
    await page.waitForTimeout(AFTER)
    await noteTheNextPress(page)
    const at = await allow.evaluate((element) => {
      const box = element.getBoundingClientRect()
      const x = box.left + box.width / 2
      const y = box.top + box.height / 2
      const found = document.elementFromPoint(x, y)
      return { x, y, lands: found !== null && element.contains(found) }
    })
    expect(at.lands, 'a finger at the answer finds it').toBe(true)
    await page.mouse.move(at.x, at.y)
    await page.mouse.down()
    await page.waitForTimeout(TAP)
    const held = await readAnswer(page)
    expect(await refusedLine(page).count(), 'the line that the refusal left still stands while the next press is held').toBe(1)
    await page.mouse.up()
    const noted = await readNoted(page)
    const readings = { before, standing, start: noted.start, held, release: noted.release }
    const where = JSON.stringify({ ...readings, slotBefore, slotStanding })
    for (const [when, now] of Object.entries(readings)) {
      expect(now, `the answer was read ${when}: ${where}`).toBeDefined()
      if (now !== undefined) {
        expect(farthest(before, now), `the answer at ${when} stands where it stood before the refusal: ${where}`).toBeLessThanOrEqual(SAME_PLACE)
      }
    }
    expect(Math.abs(slotStanding - slotBefore), `the line's room is the same with and without the line: ${where}`).toBeLessThanOrEqual(SAME_PLACE)
    await expect.poll(() => sent(page), { message: 'the press after the refusal commits once' }).toBe(1)
  })
}

test('the end of a lock on the request: a press inside the time sends nothing, and one after it sends one', async ({ page }) => {
  await openSheet(page, { width: 390, height: 844 }, APPROVAL)
  await recordAnswers(page)
  // The host does not take the first answer: the request locks while the answer is on its way and unlocks at
  // the reply, and stays pending (the answer never reaches the host's own record of the request).
  await page.evaluate(() => {
    const records = window.krTestHost?.records as unknown as
      | { respond: (params: { resource_id: string; option_id: string }, unconfirmed: boolean) => unknown }
      | undefined
    if (records === undefined) throw new Error('the host is not held')
    const respond = records.respond.bind(records)
    const given = (window as unknown as { answersGiven: string[] }).answersGiven
    let refusing = true
    records.respond = (params, unconfirmed) => {
      if (!refusing) return respond(params, unconfirmed)
      refusing = false
      given.push(`${params.resource_id}:${params.option_id}`)
      const action = 'c4c4c4c4-0000-4000-8000-000000000001'
      return {
        receipt: {
          accepted_deadline_ms: null,
          action_id: action,
          actor_id: 'phone',
          error: null,
          method: 'agent.approval.respond',
          method_version: 1,
          payload_digest: '',
          reason: null,
          revision: '1',
          state: 'refused',
          updated_at_ms: '0'
        },
        value: null,
        action_id: action,
        answer_lost: false
      }
    }
  })
  // The answers take a press only after they have stood still, by two clocks: the sheet's own state (`data-settled`)
  // and each answer's own watch of its place, which a move that no listed cause names starts again and which the
  // state does not show. The first press waits until the answer has stood still for longer than the settle time, and
  // for the state; where the answer moved on the way, the case says where. A press that did not reach the host says
  // what the sheet's refusal line read.
  const allow = page.locator('.approval-pair [data-option]').last()
  const shown = await showAnswer(page, allow)
  if (shown.moves.length > 0) console.log(`ANSWER-MOVED before the first press, as time since the wait began: ${shown.moves.join('; ')}`)
  await pressAllow(page)
  try {
    await expect.poll(() => sent(page), { message: 'the first press reached the host' }).toBe(1)
  } catch (error) {
    const said = await refusedLine(page).allTextContents()
    throw new Error(`the first press did not reach the host; the refusal line reads ${JSON.stringify(said)}`, { cause: error })
  }
  await expect(page.locator('.approval-pair [data-option]').last(), 'the answers are free again at the reply').toBeEnabled()
  await page.waitForTimeout(INSIDE)
  await pressAllow(page)
  await expect(refusedLine(page), 'the press inside the time after the lock ended says why nothing was sent').toContainText(MOVED)
  expect(await sent(page), 'a press inside the time after the lock ended sent nothing more').toBe(1)
  await page.waitForTimeout(AFTER)
  await pressAllow(page)
  await expect.poll(() => sent(page), { message: 'the press after the time sends the pressed answer once more' }).toBe(2)
})

test('a new shape of the same request: a press inside the time sends nothing, and one after it sends one', async ({ page }) => {
  await openSheet(page, { width: 390, height: 844 }, APPROVAL)
  await recordAnswers(page)
  await expect(page.locator('.approval-pair'), 'the table names the request: a pair').toHaveCount(1)
  await moveTheRequestOutOfTheTable(page)
  await expect(page.locator('.approval-pair'), 'the same answers now stand all alike').toHaveCount(0)
  const first = page.locator('[data-option="accept"]')
  await page.waitForTimeout(INSIDE)
  await pressIn(page, first, 'fits')
  await expect(refusedLine(page), 'the press inside the time says why nothing was sent').toContainText(MOVED)
  expect(await sent(page), 'the press inside the time sent nothing').toBe(0)
  await page.waitForTimeout(AFTER)
  await pressIn(page, first, 'fits')
  await expect.poll(() => sent(page), { message: 'the press after the time sends the pressed answer once' }).toBe(1)
})

interface OpeningSample {
  here: number
  opened?: boolean
  down?: { stamp: number; received: number; trusted: boolean; form?: string; settled?: string; id: string }
  later?: { stamp: number; received: number; trusted: boolean; form?: string; settled?: string; id: string; still: boolean }
}

/** Use the first opening to locate the answer. Park the pointer before the measured opening. */
async function positionForOpening(page: Page, answer: Locator) {
  await comesToRest(page)
  await showAnswer(page, answer)
  const point = await answer.evaluate((button) => {
    const box = button.getBoundingClientRect()
    return {
      x: box.left + box.width / 2, y: box.top + box.height / 2,
      request: button.getAttribute('aria-describedby'), option: button.getAttribute('data-option')
    }
  })
  await page.keyboard.press('Escape')
  await expect(page.getByTestId('sheet')).toHaveCount(0)
  const review = page.locator(`[data-attention^="${APPROVAL}"] [data-review]`).first()
  await expect(review).toBeFocused()
  await page.mouse.move(point.x, point.y)
  expect(await sent(page), 'the first opening sent nothing').toBe(0)
  await review.evaluate((control) => {
    const sample: OpeningSample = { here: 0 }
    let pressed = false
    control.addEventListener('keydown', (event) => {
      pressed = event instanceof KeyboardEvent && event.isTrusted && event.key === 'Enter'
    }, { once: true })
    const ready = new Promise<void>((resolve) => {
      let moving = false
      const watch = new MutationObserver(() => {
        const phase = document.querySelector('.sheet')?.getAttribute('data-presentation')
        if (phase === 'arriving') moving = true
        if (phase !== 'here') return
        sample.here = performance.now()
        watch.disconnect()
        sample.opened = pressed && moving
        resolve()
      })
      watch.observe(document.body, {
        subtree: true, childList: true, attributes: true, attributeFilter: ['data-presentation']
      })
    })
    Object.assign(window, { openingSample: sample, openingReady: ready })
  })
  await page.keyboard.press('Enter')
  return point
}

async function pressAfterOpening(page: Page, answer: Locator): Promise<string> {
  const point = await positionForOpening(page, answer)
  // Keep the wait and the hit test in the page. Only the trusted press crosses the driver boundary.
  await page.evaluate(async ({ point, inside }) => {
    const { openingReady, openingSample: sample } = window as unknown as {
      openingReady: Promise<void>
      openingSample: OpeningSample
    }
    await openingReady
    if (!sample.here || !sample.opened) throw new Error('The keyboard did not open the moving sheet')
    const remaining = Math.ceil(sample.here + inside - performance.now())
    if (remaining > 0) await new Promise<void>((resolve) => setTimeout(resolve, remaining))
    const button = document.elementFromPoint(point.x, point.y)?.closest<HTMLElement>('.approval-pair [data-option]')
    if (!button || button.getAttribute('aria-describedby') !== point.request || button.dataset.option !== point.option) {
      throw new Error('The same request and option did not settle under the pointer')
    }
    if (performance.now() - sample.here >= 500) throw new Error('The pointer missed the early interval')
    const box = button.getBoundingClientRect()
    if (Math.abs(box.left + box.width / 2 - point.x) > 1 || Math.abs(box.top + box.height / 2 - point.y) > 1 ||
        !button.contains(document.elementFromPoint(point.x, point.y))) {
      throw new Error('The answer did not settle under the pointer')
    }
    const request = button.getAttribute('aria-describedby')
    const option = button.getAttribute('data-option')
    if (!request?.startsWith('approval-authority-') || !option) throw new Error('Missing request or option')
    const id = request.slice('approval-authority-'.length) + ':' + option
    button.addEventListener('pointerdown', (event) => {
      const received = performance.now()
      const sheet = document.querySelector<HTMLElement>('[data-testid="needs-you-sheet"]')
      sample.down = {
        stamp: event.timeStamp, received, trusted: event.isTrusted, id,
        form: sheet?.dataset.fit, settled: sheet?.dataset.settled
      }
    }, { capture: true, once: true })
  }, { point, inside: INSIDE })
  await page.mouse.down()
  await page.waitForTimeout(TAP)
  await page.mouse.up()
  const sample = await page.evaluate(() => (window as unknown as { openingSample: OpeningSample }).openingSample)
  const press = sample.down
  if (!press) throw new Error('The answer received no pointer press')
  console.log('Opening press', JSON.stringify(sample))
  expect(sample.opened).toBe(true)
  expect(press).toMatchObject({ trusted: true, form: 'fits', settled: 'false' })
  expect(press.stamp - sample.here).toBeGreaterThanOrEqual(INSIDE)
  expect(press.received - sample.here).toBeGreaterThanOrEqual(INSIDE)
  expect(press.stamp - sample.here, 'pointer down before the 500 ms settle time').toBeLessThan(500)
  expect(press.received - sample.here, 'the page received the press inside the time').toBeLessThan(500)
  await expect(refusedLine(page), 'the press inside the time says why nothing was sent').toBeVisible()
  await expect(refusedLine(page)).toContainText(MOVED)
  expect(await sent(page), 'the press inside the time sent nothing').toBe(0)
  return press.id
}

async function pressAfterRefusal(page: Page, answer: Locator, id: string, form: Form): Promise<void> {
  const other = page.locator('.approval-pair [data-option]').first()
  const sentence = page.getByTestId('approval-authority')
  // A late frame can record the end of the spring after the sheet already reports settled.
  // Start on a frame and measure the same three parts as the answer's own watch.
  const [timing] = await Promise.all([
    answer.evaluate(async (button, { after, same }) => {
      const authority = button.closest('.nu-foot')?.querySelector('[data-testid="approval-authority"]')
      const pair = button.closest('.approval-pair')?.querySelectorAll('[data-option]')
      if (!authority || !pair || pair.length !== 2 || pair[1] !== button) throw new Error('Missing answer pair')
      const parts = [button, authority, pair[0]]
      const edges = () => parts.flatMap((part) => {
        if (!part.isConnected) throw new Error('The request changed')
        const { top, bottom, left, right } = part.getBoundingClientRect()
        return [top, bottom, left, right]
      })
      let previous: number[] = []
      const unchanged = (next: number[]) => next.every((v, i) => Math.abs(v - previous[i]) <= same)
      const nextFrame = () => new Promise<number>((resolve) => requestAnimationFrame(resolve))
      const first = await nextFrame()
      let last = first
      let frame = first
      let frames = 1
      previous = edges()
      while (frame - last < after) {
        frame = await nextFrame()
        frames += 1
        const now = edges()
        if (!unchanged(now)) {
          last = frame
          previous = now
        }
        if (frame - first > 6000) throw new Error('The answers kept moving')
      }
      button.addEventListener('pointerdown', (event) => {
        const received = performance.now()
        const sheet = document.querySelector<HTMLElement>('[data-testid="needs-you-sheet"]')
        const { openingSample } = window as unknown as { openingSample: OpeningSample }
        const option = button.getAttribute('data-option') ?? ''
        openingSample.later = {
          stamp: event.timeStamp, received, trusted: event.isTrusted, still: unchanged(edges()),
          form: sheet?.dataset.fit, settled: sheet?.dataset.settled,
          id: authority.id.slice('approval-authority-'.length) + ':' + option
        }
      }, { capture: true, once: true })
      return { first, last, frame, frames }
    }, { after: AFTER, same: SAME_PLACE }),
    showAnswer(page, answer, { other, sentence })
  ])
  expect(await sent(page), 'the refusal did not send a delayed answer').toBe(0)
  await pressAllow(page, form)
  const later = await page.evaluate(() => (window as unknown as { openingSample: OpeningSample }).openingSample.later)
  if (!later) throw new Error('The later press did not reach the same answer')
  console.log('Later press', JSON.stringify({ ...timing, ...later }))
  expect(later).toMatchObject({ trusted: true, id, form, settled: 'true', still: true })
  expect(later.stamp - timing.last).toBeGreaterThanOrEqual(AFTER)
  expect(later.received - timing.last).toBeGreaterThanOrEqual(AFTER)
  await expect.poll(() => sent(page), { message: 'the press after the time sends the pressed answer once' }).toBe(1)
  await page.waitForTimeout(AFTER)
  expect(await page.evaluate(() => (window as unknown as { answersGiven: string[] }).answersGiven)).toEqual([id])
}

interface ScrollSample {
  baseline: number[][]
  id: string
  activation: number
  moved: number
  refused: number
  scroll: number
  frame?: { stamp: number; received: number; top: number; scroll: number }
  down?: {
    stamp: number; received: number; trusted: boolean; id: string; form?: string; settled?: string
    hit: boolean; top: number; scroll: number
  }
}

/** Move before the offscreen activation. The sheet brings the lower answer up to the bottom of its room. */
async function watchScroll(page: Page, answer: Locator): Promise<void> {
  const point = await answer.evaluate((button) => {
    const { seen } = window as unknown as { seen: SeenRoom }
    const box = button.getBoundingClientRect()
    return { x: box.left + box.width / 2, y: seen.room(button).bottom - box.height / 2 }
  })
  await page.mouse.move(point.x, point.y)
  await answer.evaluate(async (button, same) => {
    const sheet = button.closest<HTMLElement>('.sheet')
    if (!sheet) throw new Error('Missing sheet')
    const name = button.getAttribute('aria-describedby')
    const option = button.getAttribute('data-option')
    if (!name?.startsWith('approval-authority-') || !option) throw new Error('Missing request or option')
    const id = name.slice('approval-authority-'.length) + ':' + option
    const sample: ScrollSample = { baseline: [], id, activation: 0, moved: 0, refused: 0, scroll: 0 }
    Object.assign(window, { scrollSample: sample })
    const top = button.getBoundingClientRect().top
    for (let i = 0; i < 3; i++) {
      const frame = await new Promise<number>((resolve) => requestAnimationFrame(resolve))
      const box = button.getBoundingClientRect()
      sample.baseline.push([frame, performance.now(), box.top, sheet.scrollTop])
      if (sheet.scrollTop !== 0 || Math.abs(box.top - top) > same) throw new Error('The answer moved before activation')
    }
    button.addEventListener('click', (event) => {
      if (event.isTrusted || sheet.scrollTop !== 0) return
      sample.activation = performance.now()
    }, { capture: true, once: true })
    // The click bubbles after the synchronous scroll. The browser may dispatch its scroll event much later.
    document.addEventListener('click', () => {
      if (!sample.activation || sheet.scrollTop <= 0) return
      sample.moved = performance.now()
      sample.scroll = sheet.scrollTop
      requestAnimationFrame((stamp) => {
        sample.frame = { stamp, received: performance.now(), top: button.getBoundingClientRect().top, scroll: sheet.scrollTop }
      })
    }, { once: true })
    const watch = new MutationObserver(() => {
      if (!sheet.querySelector('[data-testid="needs-you-refused"]')) return
      sample.refused = performance.now()
      watch.disconnect()
    })
    watch.observe(sheet, { subtree: true, childList: true })
  }, SAME_PLACE)
}

async function pressAfterScroll(page: Page, answer: Locator): Promise<string> {
  await answer.evaluate(async (button, inside) => {
    const { scrollSample: sample, seen } = window as unknown as { scrollSample: ScrollSample; seen: SeenRoom }
    if (!sample.moved || !sample.refused) throw new Error('Missing scroll or refusal')
    const sheet = button.closest<HTMLElement>('.sheet')
    const name = button.getAttribute('aria-describedby')
    const option = button.getAttribute('data-option')
    if (!sheet || !name?.startsWith('approval-authority-') || !option) throw new Error('Missing request or option')
    const id = name.slice('approval-authority-'.length) + ':' + option
    const remaining = Math.ceil(Math.max(sample.refused, sample.moved) + inside - performance.now())
    if (remaining > 0) await new Promise<void>((resolve) => setTimeout(resolve, remaining))
    if (!seen.whole(button) || !seen.found(button) || sheet.scrollTop !== sample.scroll) {
      throw new Error('The sheet did not reveal the answer')
    }
    Object.assign(window, { openingSample: { here: sample.moved } })
    button.addEventListener('pointerdown', (event) => {
      const received = performance.now()
      if (!(event instanceof PointerEvent)) return
      const surface = sheet.querySelector<HTMLElement>('[data-testid="needs-you-sheet"]')
      const hit = button.contains(document.elementFromPoint(event.clientX, event.clientY))
      sample.down = {
        stamp: event.timeStamp, received, trusted: event.isTrusted, id, hit,
        form: surface?.dataset.fit, settled: surface?.dataset.settled,
        top: button.getBoundingClientRect().top, scroll: sheet.scrollTop
      }
    }, { capture: true, once: true })
  }, INSIDE)
  await page.mouse.down()
  await page.waitForTimeout(TAP)
  await page.mouse.up()
  const sample = await page.evaluate(() => (window as unknown as { scrollSample: ScrollSample }).scrollSample)
  const { down, ...movement } = sample
  if (!down) throw new Error('The answer received no pointer press')
  console.log('Scroll press', JSON.stringify({ ...movement, ...down }))
  expect(down).toMatchObject({ trusted: true, hit: true, form: 'scrolls', settled: 'false', scroll: sample.scroll })
  expect(down.id).toBe(sample.id)
  expect(sample.baseline).toHaveLength(3)
  expect(sample.activation).toBeGreaterThan(0)
  expect(sample.moved).toBeGreaterThanOrEqual(sample.activation)
  for (const at of [sample.activation, sample.moved, sample.refused]) {
    for (const time of [down.stamp, down.received]) {
      expect(time - at).toBeGreaterThanOrEqual(INSIDE)
      expect(time - at).toBeLessThan(500)
    }
  }
  await expect(refusedLine(page)).toContainText(MOVED)
  return down.id
}
