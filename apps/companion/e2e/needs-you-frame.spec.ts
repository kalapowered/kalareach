/**
 * The frame of the phone's answer sheet, measured in a page: a phone on its side, the sentence about
 * what an answer allows, the foot that keeps its place while the words above it change, and the
 * answers that take no press from a finger that was meant for the control that stood there before.
 */

import { platform } from 'node:os'

import { expect, test, type Locator, type Page } from '@playwright/test'
import type { PendingResource } from '@kalareach/protocol'

import { bringIntoView, formOf, noteForm, pressAnswer, pressBy, pressIn, spareOf } from './answer-press'
import { PRESENTATION_DEADLINE } from './bounds'
import { screenshotPath } from './evidence'
import { defineSeenRoom, NOT_SCROLLED, type SeenRoom } from './seen-room'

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

/**
 * The sheet is one scroll, so a part of it that lies out of view is reached by that scroll alone
 * (`seen.reach`), as a finger reaches it. Its body and the page are no scroll that a person has: a measure
 * leaves both at nothing (`NOT_SCROLLED`).
 */
const scrollSheet = (page: Page, where: 'start' | 'middle' | 'end') =>
  page.evaluate((to) => {
    const sheet = document.querySelector<HTMLElement>('.sheet')
    if (sheet === null) throw new Error('the sheet is not drawn')
    const most = sheet.scrollHeight - sheet.clientHeight
    sheet.scrollTop = to === 'start' ? 0 : to === 'middle' ? Math.round(most / 2) : most
  }, where)

/**
 * Opens the phone's inbox at a size and the sheet of the item that `rule` raised, once its answers stand still.
 * `beforeOpening` runs with the inbox drawn and the sheet shut: what it changes is the first read's.
 */
async function openSheet(
  page: Page,
  size: { readonly width: number; readonly height: number },
  rule: Rule,
  beforeOpening?: (page: Page) => Promise<void>
): Promise<void> {
  await page.setViewportSize(size)
  await page.goto('/harness.html?surface=ios&tab=attention')
  await beforeOpening?.(page)
  await page.locator(`[data-attention^="${rule}"]`).first().click()
  await expect(page.getByTestId('sheet')).toHaveAttribute('data-presentation', 'here', {
    timeout: PRESENTATION_DEADLINE
  })
  await expect(page.getByTestId('needs-you-sheet')).toHaveAttribute('data-settled', 'true')
  await defineSeenRoom(page)
}

/** Has every read that happens while the page is shown happen now. */
async function readNow(page: Page): Promise<void> {
  await page.evaluate(() => {
    document.dispatchEvent(new Event('visibilitychange'))
  })
}

/**
 * Each control of the block that commits, reached by the sheet's one scroll: whether it lies whole in the
 * room that a person sees, and whether a finger at its centre finds it. The close control is measured too.
 */
const reached = (page: Page) =>
  page.evaluate(() => {
    const { seen } = window as unknown as { seen: SeenRoom }
    const measure = (element: HTMLElement) => {
      seen.reach(element)
      return {
        name: (element.getAttribute('data-option') ?? element.textContent ?? '').trim().slice(0, 30),
        whole: seen.whole(element),
        found: seen.found(element)
      }
    }
    const answers = Array.from(document.querySelectorAll<HTMLElement>('[data-testid="needs-you-foot"] button'))
    const close = document.querySelector<HTMLElement>('[data-sheet-close]')
    const found = {
      answers: answers.map(measure),
      close: close === null ? null : measure(close)
    }
    return { ...found, scrolled: seen.scrolled() }
  })

/**
 * The request's first line of words, reached by the sheet's scroll from its start: whether it lies whole in
 * the room that a person sees (a block that sticks at the lower edge does not cover it), and whether a
 * finger at it finds the request's words.
 */
const firstLine = (page: Page) =>
  page.evaluate(() => {
    const { seen } = window as unknown as { seen: SeenRoom }
    const heading = document.querySelector<HTMLElement>('[data-testid="approval"] h3, [data-testid="question-text"]')
    const sheet = document.querySelector<HTMLElement>('.sheet')
    if (heading === null || sheet === null) throw new Error('the request is not drawn')
    sheet.scrollTop = 0
    const firstOf = (): DOMRect => {
      const range = document.createRange()
      range.selectNodeContents(heading)
      const line = range.getClientRects()[0]
      if (line === undefined) throw new Error('the request has no line')
      return line
    }
    const view = seen.room(heading)
    const before = firstOf()
    if (before.top < view.top - 1 || before.bottom > view.bottom + 1) {
      sheet.scrollTop += (before.top + before.bottom) / 2 - (view.top + view.bottom) / 2
    }
    const line = firstOf()
    const hit = document.elementFromPoint(line.left + line.width / 2, line.top + line.height / 2)
    return {
      line: { top: line.top, bottom: line.bottom },
      view,
      whole: seen.inside(line, heading),
      found: hit !== null && heading.contains(hit)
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
        await withSystemTextScale(page, scale)
        await openSheet(page, side, rule)
        const first = await firstLine(page)
        expect(first, 'one line of the request stands whole in the room that a person sees and is found').toMatchObject({
          whole: true,
          found: true
        })
        const found = await reached(page)
        expect(found.answers.length, 'the block draws its answers').toBeGreaterThan(0)
        for (const each of found.answers) {
          expect(each, `${each.name} is reached by the sheet's scroll, whole, and found at its centre`).toMatchObject({
            whole: true,
            found: true
          })
        }
        expect(found.close, "Close is reached by the sheet's scroll, whole, and found at its centre").toMatchObject({
          whole: true,
          found: true
        })
        expect(found.scrolled, 'the measure scrolled only the sheet: not its body or the page').toEqual(NOT_SCROLLED)
        // Looked at, not only measured: the sheet scrolled back to its start.
        await scrollSheet(page, 'start')
        await page.screenshot({
          path: screenshotPath(
            `needs-you-landscape-${String(side.width)}x${String(side.height)}-${String(percent)}-${rule.endsWith('approval') ? 'approval' : 'question'}-${info.project.name}`
          )
        })
      })
    }
  }
}

/**
 * The sentence's own reading, and what of the answers is in view: an answer is in view where it lies whole
 * in the room that a person sees and a finger at its centre finds it. `bad` names each answer in view that
 * the sentence does not begin above, whole and found; `inView` counts them. `under` is the distance from the
 * sentence's lower edge to the top of the next part of the block that is drawn: a space between them is a
 * strip where what scrolls under the stuck sentence shows.
 */
const sentenceFrame = (page: Page) =>
  page.evaluate(() => {
    const { seen } = window as unknown as { seen: SeenRoom }
    const sentence = document.querySelector<HTMLElement>('[data-testid="approval-authority"]')
    if (sentence === null) throw new Error('the sheet is not drawn')
    const at = sentence.getBoundingClientRect()
    const answers = Array.from(document.querySelectorAll<HTMLElement>('[data-testid="needs-you-foot"] [data-option]'))
    const inView = answers.filter((each) => seen.whole(each) && seen.found(each))
    const bad = inView
      .filter((each) => !(seen.whole(sentence) && seen.found(sentence) && at.top <= each.getBoundingClientRect().top + 0.5))
      .map((each) => each.getAttribute('data-option') ?? '')
    const next = Array.from(document.querySelectorAll<HTMLElement>('[data-testid="needs-you-foot"] > :not(.nu-foot-lead)')).find(
      (each) => each.getBoundingClientRect().height > 0
    )
    return {
      inView: inView.length,
      bad,
      under: next === undefined ? null : next.getBoundingClientRect().top - at.bottom,
      scrolled: seen.scrolled()
    }
  })

for (const where of [
  { width: 390, height: 844, scale: 1 },
  { width: 390, height: 844, scale: 1.5 },
  { width: 320, height: 568, scale: 1 }
]) {
  test(`the sentence about what an answer allows stands whole above every answer in view wherever the sheet's scroll stands, ${String(where.width)} by ${String(where.height)} at text ${String(where.scale * 100)}%`, async ({
    page
  }, info) => {
    await withSystemTextScale(page, where.scale)
    await openSheet(page, { width: where.width, height: where.height }, 'attention.pending_approval')
    for (const at of ['start', 'middle', 'end'] as const) {
      await scrollSheet(page, at)
      const sentence = await sentenceFrame(page)
      expect(sentence.bad, `answers in view that the sentence does not stand above, whole, with the sheet at its ${at}`).toEqual([])
      expect(sentence.scrolled, `only the sheet's own scroll moved, with the sheet at its ${at}`).toEqual(NOT_SCROLLED)
      // Nothing lies between the sentence's box and the next part of the block, so nothing of the request that
      // scrolls under the stuck sentence shows in a strip under it.
      expect(sentence.under, `the sentence's box ends where the next part of the block begins, with the sheet at its ${at}`).not.toBeNull()
      expect(Math.abs(sentence.under ?? Number.NaN), `no strip under the sentence, with the sheet at its ${at}`).toBeLessThanOrEqual(0.5)
      // The scroll's end holds the whole block: its answers are in view there, with the sentence above them.
      if (at === 'end') expect(sentence.inView, 'the sheet at its end shows an answer').toBeGreaterThan(0)
    }
    await page.screenshot({
      path: screenshotPath(`needs-you-sentence-${String(where.width)}x${String(where.height)}-${String(where.scale * 100)}-${info.project.name}`)
    })
  })
}

/**
 * The last control of the sheet's body, brought into view from the sheet's start the way a keyboard or a
 * screen reader does (focus) and the way a scroll to the nearest edge does: where it comes to rest against
 * the block that commits, which sticks at the sheet's lower edge where it fits. `below` and `under` are the
 * control's lower edge less the block's top edge, before and after: a positive figure is a control that
 * lies under the block.
 */
type Way = 'nearest' | 'tab' | 'focus'

type Kept = { last?: HTMLElement }

/** Sets the sheet at its start and keeps its last body control: the control's name, and where it lies against the block. */
const startOnTheLastOfTheBody = (page: Page) =>
  page.evaluate(() => {
    const sheet = document.querySelector<HTMLElement>('.sheet')
    const block = document.querySelector<HTMLElement>('.sheet > .dialog-footer')
    if (sheet === null || block === null) throw new Error('the sheet is not drawn')
    const controls = Array.from(
      sheet.querySelectorAll<HTMLElement>(':scope > .dialog-body :is(button, input, textarea, summary, [tabindex="0"])')
    ).filter((each) => each.getBoundingClientRect().height > 0)
    const control = controls[controls.length - 1]
    if (control === undefined) throw new Error('the body holds no control')
    sheet.scrollTop = 0
    ;(window as unknown as Kept).last = control
    return {
      name: (control.textContent ?? control.tagName).trim().slice(0, 30),
      below: control.getBoundingClientRect().bottom - block.getBoundingClientRect().top
    }
  })

/**
 * Brings the kept control into view the way that a person or a script does: a scroll to the nearest edge; real
 * Tab key presses from the start of the page (as a keyboard user reaches it, bounded at forty); or the
 * focus call, then two frames, since an engine may end the scroll that a focus asks for after the call returns.
 */
const bringIn = async (page: Page, how: Way, browserName: string): Promise<void> => {
  if (how === 'nearest') {
    await page.evaluate(() => {
      ;(window as unknown as Kept).last?.scrollIntoView({ block: 'nearest', inline: 'nearest' })
    })
  } else if (how === 'focus') {
    await page.evaluate(
      () =>
        new Promise<void>((done) => {
          // A control that has the focus already scrolls nothing at a focus call: take it off first.
          if (document.activeElement instanceof HTMLElement) document.activeElement.blur()
          ;(window as unknown as Kept).last?.focus()
          requestAnimationFrame(() => {
            requestAnimationFrame(() => {
              done()
            })
          })
        })
    )
  } else {
    await page.evaluate(() => {
      if (document.activeElement instanceof HTMLElement) document.activeElement.blur()
    })
    // WebKit on a Mac passes over a button that has no tab index unless Option is held, as the walks of the other
    // specs hold it.
    const tab = `${browserName === 'webkit' && platform() === 'darwin' ? 'Alt+' : ''}Tab`
    for (let presses = 0; presses < 40; presses += 1) {
      await page.keyboard.press(tab)
      if (await page.evaluate(() => document.activeElement === (window as unknown as Kept).last)) return
    }
  }
}

/** Where the kept control lies against the block after it was brought in: a positive `under` is under the block. */
const restOfTheLastOfTheBody = (page: Page, how: Way) =>
  page.evaluate((way) => {
    const { seen, last } = window as unknown as { seen: SeenRoom } & Kept
    const block = document.querySelector<HTMLElement>('.sheet > .dialog-footer')
    if (block === null || last === undefined) throw new Error('the sheet is not drawn')
    return {
      stuck: getComputedStyle(block).position === 'sticky',
      under: last.getBoundingClientRect().bottom - block.getBoundingClientRect().top,
      whole: seen.whole(last),
      found: seen.found(last),
      focused: way === 'nearest' ? true : document.activeElement === last,
      scrolled: seen.scrolled()
    }
  }, how)

/**
 * Focus on the answer that sends a question, which is a control of the block that commits and not of the
 * body: where the sheet's scroll stood at its start and where it stands after the focus.
 */
const focusOnTheAnswer = (page: Page) =>
  page.evaluate(() => {
    const sheet = document.querySelector<HTMLElement>('.sheet')
    const answer = document.querySelector<HTMLElement>('[data-testid="needs-you-foot"] [data-testid="question-send"]')
    if (sheet === null || answer === null) throw new Error('the sheet is not drawn')
    sheet.scrollTop = 0
    const before = sheet.scrollTop
    answer.focus()
    return { before, after: sheet.scrollTop, focused: document.activeElement === answer }
  })

for (const where of [
  { width: 390, height: 844, scale: LARGEST, words: 'the largest text' },
  { width: 390, height: 740, scale: 1.5, words: 'text 150%' }
]) {
  test(`the last control of a question's body, brought into view by focus and by a scroll to the nearest edge, rests whole above the block that sticks at the sheet's lower edge, ${String(where.width)} by ${String(where.height)} at ${where.words}`, async ({
    page,
    browserName
  }) => {
    await withSystemTextScale(page, where.scale)
    await openSheet(page, { width: where.width, height: where.height }, 'attention.pending_input')
    // An answer is chosen, so that Send answer can take the focus; the answers then stand still again.
    await page.getByTestId('question').first().getByRole('radio').first().check()
    await expect(page.getByTestId('needs-you-sheet')).toHaveAttribute('data-settled', 'true')
    // The form where the block sticks: the case is about it alone.
    await expect(page.getByTestId('needs-you-sheet')).toHaveAttribute('data-fit', 'fits')
    for (const how of ['nearest', 'tab', 'focus'] as const) {
      const start = await startOnTheLastOfTheBody(page)
      await bringIn(page, how, browserName)
      const rest = { ...start, ...(await restOfTheLastOfTheBody(page, how)) }
      expect(rest.stuck, 'the block sticks at the sheet lower edge').toBe(true)
      expect(rest.below, `${rest.name} lies under the block with the sheet at its start, so there is a scroll to make`).toBeGreaterThan(0)
      expect(rest.focused, `${rest.name} has the focus`).toBe(true)
      expect(rest.scrolled, 'only the sheet scrolled: not its body or the page').toEqual(NOT_SCROLLED)
      expect(rest.under, `${rest.name} brought in by ${how} rests above the top edge of the block`).toBeLessThanOrEqual(1)
      expect(rest, `${rest.name} brought in by ${how} is whole in the room that a person sees and found at its centre`).toMatchObject({
        whole: true,
        found: true
      })
    }
    // The room is given to what the body brings into view alone: an answer of the block is in view where it
    // stands, and focus on it moves nothing in the sheet.
    const answer = await focusOnTheAnswer(page)
    expect(answer.focused, 'Send answer has the focus').toBe(true)
    expect(answer.after, 'focus on an answer of the block leaves the sheet where it was').toBe(answer.before)
  })
}

test('at the largest text on 320 by 568 the sentence stands above the answers and is reached with them', async ({
  page
}, info) => {
  await withSystemTextScale(page, LARGEST)
  await openSheet(page, { width: 320, height: 568 }, 'attention.pending_approval')
  const first = await firstLine(page)
  expect(first, 'one line of the request stands whole in the room that a person sees and is found').toMatchObject({
    whole: true,
    found: true
  })
  const found = await reached(page)
  for (const each of found.answers) {
    expect(each, `${each.name} is reached by the sheet's scroll, whole, and found at its centre`).toMatchObject({
      whole: true,
      found: true
    })
  }
  expect(found.close, "Close is reached by the sheet's scroll, whole, and found at its centre").toMatchObject({
    whole: true,
    found: true
  })
  expect(found.scrolled, 'the measure scrolled only the sheet: not its body or the page').toEqual(NOT_SCROLLED)
  // The sheet at its end: the answers are in view, and the sentence, whole, stands above them.
  await scrollSheet(page, 'end')
  const sentence = await sentenceFrame(page)
  expect(sentence.inView, 'the sheet at its end shows an answer').toBeGreaterThan(0)
  expect(sentence, 'the sentence is reached with the answers, above them').toMatchObject({
    bad: [],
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

// The block is asserted fixed at 390 by 844 with the default text and with text at 150%, where both engines
// report 'fits' with more than 16 px to spare (about 204 and 28 px). At 200% the engines stand on the two sides
// of the threshold, so that case follows the form the sheet reports; at 320 by 568 the form is 'scrolls' far
// from the threshold.
for (const where of [
  { width: 390, height: 844, scale: 1, form: 'fits' },
  { width: 390, height: 844, scale: 1.5, form: 'fits' },
  { width: 390, height: 844, scale: 2, form: undefined },
  { width: 320, height: 568, scale: 1.5, form: 'scrolls' }
] as const) {
  test(`every answer stands at the same place while the head's words change and a second request arrives, ${String(where.width)} by ${String(where.height)} at text ${String(where.scale * 100)}%`, async ({
    page
  }) => {
    await withSystemTextScale(page, where.scale)
    await openSheet(page, { width: where.width, height: where.height }, 'attention.pending_approval')
    await recordAnswers(page)
    const fit = await page.getByTestId('needs-you-sheet').getAttribute('data-fit')
    if (where.form !== undefined) expect(fit, 'the form the sheet takes at this size').toBe(where.form)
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
    if (fit === 'fits') {
      // Where the block is fixed at the sheet's lower edge, nothing that arrives in the body moves an answer.
      for (const [index, each] of after.entries()) {
        const was = before[index]
        if (was === undefined) throw new Error('an answer came')
        for (const side of ['left', 'top', 'width', 'height'] as const) {
          expect(Math.abs(each[side] - was[side]), `${each.name}: ${side}, before ${String(was[side])}, after ${String(each[side])}`).toBeLessThan(0.5)
        }
      }
      return
    }
    // Where the block goes by with the request, a line that arrives above it moves it: the answers keep their
    // shape, and a press that comes while they have just moved sends nothing.
    expect(fit, 'the block scrolls at this size').toBe('scrolls')
    for (const [index, each] of after.entries()) {
      const was = before[index]
      if (was === undefined) throw new Error('an answer came')
      expect(Math.abs(each.width - was.width), `${each.name}: its width stays`).toBeLessThan(0.5)
      expect(Math.abs(each.height - was.height), `${each.name}: its height stays`).toBeLessThan(0.5)
    }
    await page.locator('[data-testid="needs-you-foot"] [data-option]').last().evaluate((element) => (element as HTMLElement).click())
    expect(await answersGiven(page), 'a press soon after the answers moved sent nothing').toHaveLength(0)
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

/** A second request of the session arrives: the host lists it as it lists the first, waiting. */
async function addASecondRequest(page: Page): Promise<void> {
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
}

/** A second request of the session arrives, and the sheet reads the session's requests again: the sheet counts 'Request 1 of 2'. */
async function holdASecondRequest(page: Page): Promise<void> {
  await addASecondRequest(page)
  await readNow(page)
  await expect(page.getByTestId('needs-you-step')).toHaveText('Request 1 of 2')
}

/**
 * Opens the sheet of an item that is one of several: the questions of the harness come in twos, and an approval
 * is given its second request before the sheet's first read. The sheet holds its form from the request it first
 * draws, so the count line stands as the sheet takes its form. `afterTheSecond` runs once the second request is
 * there, before the first read (an approval's only).
 */
async function openSheetOfSeveral(
  page: Page,
  size: { readonly width: number; readonly height: number },
  rule: Rule,
  afterTheSecond?: (page: Page) => Promise<void>
): Promise<void> {
  await openSheet(
    page,
    size,
    rule,
    rule === 'attention.pending_approval'
      ? async (opening) => {
          await addASecondRequest(opening)
          await afterTheSecond?.(opening)
        }
      : undefined
  )
  await expect(page.getByTestId('needs-you-step')).toHaveText('Request 1 of 2')
  await expect(page.getByTestId('needs-you-sheet')).toHaveAttribute('data-settled', 'true')
}

/**
 * What the sheet's form rests on, read at the sheet's start with no scroll of ours: the form it reports, the
 * room, the block's height, the parts of the old floor (the grip, one row of the head, the body's padding, one
 * line of the body's text), what the body holds above the request's first line (the count line with its gap),
 * and where that first line lies against the block that commits.
 */
const formFigures = (page: Page) =>
  page.evaluate(() => {
    const sheet = document.querySelector<HTMLElement>('.sheet')
    const block = sheet?.querySelector<HTMLElement>(':scope > .dialog-footer')
    const body = sheet?.querySelector<HTMLElement>(':scope > .dialog-body')
    const header = sheet?.querySelector<HTMLElement>(':scope > .dialog-header')
    const grip = sheet?.querySelector<HTMLElement>(':scope > .sheet-grip')
    const root = document.querySelector<HTMLElement>('[data-testid="needs-you-sheet"]')
    const step = document.querySelector<HTMLElement>('[data-testid="needs-you-step"]')
    const heading = document.querySelector<HTMLElement>('[data-testid="approval"] h3, [data-testid="question-text"]')
    if (!sheet || !block || !body || !header || !grip || !root || !heading) throw new Error('the sheet is not drawn')
    const pixels = (value: string) => Number.parseFloat(value) || 0
    const close = header.querySelector<HTMLElement>('[data-sheet-close]')
    const headStyle = getComputedStyle(header)
    const bodyStyle = getComputedStyle(body)
    const range = document.createRange()
    range.selectNodeContents(heading)
    const line = range.getClientRects()[0]
    if (line === undefined) throw new Error('the request has no line')
    const cap = pixels(getComputedStyle(sheet).maxHeight)
    const seen = window.visualViewport?.height ?? window.innerHeight
    const sheetTop = sheet.getBoundingClientRect().top - sheet.scrollTop
    return {
      fit: root.getAttribute('data-fit'),
      counted: step !== null,
      room: Number.isFinite(cap) ? Math.min(cap, seen) : seen,
      block: block.offsetHeight,
      blockTop: block.getBoundingClientRect().top,
      grip: grip.offsetHeight,
      header: header.offsetHeight,
      headRow: Math.min(header.offsetHeight, (close?.offsetHeight ?? 0) + pixels(headStyle.paddingTop) + pixels(headStyle.paddingBottom)),
      padding: pixels(bodyStyle.paddingTop) + pixels(bodyStyle.paddingBottom),
      line: pixels(getComputedStyle(sheet).getPropertyValue('--nu-line')),
      above: step === null ? 0 : heading.getBoundingClientRect().top - step.getBoundingClientRect().top,
      firstTop: line.top - sheetTop,
      firstBottom: line.bottom - sheetTop,
      startsAt: sheet.scrollTop
    }
  })

// The figures that the form rests on, printed, at each size and text size that the frame spec holds the sheet to,
// for both kinds of request, each one of several so that the count line stands.
test("the block's form and the request's first line at the sizes of the frame spec, each request one of several", async ({ page }) => {
  test.setTimeout(240_000)
  const sizes = [
    { width: 390, height: 844, scale: 1 },
    { width: 390, height: 844, scale: 1.5 },
    { width: 390, height: 740, scale: 1.5 },
    { width: 390, height: 844, scale: LARGEST },
    { width: 320, height: 568, scale: 1 },
    { width: 320, height: 568, scale: 1.5 },
    { width: 320, height: 568, scale: LARGEST },
    { width: 844, height: 390, scale: 1 },
    { width: 844, height: 390, scale: LARGEST },
    { width: 667, height: 375, scale: 1 },
    { width: 667, height: 375, scale: LARGEST }
  ]
  const lines: string[] = []
  for (const rule of ['attention.pending_approval', 'attention.pending_input'] as const) {
    for (const size of sizes) {
      await withSystemTextScale(page, size.scale)
      await openSheetOfSeveral(page, { width: size.width, height: size.height }, rule)
      const at = await formFigures(page)
      const rounded = (value: number) => (Math.round(value * 100) / 100).toFixed(2)
      const old = at.grip + at.headRow + at.padding + at.line
      lines.push(
        `${rule.replace('attention.pending_', '')} ${String(size.width)}x${String(size.height)} text ${String(Math.round(size.scale * 100))}%: fit ${String(at.fit)}, counted ${String(at.counted)}, room ${rounded(at.room)}, block ${rounded(at.block)}, old floor ${rounded(old)} (grip ${rounded(at.grip)}, head row ${rounded(at.headRow)} of ${rounded(at.header)}, padding ${rounded(at.padding)}, line ${rounded(at.line)}), above the first line ${rounded(at.above)}, first line ${rounded(at.firstTop)} to ${rounded(at.firstBottom)}, scroll ${rounded(at.startsAt)}, block top ${rounded(at.blockTop)}, left under the old floor ${rounded(at.room - at.block - old)}, with the count line ${rounded(at.room - at.block - old - at.above)}, with the first line ${rounded(at.room - at.block - at.firstBottom)}`
      )
    }
  }
  console.log(`FORM-FIGURES\n${lines.join('\n')}`)
})

/**
 * The request's first line as the sheet opens, with no scroll of ours: the form the sheet reports, where its
 * scroll stands, and whether the line lies whole in the room that a person sees and a finger at it finds it.
 */
const firstLineAtStart = (page: Page) =>
  page.evaluate(() => {
    const { seen } = window as unknown as { seen: SeenRoom }
    const heading = document.querySelector<HTMLElement>('[data-testid="approval"] h3, [data-testid="question-text"]')
    const sheet = document.querySelector<HTMLElement>('.sheet')
    const root = document.querySelector<HTMLElement>('[data-testid="needs-you-sheet"]')
    const block = document.querySelector<HTMLElement>('.sheet > .dialog-footer')
    if (heading === null || sheet === null || root === null || block === null) throw new Error('the request is not drawn')
    const range = document.createRange()
    range.selectNodeContents(heading)
    const line = range.getClientRects()[0]
    if (line === undefined) throw new Error('the request has no line')
    const hit = document.elementFromPoint(line.left + line.width / 2, line.top + line.height / 2)
    const view = seen.room(heading)
    return {
      fit: root.getAttribute('data-fit'),
      scrollTop: sheet.scrollTop,
      whole: seen.inside(line, heading),
      found: hit !== null && heading.contains(hit),
      sticks: getComputedStyle(block).position === 'sticky',
      lineBottom: line.bottom,
      blockTop: block.getBoundingClientRect().top,
      numbers: JSON.stringify({
        line: [line.top, line.bottom],
        room: [view.top, view.bottom],
        block: [block.getBoundingClientRect().top, block.getBoundingClientRect().bottom]
      })
    }
  })

// The first line of the request, whole, as the sheet opens: where the block sticks at the sheet's lower edge
// ('fits') the line lies whole above it with no scroll of ours; where the room cannot hold the line above the
// block the sheet takes the form 'scrolls' and opens with the line in view. Each request is one of several, so
// that the count line stands above the line; both kinds, at sizes that give each form. Three of these expect
// 'fits' where the earlier floor gave 'fits' too (the approval and the question at 390 by 844, the question at
// 320 by 568): they hold the floor's upper side. Each stands at least 16 px from the threshold in both engines
// (the slack of the first line against the block, in the engines' own readings: approval at 390 by 844 about
// 204, question at 390 by 844 about 366, question at 320 by 568 about 123, approval at 320 by 568 about -39 in
// WebKit and -60 in Chromium, question at 844 by 390 about -16.4 and at 667 by 375 about -29.6).
const FIT_TOLERANCE = 1 // the sheet's own declared tolerance for a block that fits
for (const where of [
  { rule: 'attention.pending_approval', words: 'an approval', width: 390, height: 844, scale: 1, form: 'fits' },
  { rule: 'attention.pending_approval', words: 'an approval', width: 390, height: 740, scale: 1.5, form: 'scrolls' },
  { rule: 'attention.pending_approval', words: 'an approval', width: 320, height: 568, scale: 1, form: 'scrolls' },
  { rule: 'attention.pending_input', words: 'a question', width: 390, height: 844, scale: 1, form: 'fits' },
  { rule: 'attention.pending_input', words: 'a question', width: 320, height: 568, scale: 1, form: 'fits' },
  { rule: 'attention.pending_input', words: 'a question', width: 844, height: 390, scale: 1, form: 'scrolls' },
  { rule: 'attention.pending_input', words: 'a question', width: 667, height: 375, scale: 1, form: 'scrolls' }
] as const) {
  test(`${where.words} among several at ${String(where.width)} by ${String(where.height)} and text ${String(where.scale * 100)}% has the form '${where.form}' and its first line whole in view as the sheet opens`, async ({
    page
  }) => {
    await withSystemTextScale(page, where.scale)
    await openSheetOfSeveral(page, { width: where.width, height: where.height }, where.rule)
    const at = await firstLineAtStart(page)
    expect(at.fit, `the form the sheet takes ${at.numbers}`).toBe(where.form)
    expect(at.scrollTop, 'the sheet opens at its start, and the case scrolled nothing').toBe(0)
    expect(at.sticks, `the block sticks at the sheet's lower edge exactly where the form is 'fits' ${at.numbers}`).toBe(where.form === 'fits')
    if (where.form === 'fits') {
      expect(
        at.lineBottom,
        `where the block sticks, the lower edge of the first line is not under the block's top edge ${at.numbers}`
      ).toBeLessThanOrEqual(at.blockTop + FIT_TOLERANCE)
    }
    expect(at.whole, `the first line of the request lies whole in the room that a person sees ${at.numbers}`).toBe(true)
    expect(at.found, `a finger at the first line of the request finds the request's words ${at.numbers}`).toBe(true)
  })
}

test('a press at the place of Next request, at once after it, answers nothing of the request that comes', async ({ page }) => {
  await openSheet(page, { width: 390, height: 844 }, 'attention.pending_approval')
  await holdASecondRequest(page)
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
  // The form is asserted and its figures printed before the trigger, so that the press begins inside the settle
  // time: between the answers' first frame and the pointer's press stand three calls (the press's reading of the
  // answer, the pointer's move and its going down). The sheet is asserted to be in that form again after the press.
  await noteForm(page, 'fits')
  await page.getByRole('button', { name: 'Try again' }).click()
  // The press comes in the first frame in which an answer stands, with a real pointer held for a tap's
  // length: the answers have not stood still, so it answers nothing and says so.
  const answerOnShow = page.locator('[data-testid="needs-you-foot"] [data-option]:not([disabled])').first()
  await pressBy(page, answerOnShow)
  await expect(page.getByTestId('needs-you-refused'), 'the press inside the time says why nothing was sent').toContainText(
    /the sheet had just moved/
  )
  expect(await formOf(page), "the sheet was in the form 'fits' when the press came").toBe('fits')
  expect(await answersGiven(page), 'a press inside the time answered nothing').toHaveLength(0)
  await expect(page.getByTestId('needs-you-sheet')).toHaveAttribute('data-settled', 'true')
  await pressIn(page, answerOnShow, 'fits')
  await expect.poll(async () => (await answersGiven(page)).length, { message: 'a press after the time answers, once' }).toBe(1)
})

/**
 * Each line of what the agent sent: whether its rectangle comes inside the room that a person sees once the
 * sheet's scroll has reached it, and whether a finger at the line finds the request's own words.
 */
const sentLines = (page: Page) =>
  page.evaluate(() => {
    const { seen } = window as unknown as { seen: SeenRoom }
    const sheet = document.querySelector<HTMLElement>('.sheet')
    const sent = document.querySelector<HTMLElement>('[data-testid="approval-sent"]')
    const source = document.querySelector<HTMLElement>('[data-testid="approval-source"]')
    if (sheet === null || sent === null || source === null) throw new Error('what the agent sent is not drawn')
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
      const view = seen.room(sent)
      const drawn = linesNow()[index]
      if (drawn === undefined) {
        failures.push(`line ${String(index + 1)} is not drawn`)
        continue
      }
      // The line is brought to the middle of the room, so that an engine that rounds the scroll to whole
      // points still leaves it inside (the sheet's own end holds it where it cannot go further).
      if (drawn.bottom > view.bottom || drawn.top < view.top) {
        sheet.scrollTop += (drawn.top + drawn.bottom) / 2 - (view.top + view.bottom) / 2
      }
      const moved = linesNow()[index]
      if (moved === undefined || !seen.inside(moved, sent)) {
        failures.push(`line ${String(index + 1)} does not come inside the room that a person sees`)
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
  test(`every line of what the agent sent comes inside the room that a person sees by the sheet's scroll,${String(where.width)} by ${String(where.height)} at text ${String(Math.round(where.scale * 100))}%`, async ({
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

// ---- THE FORM IS HELD WHILE ONE REQUEST STANDS ----
// The sheet takes its form as a request is first drawn in it. Content that comes above the request later (the
// banner of a failed read, the count line of a second request, a message of the app) changes no form: where the
// block stands at the sheet's lower edge it stays there, with its rectangles and marks, and where it is the last
// part of the scroll the form stays and a press just after the block moved sends nothing. The form is decided
// again only when the request, the head, the block, the room, the text size or an opening of the sheet changes.

/** The words of the banner that a failed read draws above the request that the last good read found. */
const STALE_READ = 'last read some time ago'

/** The longest that a read is given to fail or to answer again: the reads come every 1.5 seconds. */
const READ_BOUND = 10_000

/** Makes the host's reads of the session's requests fail (the banner comes at the next read), or answer again. */
async function failReads(page: Page, rule: Rule, failing: boolean): Promise<void> {
  await page.evaluate(
    ({ asked, fail }) => {
      if (asked === 'attention.pending_input') {
        window.krTestHost?.questions.setReachable(!fail)
        return
      }
      const records = window.krTestHost?.records as unknown as { sessionAgents: (session: string) => unknown } | undefined
      if (records === undefined) throw new Error('the host is not held')
      const kept = window as unknown as { agentsAsRead?: (session: string) => unknown }
      if (fail) {
        if (kept.agentsAsRead === undefined) kept.agentsAsRead = records.sessionAgents.bind(records)
        records.sessionAgents = () => {
          throw new Error('The host cannot be reached.')
        }
      } else if (kept.agentsAsRead !== undefined) {
        records.sessionAgents = kept.agentsAsRead
      }
    },
    { asked: rule, fail: failing }
  )
}

/**
 * The held request ends: the host no longer lists it (a question is answered elsewhere). An approval is kept, with
 * its place in the list, for `bringBackTheHeldRequest`.
 */
const endTheHeldRequest = (page: Page, rule: Rule) =>
  page.evaluate(
    ({ asked, session }) => {
      if (asked === 'attention.pending_input') {
        const first = window.krTestHost?.questions.held()[0]
        if (first === undefined) throw new Error('the host holds no question')
        window.krTestHost?.questions.answerElsewhere(first.question_id)
        return
      }
      const resources = window.krTestHost?.records.agentOf(session).resources as unknown as PendingResource[] | undefined
      const at = resources?.findIndex((each) => each.kind === 'approval' && each.state === 'pending') ?? -1
      if (resources === undefined || at < 0) throw new Error('the session holds no approval')
      const [removed] = resources.splice(at, 1)
      Object.assign(window, { endedRequest: { at, removed } })
    },
    { asked: rule, session: SESSION_MAIN }
  )

/** The approval that `endTheHeldRequest` took out is listed again, at the place it had: the same request, back. */
const bringBackTheHeldRequest = (page: Page) =>
  page.evaluate((session) => {
    const kept = (window as unknown as { endedRequest?: { at: number; removed: PendingResource } }).endedRequest
    const resources = window.krTestHost?.records.agentOf(session).resources as unknown as PendingResource[] | undefined
    if (kept === undefined || resources === undefined) throw new Error('no approval was taken out of the host')
    resources.splice(kept.at, 0, kept.removed)
  }, SESSION_MAIN)

/**
 * What a person sees of the block that commits: the form, the block's rectangle, and each answer's rectangle and
 * mark; `shapes` are the answers' sizes and marks with no place.
 */
const lookOfBlock = (page: Page) =>
  page.evaluate(() => {
    const root = document.querySelector<HTMLElement>('[data-testid="needs-you-sheet"]')
    const block = document.querySelector<HTMLElement>('.sheet > .dialog-footer')
    if (root === null || block === null) throw new Error('the sheet is not drawn')
    const round = (value: number) => (Math.round(value * 4) / 4).toFixed(2)
    const size = (element: Element) => {
      const at = element.getBoundingClientRect()
      return `${round(at.width)} by ${round(at.height)}`
    }
    const place = (element: Element) => {
      const at = element.getBoundingClientRect()
      return `${round(at.left)} ${round(at.top)}`
    }
    const buttons = Array.from(block.querySelectorAll<HTMLElement>('button'))
    const named = (each: HTMLElement) =>
      `${each.getAttribute('data-option') ?? each.textContent?.trim() ?? ''}, mark ${each.closest('[data-emphasis]')?.getAttribute('data-emphasis') ?? 'none'}`
    return {
      form: root.getAttribute('data-fit'),
      block: `${place(block)}, ${size(block)}`,
      answers: buttons.map((each) => `${named(each)}, ${place(each)}, ${size(each)}`),
      shapes: buttons.map((each) => `${named(each)}, ${size(each)}`)
    }
  })

/**
 * Waits until the answers' rectangles and marks have stood still across 200 ms: the answer that was just pressed
 * gives its press feedback back over a short time, and its rectangle is the answer's again only when that has ended.
 */
const answersStandStill = (page: Page) =>
  expect
    .poll(
      async () => {
        const before = (await lookOfBlock(page)).answers
        await page.waitForTimeout(200)
        return (await lookOfBlock(page)).answers.join('|') === before.join('|')
      },
      { timeout: READ_BOUND }
    )
    .toBe(true)

/** How many answers the host was given: an approval's through the recorded respond, a question's as sent. */
const answersSent = (page: Page, rule: Rule) =>
  rule === 'attention.pending_input'
    ? page.evaluate(() => window.krTestHost?.questions.sent.length ?? 0)
    : answersGiven(page).then((given) => given.length)

/** The answer that commits: Send answer of a question, the last answer of an approval's foot. */
const committing = (page: Page, rule: Rule) =>
  rule === 'attention.pending_input'
    ? page.getByTestId('question-send')
    : page.locator('[data-testid="needs-you-foot"] [data-option]').last()

/**
 * The heights of the sheet's head and of its block (their `offsetHeight`) and the room, as the form's key reads
 * them: the room is the sheet's own height cap or the visual viewport's height, whichever is the smaller.
 */
const keyedHeights = (page: Page) =>
  page.evaluate(() => {
    const sheet = document.querySelector<HTMLElement>('.sheet')
    const head = sheet?.querySelector<HTMLElement>(':scope > .dialog-header')
    const block = sheet?.querySelector<HTMLElement>(':scope > .dialog-footer')
    if (!sheet || !head || !block) throw new Error('the sheet is not drawn')
    const cap = Number.parseFloat(getComputedStyle(sheet).maxHeight)
    const seen = window.visualViewport?.height ?? window.innerHeight
    return { head: head.offsetHeight, block: block.offsetHeight, room: Number.isFinite(cap) ? Math.min(cap, seen) : seen }
  })

/**
 * Opens the sheet of one of several at 390 wide, in a room whose height leaves `spare` px for the first line above
 * the block: the sheet is opened at 844, measured, and opened again at the height that gives that spare (the room
 * is 88 per cent of the screen's height). `afterTheSecond` is given to both openings (see `openSheetOfSeveral`).
 */
async function openWithSpare(
  page: Page,
  rule: Rule,
  scale: number,
  spare: number,
  afterTheSecond?: (page: Page) => Promise<void>
): Promise<void> {
  await withSystemTextScale(page, scale)
  await openSheetOfSeveral(page, { width: 390, height: 844 }, rule, afterTheSecond)
  const height = Math.round(844 - ((await spareOf(page)) - spare) / 0.88)
  await openSheetOfSeveral(page, { width: 390, height }, rule, afterTheSecond)
  expect(Math.abs((await spareOf(page)) - spare), `the sheet opens with about ${String(spare)} px to spare, at ${String(height)} high`).toBeLessThan(12)
}

/** A thing that comes above the request while the sheet stands open, and goes again. */
interface Disturbance {
  readonly words: string
  readonly start: (page: Page, rule: Rule) => Promise<void>
  readonly arrived: (page: Page) => Promise<void>
  readonly stop: (page: Page, rule: Rule) => Promise<void>
  readonly gone: (page: Page) => Promise<void>
}

const theSheet = (page: Page) => page.getByTestId('needs-you-sheet')

const bannerOfAFailedRead: Disturbance = {
  words: 'the banner of a failed read',
  start: (page, rule) => failReads(page, rule, true),
  arrived: (page) => expect(theSheet(page).getByText(STALE_READ).first()).toBeVisible({ timeout: READ_BOUND }),
  stop: (page, rule) => failReads(page, rule, false),
  gone: (page) => expect(theSheet(page).getByText(STALE_READ)).toHaveCount(0, { timeout: READ_BOUND })
}

const aSecondRequest: Disturbance = {
  words: "a second request's count line",
  start: async (page) => {
    await addASecondRequest(page)
    await readNow(page)
  },
  arrived: (page) => expect(page.getByTestId('needs-you-step')).toHaveText('Request 1 of 2'),
  stop: async (page) => {
    await page.evaluate((session) => {
      const resources = window.krTestHost?.records.agentOf(session).resources as unknown as PendingResource[] | undefined
      const at = resources?.findIndex((each) => each.resource_id === 'second-request') ?? -1
      if (resources !== undefined && at >= 0) resources.splice(at, 1)
    }, SESSION_MAIN)
    await readNow(page)
  },
  gone: (page) => expect(page.getByTestId('needs-you-step')).toHaveCount(0, { timeout: READ_BOUND })
}

/**
 * The walk of a disturbance over an open sheet: where the sheet opened in 'fits', the form, the rectangles of the
 * answers and their marks are the same at every step, and a press after the settle time sends exactly one; where it
 * opened in 'scrolls', the form stays, the answers keep their sizes and marks, and a press just after the block
 * moved sends nothing and says why. The claims come last, after every reading.
 */
async function walkOver(page: Page, rule: Rule, scale: number, disturbance: Disturbance): Promise<void> {
  await withSystemTextScale(page, scale)
  await openSheet(page, { width: 390, height: 844 }, rule)
  if (rule === 'attention.pending_approval') await recordAnswers(page)
  else await page.getByTestId('question').first().getByRole('radio').first().check()
  const opened = await lookOfBlock(page)

  await disturbance.start(page, rule)
  await disturbance.arrived(page)
  const during = await lookOfBlock(page)
  // Where the block goes by with the request it has just moved: a person scrolls to it, as it lies at the end of the
  // request, and presses it with a finger as soon as it is in view, which is inside the time.
  let hasty: { sent: number; said: number } | null = null
  if (opened.form === 'scrolls') {
    const answer = committing(page, rule)
    const needs: Record<string, Locator> =
      rule === 'attention.pending_approval'
        ? {
            'the sentence': page.getByTestId('approval-authority'),
            'the other answer': page.locator('[data-testid="needs-you-foot"] [data-option]').first()
          }
        : {}
    // What this branch shows: in the form that scrolls a finger reaches the answer only by a scroll, and the scroll
    // itself starts the answers' time, so the press that follows it at once is refused. The banner's move ALONE is
    // shown by the form that fits (the walk's other branch). The form is asserted and printed before the scroll,
    // so that the press begins inside the settle time: after the scroll stand three calls (the press's reading of
    // the answer, the pointer's move and its going down). The sheet is asserted to be in that form again after it.
    await noteForm(page, 'scrolls')
    await bringIntoView(page, answer, needs)
    await pressBy(page, answer)
    await expect(
      page.getByTestId('needs-you-refused'),
      'the press that follows the scroll at once is refused for the sheet that had just moved'
    ).toContainText(/the sheet had just moved/)
    expect(await formOf(page), "the sheet was in the form 'scrolls' when the press came").toBe('scrolls')
    hasty = { sent: await answersSent(page, rule), said: await page.getByTestId('needs-you-refused').count() }
  }
  // Looked at, not only measured: an approval with the banner above it, in the form the sheet opened in.
  if (rule === 'attention.pending_approval' && disturbance === bannerOfAFailedRead) {
    await page.screenshot({
      path: screenshotPath(
        `needs-you-held-banner-approval-${String(Math.round(scale * 100))}-${String(opened.form)}-${test.info().project.name}`
      )
    })
  }
  await disturbance.stop(page, rule)
  await disturbance.gone(page)
  const after = await lookOfBlock(page)
  let pressed = -1
  if (opened.form === 'fits') {
    await pressAnswer(page, committing(page, rule))
    await page.waitForTimeout(400)
    pressed = await answersSent(page, rule)
  }

  if (hasty !== null) {
    expect(hasty.sent, `a press just after ${disturbance.words} moved the block sends nothing`).toBe(0)
    expect(hasty.said, 'the block says why').toBe(1)
    expect(during.shapes, `the answers keep their sizes and marks while ${disturbance.words} stands`).toEqual(opened.shapes)
    expect(after.shapes, `the answers keep their sizes and marks after ${disturbance.words} has gone`).toEqual(opened.shapes)
  } else {
    expect(pressed, 'a press after the settle time sends exactly one').toBe(1)
    expect(during.answers, `the answers' rectangles and marks while ${disturbance.words} stands`).toEqual(opened.answers)
    expect(during.block, `the block's rectangle while ${disturbance.words} stands`).toBe(opened.block)
    expect(after.answers, `the answers' rectangles and marks after ${disturbance.words} has gone`).toEqual(opened.answers)
  }
  expect(during.form, `the form while ${disturbance.words} stands, the sheet opened in '${String(opened.form)}'`).toBe(opened.form)
  expect(after.form, `the form after ${disturbance.words} has gone`).toBe(opened.form)
}

for (const where of [
  { rule: 'attention.pending_input', words: 'a question', scale: 1.5 },
  { rule: 'attention.pending_input', words: 'a question', scale: LARGEST },
  { rule: 'attention.pending_approval', words: 'an approval', scale: 1.5 },
  { rule: 'attention.pending_approval', words: 'an approval', scale: LARGEST }
] as const) {
  test(`${where.words} holds the form it opened in while the banner of a failed read comes and goes, 390 by 844 at text ${String(Math.round(where.scale * 100))}%`, async ({
    page
  }) => {
    test.setTimeout(120_000)
    await walkOver(page, where.rule, where.scale, bannerOfAFailedRead)
  })
}

for (const scale of [1.5, LARGEST]) {
  test(`an approval holds the form it opened in while a second request arrives and goes, 390 by 844 at text ${String(Math.round(scale * 100))}%`, async ({
    page
  }) => {
    test.setTimeout(120_000)
    await walkOver(page, 'attention.pending_approval', scale, aSecondRequest)
  })
}

// The press that is refused needs no scroll where the block stands at the sheet's lower edge, which the default text
// gives at this size in both engines (about 230 px to spare).
test('an approval holds the form it opened in while the message of a refused answer comes and goes, 390 by 844 at text 100%', async ({
  page
}) => {
    test.setTimeout(120_000)
    await openSheet(page, { width: 390, height: 844 }, 'attention.pending_approval')
    await recordAnswers(page)
    const opened = await lookOfBlock(page)
    expect(opened.form, "the sheet opens in 'fits' at the default text").toBe('fits')
    // The host refuses the first answer: the request stays, and the app says so in a message at the top of the body.
    await page.evaluate(() => {
      const records = window.krTestHost?.records as unknown as
        | { respond: (params: { resource_id: string; option_id: string }, unconfirmed: boolean) => unknown }
        | undefined
      if (records === undefined) throw new Error('the host is not held')
      const respond = records.respond.bind(records)
      let refusing = true
      records.respond = (params, unconfirmed) => {
        if (!refusing) return respond(params, unconfirmed)
        refusing = false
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
    await pressAnswer(page, committing(page, 'attention.pending_approval'))
    const message = page.locator('.sheet .toast')
    await expect(message).toBeVisible({ timeout: READ_BOUND })
    await answersStandStill(page)
    const during = await lookOfBlock(page)
    await message.getByRole('button', { name: 'Dismiss' }).click()
    await expect(message).toHaveCount(0, { timeout: READ_BOUND })
    const after = await lookOfBlock(page)
    expect(during.answers, "the answers' rectangles and marks while the message stands").toEqual(opened.answers)
    expect(after.answers, "the answers' rectangles and marks after the message has gone").toEqual(opened.answers)
    expect(during.form, 'the form while the message stands').toBe(opened.form)
    expect(after.form, 'the form after the message has gone').toBe(opened.form)
})

// A sheet that opens over a banner counts it and keeps its form when the banner goes: the held request ends, the
// next read fails, and Next request draws the next request under the banner. A question at the largest text and
// an approval with 60 px to spare both open in 'fits', and the banner is taller than what they have to spare.
for (const where of [
  { rule: 'attention.pending_input', words: 'a question', scale: LARGEST, spare: null },
  { rule: 'attention.pending_approval', words: 'an approval', scale: 1, spare: 60 }
] as const) {
  test(`${where.words} that opens over a banner counts it, and keeps its form when the banner goes, 390 wide at text ${String(Math.round(where.scale * 100))}%`, async ({
    page
  }) => {
    test.setTimeout(120_000)
    if (where.spare === null) {
      await withSystemTextScale(page, where.scale)
      await openSheet(page, { width: 390, height: 844 }, where.rule)
    } else {
      await openWithSpare(page, where.rule, where.scale, where.spare)
    }
    const opened = await lookOfBlock(page)
    await endTheHeldRequest(page, where.rule)
    await expect(page.getByTestId('needs-you-ended')).toBeVisible({ timeout: READ_BOUND })
    const ended = await page.evaluate(() => document.querySelector('.sheet > .dialog-footer')?.getBoundingClientRect().height ?? null)
    await failReads(page, where.rule, true)
    await expect(theSheet(page).getByText(/could not be read|last read some time ago/).first()).toBeVisible({
      timeout: READ_BOUND
    })
    await page.getByRole('button', { name: /^Next request/ }).click()
    await expect(theSheet(page).getByText(STALE_READ).first()).toBeVisible({ timeout: READ_BOUND })
    const over = await lookOfBlock(page)
    // Looked at, not only measured: an approval that took the form 'scrolls' under the banner.
    if (where.rule === 'attention.pending_approval') {
      await page.screenshot({
        path: screenshotPath(`needs-you-held-over-banner-approval-${String(over.form)}-${test.info().project.name}`)
      })
    }
    await failReads(page, where.rule, false)
    await expect(theSheet(page).getByText(STALE_READ)).toHaveCount(0, { timeout: READ_BOUND })
    const after = await lookOfBlock(page)
    // The block between two requests holds no answers: its rectangle at each step, for the key's block height.
    console.log(
      `held request ${test.info().project.name}, ${where.words}: block opened ${opened.block}; ended, height ${String(ended)}; under the banner ${over.block}; after ${after.block}`
    )
    expect(opened.form, "the sheet opened in 'fits' before the request ended").toBe('fits')
    expect(over.form, "the form after Next request counts the banner above the request: 'scrolls'").toBe('scrolls')
    expect(after.form, 'the form after the banner has gone is the form the sheet took under it').toBe('scrolls')
  })
}

/** The host cannot read what any request asks: the sheet draws each in the body alone, with 'Try again' and no answer. */
async function makeEveryRequestUnreadable(page: Page): Promise<void> {
  await page.evaluate(() => {
    const records = window.krTestHost?.records as unknown as { inspect: (params: object) => object } | undefined
    if (records === undefined) throw new Error('the host is not held')
    records.inspect = () => {
      throw new Error('The host cannot read what this request asks.')
    }
  })
}

// A request that cannot be read draws no answer, so the block under it is the block of the ended view: the head, the
// block and the room (the three members of the form's key that a walk can move, asserted below at each step) are the
// same before and after Next request, and only the request that the sheet holds differs. The case changes neither
// the text size (it stays at 100%) nor the sheet's openings (the sheet is opened once): that no other member of the
// key differs is shown by the kill of row h2, which takes the held request out of the key and dies at the last
// assertion. The form that the sheet takes for the second request counts the banner above it, and it is not the
// form that the ended view left.
test('an unreadable approval that opens over a banner after Next request counts it, where the ended view left another form, 390 wide at text 100%', async ({
  page
}) => {
  test.setTimeout(120_000)
  await openWithSpare(page, 'attention.pending_approval', 1, 60, makeEveryRequestUnreadable)
  const unreadable = theSheet(page).getByTestId('approval-inspection-failed')
  const answers = page.locator('[data-testid="needs-you-foot"] [data-option]')
  await expect(unreadable, 'the first request is drawn as one that could not be read').toBeVisible()
  await expect(answers, 'an unreadable request draws no answer in the foot').toHaveCount(0)
  const opened = await lookOfBlock(page)
  const openedHeights = await keyedHeights(page)
  await endTheHeldRequest(page, 'attention.pending_approval')
  await expect(page.getByTestId('needs-you-ended')).toBeVisible({ timeout: READ_BOUND })
  const ended = await lookOfBlock(page)
  const endedHeights = await keyedHeights(page)
  await failReads(page, 'attention.pending_approval', true)
  await expect(theSheet(page).getByText(/could not be read|last read some time ago/).first()).toBeVisible({
    timeout: READ_BOUND
  })
  await page.getByRole('button', { name: /^Next request/ }).click()
  await expect(theSheet(page).getByText(STALE_READ).first()).toBeVisible({ timeout: READ_BOUND })
  await expect(unreadable, 'the second request is drawn as one that could not be read').toBeVisible()
  await expect(answers, 'the second request draws no answer in the foot').toHaveCount(0)
  const over = await lookOfBlock(page)
  const overHeights = await keyedHeights(page)
  console.log(
    `unreadable request ${test.info().project.name}: form ${String(opened.form)}, ended ${String(ended.form)}, under the banner ${String(over.form)}; head and block heights opened ${JSON.stringify(openedHeights)}, ended ${JSON.stringify(endedHeights)}, under the banner ${JSON.stringify(overHeights)}`
  )
  expect(opened.form, "the sheet opened in 'fits' before the request ended").toBe('fits')
  expect(ended.form, "the ended view left the form 'fits'").toBe('fits')
  expect(endedHeights, 'the block, the head and the room of the ended view are those of the unreadable request').toEqual(
    openedHeights
  )
  expect(
    overHeights,
    'the block, the head and the room after Next request are those of the ended view: only the request differs'
  ).toEqual(endedHeights)
  expect(over.form, "the form after Next request counts the banner above the second request: 'scrolls', not the ended view's").toBe(
    'scrolls'
  )
})

// A request that ends and comes back is the same request with answers of the same shape, so the request that the sheet
// holds and the shape of its answers do not change: of what starts the answers' time again, only their return is new.
// A press in the first frame in which an answer stands again answers nothing and says so.
test('answers that come back after their request ended and returned take no press at once, and one that begins after the time answers', async ({
  page
}) => {
  test.setTimeout(120_000)
  await openSheet(page, { width: 390, height: 844 }, 'attention.pending_approval')
  await recordAnswers(page)
  const answers = page.locator('[data-testid="needs-you-foot"] [data-option]')
  const answerOnShow = page.locator('[data-testid="needs-you-foot"] [data-option]:not([disabled])').first()
  await expect(answerOnShow, 'the request draws its answers while it is held').toBeVisible()
  // The form is asserted and its figures printed before the trigger, so that the press begins inside the settle
  // time: between the answers' first frame and the pointer's press stand three calls (the press's reading of the
  // answer, the pointer's move and its going down). The sheet is asserted to be in that form again after the press.
  await noteForm(page, 'fits')
  await endTheHeldRequest(page, 'attention.pending_approval')
  await expect(page.getByTestId('needs-you-ended')).toBeVisible({ timeout: READ_BOUND })
  await expect(answers, 'the ended view draws no answer').toHaveCount(0)
  // The clock that the answers' going started has run out before the request comes back, so a refusal after the
  // return can come only from the return.
  await expect(page.getByTestId('needs-you-sheet'), "the answers' time has run out in the ended view").toHaveAttribute(
    'data-settled',
    'true'
  )
  await bringBackTheHeldRequest(page)
  await readNow(page)
  // The press comes in the first frame in which an answer stands, with a real pointer held for a tap's length.
  await pressBy(page, answerOnShow)
  await expect(page.getByTestId('needs-you-refused'), 'the press inside the time says why nothing was sent').toContainText(
    /the sheet had just moved/
  )
  expect(await formOf(page), "the sheet was in the form 'fits' when the press came").toBe('fits')
  expect(await answersGiven(page), 'a press inside the time answered nothing').toHaveLength(0)
  await expect(page.getByTestId('needs-you-sheet')).toHaveAttribute('data-settled', 'true')
  await pressIn(page, answerOnShow, 'fits')
  await expect.poll(async () => (await answersGiven(page)).length, { message: 'a press after the time answers, once' }).toBe(1)
})

/**
 * What the asker adds to the head: the head as it stands, once it names the asker, against a copy of it at the
 * same width that names only the computer.
 */
const headGrowth = (page: Page) =>
  page.evaluate(() => {
    const sheet = document.querySelector<HTMLElement>('.sheet')
    const header = sheet?.querySelector<HTMLElement>(':scope > .dialog-header')
    const words = header?.querySelector<HTMLElement>('p.muted')
    if (!sheet || !header || !words) throw new Error('the head is not drawn')
    const copy = header.cloneNode(true) as HTMLElement
    const own = copy.querySelector<HTMLElement>('p.muted')
    if (own === null) throw new Error('the copy of the head has no words')
    own.textContent = (words.textContent ?? '').split(' · ').slice(-1)[0] ?? ''
    copy.setAttribute('inert', '')
    copy.style.cssText = `position:absolute;visibility:hidden;top:0;left:0;box-sizing:border-box;width:${String(header.getBoundingClientRect().width)}px`
    sheet.append(copy)
    const without = copy.offsetHeight
    copy.remove()
    return header.offsetHeight - without
  })

// The widest of these at which the asker's words make the head one line longer than the computer's name alone does.
const WIDTHS_FOR_THE_HEAD = [390, 360, 340, 320, 300]

// A question's asker joins the head after the request is drawn, and the head can grow by a line. The room is set so
// that the first line has half of that line too little above the block with the asker, and enough without it: the
// form must be decided again when the head grows, or the first line would lie under the block as the sheet opens.
test('a question whose asker adds a line to the head opens with its first line whole above the block', async ({
  page
}) => {
  test.setTimeout(180_000)
  await withSystemTextScale(page, LARGEST)
  let width = 0
  let growth = 0
  for (const each of WIDTHS_FOR_THE_HEAD) {
    await openSheet(page, { width: each, height: 844 }, 'attention.pending_input')
    await expect(page.locator('.sheet > .dialog-header p.muted'), 'the head names the asker').toContainText('claude', {
      timeout: READ_BOUND
    })
    width = each
    growth = await headGrowth(page)
    if (growth > 0) break
  }
  const height = Math.round(844 - ((await spareOf(page)) + growth / 2) / 0.88)
  await openSheet(page, { width, height }, 'attention.pending_input')
  const spare = await spareOf(page)
  const at = await firstLineAtStart(page)
  expect(growth, `the asker adds a line to the head, at ${String(width)} wide`).toBeGreaterThan(0)
  expect(spare, `the first line has less than a line's growth too little above the block, at ${String(height)} high`).toBeLessThan(0)
  expect(spare, 'and more than the head grew by, without the asker').toBeGreaterThan(-growth)
  expect(at.found, `a finger at the first line finds the request's words ${at.numbers}`).toBe(true)
  expect(at.whole, `the first line lies whole in the room that a person sees ${at.numbers}`).toBe(true)
  expect(at.fit, `the form is decided again when the head grows ${at.numbers}`).toBe('scrolls')
})

// Each of these decides the form again, and the form it gives is the one the new size, room or keyboard gives.
// The form is read at once and again where the new layout has stood: the new form is the claim, so it is asked for
// with a bound (the sheet takes a frame or two to draw the new size).
test('a change of the text size decides the form again: an approval among several in fits at 100% scrolls at the largest text', async ({
  page
}) => {
  await openSheetOfSeveral(page, { width: 390, height: 844 }, 'attention.pending_approval')
  const opened = await lookOfBlock(page)
  await page.evaluate((ratio) => {
    document.documentElement.style.setProperty('--text-scale', String(ratio))
  }, LARGEST)
  expect(opened.form, "the sheet opens in 'fits' at the default text").toBe('fits')
  await expect(theSheet(page), 'the form is decided again at the largest text').toHaveAttribute('data-fit', 'scrolls', {
    timeout: READ_BOUND
  })
})

test('a turn of the phone decides the form again: a question among several in fits at 390 by 844 scrolls at 667 by 375', async ({
  page
}) => {
  await openSheetOfSeveral(page, { width: 390, height: 844 }, 'attention.pending_input')
  const opened = await lookOfBlock(page)
  await page.setViewportSize({ width: 667, height: 375 })
  expect(opened.form, "the sheet opens in 'fits' upright").toBe('fits')
  await expect(theSheet(page), 'the form is decided again on its side').toHaveAttribute('data-fit', 'scrolls', {
    timeout: READ_BOUND
  })
})

test('a keyboard decides the form again: a question in fits at the largest text scrolls with 400 px of keyboard', async ({
  page
}) => {
  await withSystemTextScale(page, LARGEST)
  await openSheet(page, { width: 390, height: 844 }, 'attention.pending_input')
  const opened = await lookOfBlock(page)
  // The keyboard's measure is set as the question's other keyboard cases set it: the stand-in keyboard of the
  // phone cases stands only while a text field has the focus, and no field of this sheet has it here.
  await page.evaluate(() => {
    document.documentElement.style.setProperty('--keyboard', '400px')
  })
  await expect(theSheet(page), 'the sheet knows the keyboard is up').toHaveAttribute('data-keyboard', 'up')
  expect(opened.form, "the sheet opens in 'fits' with no keyboard").toBe('fits')
  await expect(theSheet(page), 'the form is decided again with the keyboard up').toHaveAttribute('data-fit', 'scrolls', {
    timeout: READ_BOUND
  })
})
