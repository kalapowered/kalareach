/**
 * The phone's place "Needs you" and its sheet, measured in a page: the decisions of an approval do
 * not move when a second request arrives, the one-line form of a waiting item wraps at the largest
 * text size, and the sheet that holds a question stays above a software keyboard.
 */

import { expect, test, type Page } from '@playwright/test'
import type { PendingResource } from '@kalareach/protocol'

import { PRESENTATION_DEADLINE } from './bounds'
import { overrunning } from './layout'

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
    expect(after.decisions, 'the decisions have not moved').toBeCloseTo(before.decisions, 0)
    expect(after.first, 'the first decision has not moved').toBeCloseTo(before.first, 0)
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
  await send.scrollIntoViewIfNeeded()
  const screen = page.viewportSize()
  if (screen === null) throw new Error('the page has no size')
  const sheet = await page.locator('.sheet').boundingBox()
  const control = await send.boundingBox()
  if (sheet === null || control === null) throw new Error('the sheet or its send control has no box')
  const keyboardTop = screen.height - keyboard
  expect(sheet.y + sheet.height, 'the sheet ends above the keyboard').toBeLessThanOrEqual(keyboardTop + 1)
  expect(control.y + control.height, 'the send control is above the keyboard').toBeLessThanOrEqual(keyboardTop + 1)
})

// On a screen 320 by 568 a keyboard of 270 leaves 298 above it. What gives way there is the body, then
// the foot down to its first answer, then the header down to the close control: the sheet's edge never
// cuts 'Send answer', and the close control stays in view. At the default size the field that is typed
// in lies whole in the body's visible box too. At the largest size the head and one answer take all that
// is left (the answer alone is two lines of the largest text), so the body has no room and the field
// is not measured.
for (const scale of [1, LARGEST]) {
  test(`the sheet of a question keeps Send answer whole above a keyboard on a screen 320 by 568, at text ${String(Math.round(scale * 100))}%`, async ({
    page
  }) => {
    await withSystemTextScale(page, scale)
    await openSheet(page, { width: 320, height: 568 }, 'attention.pending_input')
    await expect(page.getByTestId('question').first()).toBeVisible()
    // 'Something else' draws the field that is typed in.
    await page.getByRole('radio', { name: 'Something else' }).last().check()
    const field = page.getByLabel('What you would say instead')
    await expect(field).toBeVisible()
    const keyboard = 270
    await page.evaluate((height) => {
      document.documentElement.style.setProperty('--keyboard', `${height}px`)
    }, keyboard)
    const keyboardTop = 568 - keyboard
    const sheet = page.locator('.sheet')
    await expect
      .poll(async () => {
        const box = await sheet.boundingBox()
        return box === null ? Number.POSITIVE_INFINITY : box.y + box.height
      })
      .toBeLessThanOrEqual(keyboardTop + 1)
    // The platform brings the field that is typed in into view once the keyboard stands.
    await field.focus()

    const send = page.getByTestId('needs-you-foot').getByRole('button', { name: 'Send answer' })
    const close = page.getByRole('button', { name: 'Close item' })
    const boxes = {
      sheet: await sheet.boundingBox(),
      send: await send.boundingBox(),
      close: await close.boundingBox(),
      body: await page.locator('.sheet > .dialog-body').boundingBox(),
      field: await field.boundingBox()
    }
    if (boxes.sheet === null || boxes.send === null || boxes.close === null || boxes.body === null || boxes.field === null) {
      throw new Error('the sheet, its send control, its close control, its body or its field has no box')
    }
    const { sheet: frame } = boxes
    const inside = (box: { y: number; height: number }, within: { y: number; height: number }): boolean =>
      box.y >= within.y - 0.5 && box.y + box.height <= within.y + within.height + 0.5
    const numbers = JSON.stringify({
      sheet: [frame.y, frame.height],
      close: [boxes.close.y, boxes.close.height],
      body: [boxes.body.y, boxes.body.height],
      field: [boxes.field.y, boxes.field.height],
      send: [boxes.send.y, boxes.send.height]
    })
    expect(frame.y + frame.height, `the sheet ends above the keyboard ${numbers}`).toBeLessThanOrEqual(keyboardTop + 1)
    expect(frame.y, `the sheet starts inside the screen ${numbers}`).toBeGreaterThanOrEqual(0)
    expect(inside(boxes.send, frame), `Send answer lies whole inside the sheet ${numbers}`).toBe(true)
    expect(
      boxes.send.y + boxes.send.height,
      `Send answer is above the keyboard ${numbers}`
    ).toBeLessThanOrEqual(keyboardTop + 1)
    expect(inside(boxes.close, frame), `the close control lies whole inside the sheet ${numbers}`).toBe(true)
    // What lies at the centre of Send answer is Send answer: the sheet's edge does not hide it.
    const hit = await page.evaluate(
      ({ x, y }) => {
        const at = document.elementFromPoint(x, y)
        return at?.closest('button')?.textContent?.trim() ?? null
      },
      { x: boxes.send.x + boxes.send.width / 2, y: boxes.send.y + boxes.send.height / 2 }
    )
    expect(hit, `at the centre of Send answer lies Send answer ${numbers}`).toBe('Send answer')
    if (scale === 1) {
      expect(inside(boxes.field, boxes.body), `the field lies inside the body's visible box ${numbers}`).toBe(true)
    }
  })
}
