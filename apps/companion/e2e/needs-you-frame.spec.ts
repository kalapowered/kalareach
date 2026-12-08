/**
 * The frame of the phone's answer sheet, measured in a page: a phone on its side, the sentence about
 * what an answer allows, the foot that keeps its place while the words above it change, and the
 * answers that take no press from a finger that was meant for the control that stood there before.
 */

import { expect, test, type Page } from '@playwright/test'
import type { PendingResource } from '@kalareach/protocol'

import { PRESENTATION_DEADLINE } from './bounds'
import { screenshotPath } from './evidence'

const SESSION_MAIN = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

/** The largest accessibility size's body text, 53 points, against 17 at the default setting. */
const LARGEST = 53 / 17

type Rule = 'attention.pending_approval' | 'attention.pending_input'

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

/** What the page's helpers (`defineFootScroll`) are called on `window`. */
interface FootHelpers {
  footScroll: (element: HTMLElement) => void
  scrolled: () => { readonly sheet: number; readonly body: number; readonly page: number }
}

/**
 * Defines two helpers in the page. `footScroll(element)` moves the foot's own scrollers, as a finger on
 * the foot does, until the element lies inside the rectangle of each; nothing outside the foot moves
 * (`scrollIntoView` also scrolls the sheet itself, whose hidden overflow makes it a scroll container,
 * and no finger can do that). `scrolled()` reads the scroll position of the sheet, of its body and of
 * the page, which a measure must leave where it found them.
 */
async function defineFootScroll(page: Page): Promise<void> {
  await page.evaluate(() => {
    const footScroll = (element: HTMLElement): void => {
      const foot = element.closest<HTMLElement>('[data-testid="needs-you-foot"]')
      if (foot === null) throw new Error('the element is not in the foot')
      for (let at: HTMLElement | null = element.parentElement; at !== null; at = at === foot ? null : at.parentElement) {
        const overflow = getComputedStyle(at).overflowY
        if ((overflow !== 'auto' && overflow !== 'scroll') || at.scrollHeight <= at.clientHeight + 0.5) continue
        const view = at.getBoundingClientRect()
        const box = element.getBoundingClientRect()
        if (box.top < view.top) at.scrollTop -= view.top - box.top
        else if (box.bottom > view.bottom) at.scrollTop += box.bottom - view.bottom
      }
    }
    const scrolled = () => ({
      sheet: document.querySelector<HTMLElement>('.sheet')?.scrollTop ?? Number.NaN,
      body: document.querySelector<HTMLElement>('.sheet .dialog-body')?.scrollTop ?? Number.NaN,
      page: document.scrollingElement?.scrollTop ?? Number.NaN
    })
    Object.assign(window, { footScroll, scrolled })
  })
}

/** The sheet, its body and the page, none of which a measure of the foot may have scrolled. */
const NOT_SCROLLED = { sheet: 0, body: 0, page: 0 }

/** Opens the phone's inbox at a size and the sheet of the item that `rule` raised, once its answers stand still. */
async function openSheet(page: Page, size: { readonly width: number; readonly height: number }, rule: Rule): Promise<void> {
  await page.setViewportSize(size)
  await page.goto('/harness.html?surface=ios&tab=attention')
  await page.locator(`[data-attention^="${rule}"]`).first().click()
  await expect(page.getByTestId('sheet')).toHaveAttribute('data-presentation', 'here', {
    timeout: PRESENTATION_DEADLINE
  })
  await expect(page.getByTestId('needs-you-sheet')).toHaveAttribute('data-settled', 'true')
  await defineFootScroll(page)
}

/** Has every read that happens while the page is shown happen now. */
async function readNow(page: Page): Promise<void> {
  await page.evaluate(() => {
    document.dispatchEvent(new Event('visibilitychange'))
  })
}

/**
 * Each control of the foot, reached by the foot's own scroll: whether it lies whole inside the sheet
 * and the screen, and whether a finger at its centre finds it. The close control is measured too.
 */
const reached = (page: Page) =>
  page.evaluate(() => {
    const sheet = document.querySelector<HTMLElement>('.sheet')?.getBoundingClientRect()
    if (sheet === undefined) throw new Error('the sheet is not drawn')
    const helpers = window as unknown as FootHelpers
    const measure = (element: HTMLElement) => {
      // The close control is in the head, which no scroll moves: only the foot's own answers are brought into view.
      if (element.closest('[data-testid="needs-you-foot"]') !== null) helpers.footScroll(element)
      const box = element.getBoundingClientRect()
      const found = document.elementFromPoint(box.left + box.width / 2, box.top + box.height / 2)
      return {
        name: (element.getAttribute('data-option') ?? element.textContent ?? '').trim().slice(0, 30),
        whole:
          box.top >= sheet.top - 0.5 &&
          box.bottom <= sheet.bottom + 0.5 &&
          box.left >= -0.5 &&
          box.right <= window.innerWidth + 0.5,
        found: found === element || element.contains(found)
      }
    }
    const answers = Array.from(document.querySelectorAll<HTMLElement>('[data-testid="needs-you-foot"] button'))
    const close = document.querySelector<HTMLElement>('[data-sheet-close]')
    const found = {
      answers: answers.map(measure),
      close: close === null ? null : measure(close)
    }
    return { ...found, scrolled: helpers.scrolled() }
  })

/** The request's first line of words and the body's visible box, with the body at its start. */
const firstLine = (page: Page) =>
  page.evaluate(() => {
    const heading = document.querySelector<HTMLElement>('[data-testid="approval"] h3, [data-testid="question-text"]')
    const body = document.querySelector<HTMLElement>('.sheet .dialog-body')
    if (heading === null || body === null) throw new Error('the request is not drawn')
    body.scrollTop = 0
    const range = document.createRange()
    range.selectNodeContents(heading)
    const line = range.getClientRects()[0]
    const view = body.getBoundingClientRect()
    if (line === undefined) throw new Error('the request has no line')
    return {
      line: { top: line.top, bottom: line.bottom },
      view: { top: view.top, bottom: view.bottom },
      form: document.querySelector('[data-testid="needs-you-sheet"]')?.getAttribute('data-form') ?? 'ordinary'
    }
  })

const SIDES = [
  { width: 844, height: 390 },
  { width: 667, height: 375 }
] as const

for (const rule of ['attention.pending_approval', 'attention.pending_input'] as const) {
  for (const side of SIDES) {
    for (const scale of [1, LARGEST]) {
      const percent = Math.round(scale * 100)
      test(`on its side at ${String(side.width)} by ${String(side.height)} and text ${String(percent)}%, ${rule} keeps a line of the request, reaches every answer and shows Close`, async ({
        page
      }, info) => {
        // Expected red until the sheet's layout is chosen by a measure: where the foot is the one scroller,
        // the refusal is cut at the foot's scroll in WebKit on these sides (the foot scrolls honestly now,
        // and the sheet and its body do not).
        test.fail(
          info.project.name === 'webkit' &&
            rule === 'attention.pending_approval' &&
            !(side.width === 844 && scale === 1),
          'the refusal is not whole at the foot scroll until the layout is chosen by a measure'
        )
        await withSystemTextScale(page, scale)
        await openSheet(page, side, rule)
        const first = await firstLine(page)
        expect(
          first.line.top >= first.view.top - 0.5 && first.line.bottom <= first.view.bottom + 0.5,
          `one line of the request stands whole in the body's visible box (${JSON.stringify(first)})`
        ).toBe(true)
        const found = await reached(page)
        expect(found.answers.length, 'the foot draws its answers').toBeGreaterThan(0)
        for (const each of found.answers) {
          expect(each, `${each.name} is reached by the foot's scroll, whole, and found at its centre`).toMatchObject({
            whole: true,
            found: true
          })
        }
        expect(found.close, 'Close is whole and found at its centre').toMatchObject({ whole: true, found: true })
        expect(found.scrolled, 'the measure scrolled only the foot: not the sheet, its body or the page').toEqual(NOT_SCROLLED)
        // Looked at, not only measured: the foot scrolled back to its start.
        await page.evaluate(() => {
          for (const each of document.querySelectorAll<HTMLElement>('[data-testid="needs-you-foot"], .nu-foot-rows')) {
            each.scrollTop = 0
          }
        })
        await page.screenshot({
          path: screenshotPath(
            `needs-you-landscape-${String(side.width)}x${String(side.height)}-${String(percent)}-${rule.endsWith('approval') ? 'approval' : 'question'}-${info.project.name}`
          )
        })
      })
    }
  }
}

/** The sentence's box and the sheet's, and where the answers that follow it begin. */
const sentenceFrame = (page: Page) =>
  page.evaluate(() => {
    const sentence = document.querySelector<HTMLElement>('[data-testid="approval-authority"]')
    const sheet = document.querySelector<HTMLElement>('.sheet')
    const rows = document.querySelector<HTMLElement>('[data-testid="needs-you-foot-rows"]')
    if (sentence === null || sheet === null || rows === null) throw new Error('the sheet is not drawn')
    const form = document.querySelector('[data-testid="needs-you-sheet"]')?.getAttribute('data-form') ?? 'ordinary'
    // In the short form the foot is the one scroller: the sentence is reached by its scroll, with the answers.
    const helpers = window as unknown as FootHelpers
    if (form === 'short') helpers.footScroll(sentence)
    const at = sentence.getBoundingClientRect()
    const within = sheet.getBoundingClientRect()
    const found = document.elementFromPoint(at.left + at.width / 2, at.top + at.height / 2)
    // The answers that follow the sentence: the pair's where one stands under it, else the rows' visible top
    // (the first answer of the rows may have scrolled out above it).
    const pair = document.querySelector<HTMLElement>('.nu-foot-pair [data-option]')
    const below = pair === null ? rows.getBoundingClientRect().top : pair.getBoundingClientRect().top
    return {
      whole: at.top >= within.top - 0.5 && at.bottom <= within.bottom + 0.5,
      found: found === sentence || sentence.contains(found),
      above: at.bottom <= below + 0.5,
      form,
      scrolled: helpers.scrolled()
    }
  })

for (const where of [
  { width: 390, height: 844, scale: 1 },
  { width: 390, height: 844, scale: 1.5 },
  { width: 320, height: 568, scale: 1 }
]) {
  test(`the sentence about what an answer allows stays in view above the answers at every scroll of the rows, ${String(where.width)} by ${String(where.height)} at text ${String(where.scale * 100)}%`, async ({
    page
  }, info) => {
    await withSystemTextScale(page, where.scale)
    await openSheet(page, { width: where.width, height: where.height }, 'attention.pending_approval')
    for (const at of ['start', 'middle', 'end'] as const) {
      await page.evaluate((stop) => {
        const rows = document.querySelector<HTMLElement>('.nu-foot-rows')
        if (rows === null) throw new Error('the foot has no rows')
        const room = rows.scrollHeight - rows.clientHeight
        rows.scrollTop = stop === 'start' ? 0 : stop === 'middle' ? room / 2 : room
      }, at)
      const sentence = await sentenceFrame(page)
      expect(sentence, `the sentence with the rows at their ${at}`).toMatchObject({
        form: 'ordinary',
        whole: true,
        found: true,
        above: true,
        scrolled: NOT_SCROLLED
      })
    }
    await page.screenshot({
      path: screenshotPath(`needs-you-sentence-${String(where.width)}x${String(where.height)}-${String(where.scale * 100)}-${info.project.name}`)
    })
  })
}

test('at the largest text on 320 by 568 the sentence stands directly above the answers and is reached with them', async ({
  page
}, info) => {
  await withSystemTextScale(page, LARGEST)
  await openSheet(page, { width: 320, height: 568 }, 'attention.pending_approval')
  const first = await firstLine(page)
  expect(first.form, 'a room this low is the short form').toBe('short')
  expect(
    first.line.top >= first.view.top - 0.5 && first.line.bottom <= first.view.bottom + 0.5,
    `one line of the request stands whole in the body's visible box (${JSON.stringify(first)})`
  ).toBe(true)
  const found = await reached(page)
  for (const each of found.answers) {
    expect(each, `${each.name} is reached by the foot's scroll, whole, and found at its centre`).toMatchObject({
      whole: true,
      found: true
    })
  }
  expect(found.close, 'Close is whole and found at its centre').toMatchObject({ whole: true, found: true })
  expect(found.scrolled, 'the measure scrolled only the foot: not the sheet, its body or the page').toEqual(NOT_SCROLLED)
  const sentence = await sentenceFrame(page)
  expect(sentence, 'the sentence is reached with the answers, above them').toMatchObject({
    whole: true,
    found: true,
    above: true,
    scrolled: NOT_SCROLLED
  })
  await page.screenshot({ path: screenshotPath(`needs-you-sentence-320x568-312-${info.project.name}`) })
})

/** Where each answer of the foot, and the way to the session, stands. */
const answerBoxes = (page: Page) =>
  page.evaluate(() =>
    Array.from(
      document.querySelectorAll<HTMLElement>('[data-testid="needs-you-foot"] [data-option], [data-testid="needs-you-foot"] .nu-open')
    ).map((element) => {
      const box = element.getBoundingClientRect()
      return {
        name: element.getAttribute('data-option') ?? element.textContent?.trim() ?? '',
        left: box.left,
        top: box.top,
        width: box.width,
        height: box.height
      }
    })
  )

for (const where of [
  { width: 390, height: 844, scale: 1 },
  { width: 320, height: 568, scale: 1.5 }
]) {
  test(`every answer stands at the same place while the head's words change and a second request arrives, ${String(where.width)} by ${String(where.height)} at text ${String(where.scale * 100)}%`, async ({
    page
  }) => {
    await withSystemTextScale(page, where.scale)
    await openSheet(page, { width: where.width, height: where.height }, 'attention.pending_approval')
    const before = await answerBoxes(page)
    const head = await page.locator('.sheet .dialog-header').innerText()
    expect(before.length, 'the foot draws its answers').toBeGreaterThan(0)

    // The host's answers change: the agent that asked is named another, longer name, and a second
    // request arrives. The sheet reads the session again. The asker comes from the host's list of the
    // session's instances (`sessionAgents`), so that list is what changes, and the page counts the
    // reads that gave the new name: a case that no read reached would hold nothing.
    const asked = await page.evaluate((session) => {
      const records = window.krTestHost?.records as unknown as
        | {
            agentOf: (session: string) => { resources: PendingResource[] }
            sessionAgents: (session: string) => {
              instances: { instances: { plugin_id: string }[] }
            }
          }
        | undefined
      if (records === undefined) throw new Error('the host is not held')
      const agent = records.agentOf(session)
      const first = agent.resources.find((each) => each.kind === 'approval' && each.state === 'pending')
      if (first === undefined) throw new Error('the session holds no approval')
      const read = records.sessionAgents.bind(records)
      const names = read(session).instances.instances.map((each) => each.plugin_id)
      let renamed = 0
      Object.assign(window, { renamedReads: () => renamed })
      records.sessionAgents = (id) => {
        const found = read(id)
        renamed += 1
        return {
          ...found,
          instances: {
            ...found.instances,
            instances: found.instances.instances.map((each) => ({
              ...each,
              plugin_id: `${each.plugin_id}-with-another-and-much-longer-name`
            }))
          }
        }
      }
      agent.resources.push({ ...first, resource_id: 'second-request', recorded_at: String(Number(first.recorded_at) + 1000) })
      return names
    }, SESSION_MAIN)
    expect(asked.length, 'the session holds an instance that asked').toBeGreaterThan(0)
    expect(
      asked.some((name) => head.includes(name)),
      `the head names the asker at the open: ${head}`
    ).toBe(true)
    await readNow(page)
    await expect(page.getByTestId('needs-you-step')).toHaveText('Request 1 of 2')
    const renamedReads = await page.evaluate(
      () => (window as unknown as { renamedReads?: () => number }).renamedReads?.() ?? 0
    )
    expect(renamedReads, 'the sheet read the session again and was given the new name').toBeGreaterThan(0)

    expect(await page.locator('.sheet .dialog-header').innerText(), "the head's words are the request's own, held").toBe(head)
    const after = await answerBoxes(page)
    expect(after.map((each) => each.name)).toEqual(before.map((each) => each.name))
    for (const [index, each] of after.entries()) {
      const was = before[index]
      if (was === undefined) throw new Error('an answer came')
      for (const side of ['left', 'top', 'width', 'height'] as const) {
        expect(Math.abs(each[side] - was[side]), `${each.name}: ${side}, before ${String(was[side])}, after ${String(each[side])}`).toBeLessThan(0.5)
      }
    }
  })
}

/** Records every answer that the page gives the host: the request and the option. */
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

const answersGiven = (page: Page) =>
  page.evaluate(() => (window as unknown as { answersGiven?: string[] }).answersGiven ?? [])

test('a press at the place of Next request, at once after it, answers nothing of the request that comes', async ({ page }) => {
  await openSheet(page, { width: 390, height: 844 }, 'attention.pending_approval')
  await page.evaluate((session) => {
    const records = window.krTestHost?.records as unknown as
      | {
          agentOf: (session: string) => { resources: PendingResource[] }
          inspect: (params: { subject: { session_id: string; application_instance_id: string }; resource_id: string }) => object
        }
      | undefined
    const agent = records?.agentOf(session)
    const first = agent?.resources.find((each) => each.kind === 'approval' && each.state === 'pending')
    if (records === undefined || agent === undefined || first === undefined) throw new Error('the session holds no approval')
    agent.resources.push({ ...first, resource_id: 'second-request', recorded_at: String(Number(first.recorded_at) + 1000) })
    // The host reads the second request as it reads the first: the same interpretation, waiting.
    const subject = { session_id: session, application_instance_id: first.application_instance_id }
    const reading = records.inspect({ subject, resource_id: first.resource_id })
    const inspect = records.inspect.bind(records)
    records.inspect = (params) =>
      params.resource_id === 'second-request'
        ? { ...reading, resource_id: 'second-request', state: 'pending' }
        : inspect(params)
  }, SESSION_MAIN)
  await readNow(page)
  await expect(page.getByTestId('needs-you-step')).toHaveText('Request 1 of 2')
  await recordAnswers(page)

  // The first request is answered, and the line that says it ended stands with Next request.
  await page.locator('[data-testid="needs-you-foot"] [data-option]').first().click()
  const next = page.getByRole('button', { name: /^Next request/ })
  await expect(next).toBeVisible()
  const at = await next.boundingBox()
  if (at === null) throw new Error('Next request has no box')
  const given = (await answersGiven(page)).length
  expect(given, 'the first request was answered once').toBe(1)

  // Next request, and at once a second press where an answer of the request that comes stands: the
  // answers are read after the request has changed, so the press lands on one.
  await page.mouse.click(at.x + at.width / 2, at.y + at.height / 2)
  const coming = page.locator('[data-testid="needs-you-foot"] [data-option]').first()
  await expect(coming).toBeVisible()
  const place = await coming.boundingBox()
  if (place === null) throw new Error('an answer of the next request has no box')
  const point = { x: place.x + place.width / 2, y: place.y + place.height / 2 }
  expect(
    await page.getByTestId('needs-you-sheet').getAttribute('data-settled'),
    'the answers have not stood still when the second press comes'
  ).toBe('false')
  await page.mouse.click(point.x, point.y)
  // The second press has to have landed on an answer: a press on the sentence, a gap or the body answers
  // nothing with the rule or without it.
  expect(
    await page.evaluate(({ x, y }) => (document.elementFromPoint(x, y)?.closest('[data-option]') ?? null) !== null, point),
    'the point of the second press lies inside an answer'
  ).toBe(true)
  await page.waitForTimeout(200)
  expect(await answersGiven(page), 'the second press answered nothing of the request that came').toHaveLength(given)
  await expect(page.getByTestId('needs-you-sheet')).toHaveAttribute('data-settled', 'true')
  await page.locator('[data-testid="needs-you-foot"] [data-option]').first().click()
  await expect.poll(async () => (await answersGiven(page)).length, { message: 'a press after the answers stood still answers' }).toBe(given + 1)
})

test('answers that come back with Try again take no press at once, and one that begins after the time answers', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 })
  await page.goto('/harness.html?surface=ios&tab=attention')
  // The host cannot be reached for the sheet's first read of the session's requests.
  await page.evaluate(() => {
    const records = window.krTestHost?.records as unknown as { sessionAgents: (session: string) => unknown } | undefined
    if (records === undefined) throw new Error('the host is not held')
    const real = records.sessionAgents.bind(records)
    Object.assign(window, {
      restoreReads: () => {
        records.sessionAgents = real
      }
    })
    records.sessionAgents = () => {
      throw new Error('The host cannot be reached.')
    }
  })
  await recordAnswers(page)
  await page.locator('[data-attention^="attention.pending_approval"]').first().click()
  await expect(page.getByTestId('sheet')).toHaveAttribute('data-presentation', 'here', { timeout: PRESENTATION_DEADLINE })
  // The words are drawn once in the request and once more in the region kept for a screen reader, which
  // stands outside the request: the request's own copy is the one a person reads.
  await expect(page.getByTestId('needs-you-sheet').getByText('The requests waiting here could not be read')).toBeVisible()
  await expect(page.locator('[data-testid="needs-you-foot"] [data-option]')).toHaveCount(0)
  await page.evaluate(() => {
    ;(window as unknown as { restoreReads: () => void }).restoreReads()
  })
  await page.getByRole('button', { name: 'Try again' }).click()
  // The press comes in the first frame in which an answer stands, with no pointer: the answers have not
  // stood still, so it answers nothing.
  const early = await page.evaluate(async () => {
    for (let frame = 0; frame < 120; frame += 1) {
      const answer = document.querySelector<HTMLButtonElement>('[data-testid="needs-you-foot"] [data-option]:not([disabled])')
      if (answer !== null) {
        const settled = document.querySelector('[data-testid="needs-you-sheet"]')?.getAttribute('data-settled') ?? null
        answer.click()
        return { drawn: true, settled }
      }
      await new Promise((resolve) => requestAnimationFrame(resolve))
    }
    return { drawn: false, settled: null }
  })
  expect(early, 'the answers came back, before they had stood still').toEqual({ drawn: true, settled: 'false' })
  await page.waitForTimeout(150)
  expect(await answersGiven(page), 'a press inside the time answered nothing').toHaveLength(0)
  await expect(page.getByTestId('needs-you-sheet')).toHaveAttribute('data-settled', 'true')
  await page.locator('[data-testid="needs-you-foot"] [data-option]:not([disabled])').first().click()
  await expect.poll(async () => (await answersGiven(page)).length, { message: 'a press after the time answers, once' }).toBe(1)
})

/**
 * Each line of what the agent sent: whether its box comes inside the body's visible box once the
 * body's scroll has reached it, and whether a finger at the line finds the request's own words.
 */
const sentLines = (page: Page) =>
  page.evaluate(() => {
    const body = document.querySelector<HTMLElement>('.sheet .dialog-body')
    const sent = document.querySelector<HTMLElement>('[data-testid="approval-sent"]')
    const source = document.querySelector<HTMLElement>('[data-testid="approval-source"]')
    if (body === null || sent === null || source === null) throw new Error('what the agent sent is not drawn')
    const style = getComputedStyle(sent)
    const range = document.createRange()
    range.selectNodeContents(source)
    // The lines as they stand now: the body's scroll moves them, so each is read afresh before and after it.
    const linesNow = () => {
      const again = document.createRange()
      again.selectNodeContents(source)
      return Array.from(again.getClientRects()).filter((each) => each.height > 0)
    }
    const lines = linesNow()
    const failures: string[] = []
    if (style.display === 'none' || style.visibility !== 'visible' || sent.getBoundingClientRect().height === 0) {
      failures.push('what the agent sent is hidden')
    }
    for (let index = 0; index < lines.length; index += 1) {
      // The scroll that reaches the line: the line's own place now, then its place after the scroll.
      const view = body.getBoundingClientRect()
      const drawn = linesNow()[index]
      if (drawn === undefined) {
        failures.push(`line ${String(index + 1)} is not drawn`)
        continue
      }
      // The line is brought to the middle of the view, so that an engine that rounds the scroll to whole
      // points still leaves it inside (the body's own end holds it where it cannot go further).
      if (drawn.bottom > view.bottom || drawn.top < view.top) {
        body.scrollTop += (drawn.top + drawn.bottom) / 2 - (view.top + view.bottom) / 2
      }
      const view2 = body.getBoundingClientRect()
      const moved = linesNow()[index]
      if (moved === undefined || moved.top < view2.top - 0.5 || moved.bottom > view2.bottom + 0.5) {
        failures.push(`line ${String(index + 1)} does not come inside the body's visible box`)
        continue
      }
      const found = document.elementFromPoint(moved.left + moved.width / 2, moved.top + moved.height / 2)
      if (found === null || !sent.contains(found)) failures.push(`line ${String(index + 1)} is covered`)
    }
    return { lines: lines.length, failures }
  })

for (const where of [
  { width: 390, height: 844, scale: 1 },
  { width: 320, height: 568, scale: LARGEST }
]) {
  test(`every line of what the agent sent comes inside the body's visible box by its scroll, ${String(where.width)} by ${String(where.height)} at text ${String(Math.round(where.scale * 100))}%`, async ({
    page
  }) => {
    await withSystemTextScale(page, where.scale)
    await openSheet(page, { width: where.width, height: where.height }, 'attention.pending_approval')
    const found = await sentLines(page)
    expect(found.lines, 'what the agent sent has lines to read').toBeGreaterThan(0)
    expect(found.failures).toEqual([])
  })
}

test('what the agent sent fails the case when it is hidden', async ({ page }) => {
  await openSheet(page, { width: 390, height: 844 }, 'attention.pending_approval')
  await page.addStyleTag({ content: '[data-testid="approval-sent"] { display: none !important }' })
  const found = await sentLines(page)
  expect(found.failures, 'a hidden request is seen by the measure').toContain('what the agent sent is hidden')
})
