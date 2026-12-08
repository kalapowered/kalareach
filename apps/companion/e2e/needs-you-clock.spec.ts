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

import { expect, test, type Page } from '@playwright/test'

import { PRESENTATION_DEADLINE } from './bounds'
import { moveTheRequestOutOfTheTable, nameTheRequest } from './named-request'
import { defineSeenRoom, type SeenRoom } from './seen-room'
import { press } from './tap'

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

/** Presses the allowing answer of the pair, held for the length of a tap. */
const pressAllow = (page: Page) => press(page, page.locator('.approval-pair [data-option]').last())

/** What the press at `INSIDE` and the press at `AFTER` do, asserted last: nothing, then exactly one. */
async function pressInsideThenAfter(page: Page): Promise<void> {
  await page.waitForTimeout(INSIDE)
  await pressAllow(page)
  await expect(refusedLine(page), 'the press inside the time says why nothing was sent').toBeVisible()
  await expect(refusedLine(page)).toContainText(MOVED)
  expect(await sent(page), 'the press inside the time sent nothing').toBe(0)
  await page.waitForTimeout(AFTER)
  await pressAllow(page)
  await expect.poll(() => sent(page), { message: 'the press after the time sends the pressed answer once' }).toBe(1)
}

test('the end of the opening motion: a press inside the time sends nothing, and one after it sends one', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 })
  await page.goto('/harness.html?surface=ios&tab=attention')
  await nameTheRequest(page)
  await recordAnswers(page)
  await page.locator(`[data-attention^="${APPROVAL}"]`).first().click()
  await page.getByTestId('sheet').waitFor()
  await comesToRest(page)
  await pressInsideThenAfter(page)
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
  // The first press is refused for the cut set, and the sheet scrolls to show it: a movement of its own.
  await pressAllow(page)
  await expect(refusedLine(page), 'the first press says why nothing was sent').toBeVisible()
  expect(await sent(page), 'the first press sent nothing').toBe(0)
  await page.waitForTimeout(INSIDE)
  await pressAllow(page)
  expect(await sent(page), 'a press inside the time after the sheet scrolled by itself sent nothing').toBe(0)
  await page.waitForTimeout(AFTER)
  await pressAllow(page)
  await expect.poll(() => sent(page), { message: 'a press after the time sends the pressed answer once' }).toBe(1)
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
  await pressInsideThenAfter(page)
})

test('a keyboard of another height under a question: a press on Send answer inside the time sends nothing', async ({ page }) => {
  await openSheet(page, { width: 390, height: 844 }, QUESTION)
  await page.getByTestId('question').first().getByRole('radio').first().check()
  await expect(page.getByTestId('question-send')).toBeEnabled()
  const setKeyboard = (height: number) =>
    page.evaluate((value) => {
      document.documentElement.style.setProperty('--keyboard', `${String(value)}px`)
    }, height)
  await setKeyboard(200)
  await page.waitForTimeout(AFTER)
  await setKeyboard(260)
  await page.waitForTimeout(INSIDE)
  await press(page, page.getByTestId('question-send'))
  await expect(refusedLine(page), 'the press inside the time says why nothing was sent').toBeVisible()
  expect(await sentQuestions(page), 'the press inside the time sent nothing').toBe(0)
  await page.waitForTimeout(AFTER)
  await press(page, page.getByTestId('question-send'))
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
  await pressAllow(page)
  await expect.poll(() => sent(page), { message: 'the first press reached the host' }).toBe(1)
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
  await press(page, first)
  await expect(refusedLine(page), 'the press inside the time says why nothing was sent').toContainText(MOVED)
  expect(await sent(page), 'the press inside the time sent nothing').toBe(0)
  await page.waitForTimeout(AFTER)
  await press(page, first)
  await expect.poll(() => sent(page), { message: 'the press after the time sends the pressed answer once' }).toBe(1)
})
