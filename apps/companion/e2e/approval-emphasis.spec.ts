/**
 * The phone's approval sheet where the reviewed table names the request, measured in a page: the one
 * strong answer and the refusal are the pair, equal in size, side by side where both fit and one
 * under the other where they do not, the block's last part; every other answer stands above them in the
 * block, under the sentence about what an answer allows, and the way to the session goes by with the
 * request. The sheet is one scroll. At each size below, at open and with the sheet's scroll at its start,
 * middle and end, both answers of the pair are whole in the room that a person sees wherever the block
 * fits and where the scroll has reached the end, a finger finds each where it is drawn, the refusal is
 * never below or after the allowing answer, the sentence is the block's first part above every answer in
 * view, and the way to the session lies clear of every answer. Every answer of the block is at most the
 * pair's size. Where the block does not fit the allowing answer has no strong look. A request the table
 * does not name keeps every answer alike. Each case keeps a picture, in light and dark.
 */

import { readFileSync } from 'node:fs'

import { expect, test, type Page } from '@playwright/test'

import { PRESENTATION_DEADLINE } from './bounds'
import { screenshotPath } from './evidence'
import { defineSeenRoom, type SeenRoom } from './seen-room'

const SESSION_MAIN = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

/** The largest accessibility size's body text, 53 points, against 17 at the default setting. */
const LARGEST = 53 / 17

/** The smallest side of a control that a finger is given, in points. */
const TOUCH = 44

/**
 * How far below the screen's end the block may stand with the sheet scrolled to its end: one pixel. A
 * scroller's position is a whole number of pixels, so the end of a block of a fractional height can stand up
 * to one pixel past the end that the scroll reaches. It is the pixel that the other bounds of these cases use.
 */
const WHOLE_PIXEL = 1

/** The screens and the system's text sizes that the pair is held at. */
const SIZES = [
  { name: '320 by 568 at the largest text', slug: '320x568-largest', width: 320, height: 568, scale: LARGEST },
  { name: '320 by 720 at the largest text', slug: '320x720-largest', width: 320, height: 720, scale: LARGEST },
  { name: '390 by 844 at the default size', slug: '390x844', width: 390, height: 844, scale: 1 },
  { name: '390 by 844 at 150 per cent', slug: '390x844-150', width: 390, height: 844, scale: 1.5 }
] as const

interface Entry {
  readonly digest: string
  readonly name: string
  readonly version: string
  readonly methods: Readonly<Record<string, unknown>>
}

/** The table's own entry for the bundled Codex package, so that an upgrade moves one file. */
const CODEX = ((): Entry => {
  const text = readFileSync(new URL('../src/mobile/approval-emphasis/answers.json', import.meta.url), 'utf8')
  const found = (JSON.parse(text) as { readonly packages: readonly Entry[] }).packages.find(
    (each) => each.name === 'codex' && each.version === '0.4.0'
  )
  if (found === undefined) throw new Error('the table has no entry for codex 0.4.0')
  return found
})()
const METHOD = Object.keys(CODEX.methods)[0] ?? ''

/** The answers the Codex package offers, in the order it offers them. */
const OFFERED = [
  { option_id: 'accept', label: 'Allow once' },
  { option_id: 'accept-for-session', label: 'Allow for this session' },
  { option_id: 'decline', label: 'Decline' },
  { option_id: 'decline-and-stop', label: 'Decline and stop' }
]
const PAIR_IDS = ['accept-for-session', 'decline-and-stop', 'decline', 'accept']
const PAIR_MARKS = ['quiet', 'quiet', 'refuse', 'strong']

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
 * Opens the phone's inbox and the sheet of the approval. With `asked`, the host's own record of the
 * request first says it is the table's package at its method with its four answers.
 */
async function openSheet(page: Page, asked: boolean): Promise<void> {
  await page.goto('/harness.html?surface=ios&tab=attention')
  const card = page.locator('[data-attention^="attention.pending_approval"]').first()
  await expect(card).toBeVisible()
  if (asked) {
    await page.evaluate(
      ({ session, digest, method, decisions }) => {
        const host = window.krTestHost
        const first = host?.records
          .agentOf(session)
          .resources.find((each) => each.kind === 'approval' && each.state === 'pending')
        if (host === undefined || first === undefined) throw new Error('the session holds no approval')
        // What comes back is the host's own record of the request: it is changed in place.
        const record = host.records.inspect({
          subject: { session_id: session, application_instance_id: first.application_instance_id },
          resource_id: first.resource_id
        })
        record.decoding.package_digest = digest
        record.decoding.method = method
        record.decoding.projection.decisions = decisions.map((each) => ({ ...each }))
      },
      { session: SESSION_MAIN, digest: CODEX.digest, method: METHOD, decisions: OFFERED }
    )
  }
  await card.click()
  // The sheet arrives on a spring, and nothing is measured until it is at rest.
  await expect(page.getByTestId('sheet')).toHaveAttribute('data-presentation', 'here', {
    timeout: PRESENTATION_DEADLINE
  })
  await expect(page.locator('[data-testid="needs-you-foot"] [data-option]').first()).toBeEnabled()
  await defineSeenRoom(page)
}

/** Scrolls the sheet's one scroll to its start, its middle or its end, as a finger does. */
const scrollSheet = (page: Page, where: 'start' | 'middle' | 'end') =>
  page.evaluate((to) => {
    const sheet = document.querySelector<HTMLElement>('.sheet')
    if (sheet === null) throw new Error('the sheet is not drawn')
    const most = sheet.scrollHeight - sheet.clientHeight
    sheet.scrollTop = to === 'start' ? 0 : to === 'middle' ? Math.round(most / 2) : most
  }, where)

/**
 * Where the sheet, the screen, the body, the block that commits, the way to the session and each answer of
 * the block stand, whether each lies whole in the room that a person sees, what a finger finds at each
 * answer's centre and just inside its lower edge, and the size of its type.
 */
const measure = (page: Page) =>
  page.evaluate(() => {
    const { seen } = window as unknown as { seen: SeenRoom }
    const need = (selector: string): HTMLElement => {
      const found = document.querySelector<HTMLElement>(selector)
      if (found === null) throw new Error(`the page draws no ${selector}`)
      return found
    }
    const box = (element: Element) => {
      const { left, top, right, bottom, width, height } = element.getBoundingClientRect()
      return { left, top, right, bottom, width, height }
    }
    const foot = need('[data-testid="needs-you-foot"]')
    const open = need('.nu-open')
    const body = need('.sheet > .dialog-body')
    const footer = foot.parentElement
    if (footer === null) throw new Error('the foot has no footer')
    const answerOf = (element: HTMLElement) => {
      const where = box(element)
      const x = (where.left + where.right) / 2
      return {
        id: element.getAttribute('data-option') ?? '',
        mark: element.getAttribute('data-emphasis') ?? '',
        size: Number.parseFloat(getComputedStyle(element).fontSize),
        ...where,
        stands: element.closest('.nu-foot-pair') === null ? 'rows' : 'pair',
        inView: seen.whole(element),
        // A finger at the centre of the answer, and just inside its lower edge, finds the answer.
        atCentre: document.elementFromPoint(x, (where.top + where.bottom) / 2)?.closest('[data-option]') === element,
        atEdge: document.elementFromPoint(x, where.bottom - 2)?.closest('[data-option]') === element
      }
    }
    const openBox = box(open)
    const bodyBox = box(body)
    // Just above where the block's sticking edge begins, a finger finds the request's body, not the block
    // (where the body has gone by above the room there is no such place, and the claim holds of nothing).
    const room = seen.room(open)
    const above = Math.min(bodyBox.bottom, room.bottom) - 3
    const lastLine = document.elementFromPoint((bodyBox.left + bodyBox.right) / 2, above)
    // The sentence about what an answer allows: where it stands, and what a finger at its centre finds.
    const sentenceElement = document.querySelector<HTMLElement>('[data-testid="approval-authority"]')
    const sentenceBox = sentenceElement === null ? null : box(sentenceElement)
    // The last part of the block that a person can see or press: the line of a refused press where one
    // stands, else the last answer of the block.
    const lineElement = document.querySelector<HTMLElement>('[data-testid="needs-you-refused"]')
    const lastElement = lineElement ?? Array.from(foot.querySelectorAll<HTMLElement>('[data-option]')).at(-1) ?? null
    return {
      last: lastElement === null ? null : { ...box(lastElement), inView: seen.whole(lastElement) },
      screen: { width: window.innerWidth, height: window.innerHeight },
      root: Number.parseFloat(getComputedStyle(document.documentElement).fontSize),
      sheet: box(need('.sheet')),
      header: box(need('.sheet > .dialog-header')),
      pairPart: box(need('.nu-foot-pair')),
      foot: box(foot),
      footer: box(footer),
      // 'fits': the block sticks at the sheet's lower edge and is in view wherever the scroll stands;
      // 'scrolls': it is the last part of the sheet's one scroll.
      fit: need('[data-testid="needs-you-sheet"]').getAttribute('data-fit') ?? '',
      body: { ...bodyBox, lastLineIsTheBody: above <= room.top || (lastLine !== null && body.contains(lastLine)) },
      open: {
        ...openBox,
        inView: seen.whole(open),
        atCentre: seen.found(open)
      },
      look: foot.querySelector('.approval-decisions')?.getAttribute('data-look') ?? null,
      sentence:
        sentenceElement === null || sentenceBox === null
          ? null
          : {
              ...sentenceBox,
              inLead: sentenceElement.closest('.nu-foot-lead') !== null,
              inView: seen.whole(sentenceElement),
              found: seen.found(sentenceElement)
            },
      answers: Array.from(foot.querySelectorAll<HTMLElement>('[data-option]')).map(answerOf)
    }
  })

type Measured = Awaited<ReturnType<typeof measure>>

/**
 * The refusal and the allowing answer (called `strong` for the look it has where the block fits), from a
 * measure of a request that the table names: the pair's two answers by their place, whatever look each has.
 */
function pairOf(shown: Measured) {
  const pair = shown.answers.filter((each) => each.stands === 'pair')
  const refuse = pair.at(0)
  const strong = pair.at(1)
  if (pair.length !== 2 || refuse === undefined || strong === undefined) throw new Error('the foot draws no pair')
  return { refuse, strong }
}

/**
 * What holds of a request that the table names wherever the sheet's scroll stands: the pair is whole in
 * the room that a person sees and found by a finger wherever the block fits, and, with `reached` (the
 * sheet scrolled to where the block ends), wherever it does not; the refusal never below or after the
 * allowing answer, the two equal, no answer of the block larger than the pair, the sentence the block's
 * first part and above every answer in view, the way to the session clear of every answer, and a finger
 * above the block finding the body and not the block. The marks follow the measure: the strong look only
 * where the block fits.
 */
function expectThePair(shown: Measured, when: string, reached: boolean): void {
  const { refuse, strong } = pairOf(shown)
  // The rectangles that stand, in every message: top and bottom of each part, and the screen's height.
  const span = (box: { readonly top: number; readonly bottom: number }) => [Math.round(box.top), Math.round(box.bottom)]
  const numbers = JSON.stringify({
    fit: shown.fit,
    screen: shown.screen.height,
    sheet: span(shown.sheet),
    header: span(shown.header),
    body: span(shown.body),
    foot: span(shown.foot),
    pairPart: span(shown.pairPart),
    refuse: span(refuse),
    strong: span(strong)
  })
  const say = (what: string) => `${when}: ${what} ${numbers}`
  expect(shown.answers.map((each) => each.id), say('the others above, in the data order, then the pair')).toEqual(PAIR_IDS)
  // Where the block does not fit the room the allowing answer loses the strong look and the refusal and it
  // take one default look; the quiet answers stay quiet.
  expect(
    shown.answers.map((each) => each.mark),
    say(shown.fit === 'fits' ? 'the pair has its marks where the block fits' : 'the pair has the one default look where it does not')
  ).toEqual(shown.fit === 'fits' ? PAIR_MARKS : ['quiet', 'quiet', 'neutral', 'neutral'])
  expect(shown.answers.map((each) => each.stands), say("the pair is the block's last part")).toEqual([
    'rows',
    'rows',
    'pair',
    'pair'
  ])
  const floor = Math.min(shown.sheet.bottom, shown.screen.height)
  for (const each of [refuse, strong]) {
    // Wherever the block fits it is in view, whatever the scroll; where it does not, the scroll that
    // reaches the end of the sheet brings the pair into view.
    if (shown.fit === 'fits' || reached) {
      expect(each.inView, say(`${each.id} is whole in the room that a person sees`)).toBe(true)
      expect(each.top, say(`${each.id} starts inside the sheet and the screen`)).toBeGreaterThanOrEqual(
        Math.max(shown.sheet.top, 0) - 0.5
      )
      expect(each.bottom, say(`${each.id} ends inside the sheet and the screen`)).toBeLessThanOrEqual(floor + 0.5)
      expect(each.left, say(`${each.id} starts inside the screen`)).toBeGreaterThanOrEqual(-0.5)
      expect(each.right, say(`${each.id} ends inside the screen`)).toBeLessThanOrEqual(shown.screen.width + 0.5)
    }
    if (each.inView) {
      expect(each.atCentre, say(`a finger at the centre of ${each.id} finds it`)).toBe(true)
      expect(each.atEdge, say(`a finger just inside the lower edge of ${each.id} finds it`)).toBe(true)
    }
    expect(each.width, say('a finger fits across it')).toBeGreaterThanOrEqual(TOUCH)
    expect(each.height, say('a finger fits down it')).toBeGreaterThanOrEqual(TOUCH)
  }
  expect(Math.abs(refuse.width - strong.width), say('the pair is equal in width')).toBeLessThanOrEqual(1)
  expect(Math.abs(refuse.height - strong.height), say('the pair is equal in height')).toBeLessThanOrEqual(1)
  const side = Math.abs(refuse.top - strong.top) <= 1
  if (side) {
    expect(refuse.left, say('side by side, the refusal first and the allowing answer at the thumb')).toBeLessThan(strong.left)
  } else {
    expect(strong.top, say('stacked, the refusal is above')).toBeGreaterThan(refuse.bottom - 0.5)
  }
  expect(strong.size, say('the two labels of the pair have one size')).toBe(refuse.size)
  for (const each of shown.answers) {
    expect(each.size, say(`${each.id} is no larger than the pair`)).toBeLessThanOrEqual(strong.size + 0.01)
  }
  // The allowing answer is the last of the answers as they stand in the document (the id check above)
  // and the lowest of those in view.
  for (const each of shown.answers.filter((one) => one.inView)) {
    expect(strong.bottom, say('the allowing answer is the last of the answers in view')).toBeGreaterThanOrEqual(
      each.bottom - 0.5
    )
  }

  // The answers of the rows that are in view are found by a finger as well.
  for (const each of shown.answers.filter((one) => one.stands === 'rows' && one.inView)) {
    expect(each.atCentre, say(`a finger at the centre of ${each.id} finds it`)).toBe(true)
    expect(each.atEdge, say(`a finger just inside the lower edge of ${each.id} finds it`)).toBe(true)
  }

  // The way to the session goes by with the request: where it is in view it is clear of every answer and a
  // finger at its centre finds it.
  if (shown.open.inView) {
    const first = Math.min(...shown.answers.map((each) => each.top))
    expect(shown.open.bottom, say('the way to the session is clear of every answer')).toBeLessThanOrEqual(first + 0.5)
    expect(shown.open.atCentre, say('a finger at the centre of the way to the session finds it')).toBe(true)
  }

  // A finger just above where the block sticks finds the request's body, and the sheet is on the screen.
  expect(shown.body.lastLineIsTheBody, say("a finger at the body's last visible line finds the body")).toBe(true)
  expect(shown.sheet.top, say('the sheet starts inside the screen')).toBeGreaterThanOrEqual(-0.5)
  if (reached) {
    expect(shown.foot.bottom, say('the block ends inside the screen')).toBeLessThanOrEqual(shown.screen.height + WHOLE_PIXEL)
    // The wider bound hides no cut control: what a person can see or press last in the block is whole.
    if (shown.last === null) throw new Error('the foot draws no last part')
    expect(shown.last.inView, say('the last part of the block that a person can see or press is whole inside the screen')).toBe(true)
  }

  // The sentence about what an answer allows is the first part of the block, above every answer of it. It is
  // in view, whole and found by a finger, wherever the block fits and where the scroll has reached the pair.
  const { sentence } = shown
  if (sentence === null) throw new Error('the foot draws no sentence')
  expect(sentence.inLead, say("the sentence is the block's first part")).toBe(true)
  for (const each of shown.answers.filter((one) => one.inView)) {
    expect(sentence.top, say(`the sentence begins above ${each.id}, which is in view`)).toBeLessThanOrEqual(each.top + 0.5)
  }
  if (shown.fit === 'fits' || reached) {
    expect(sentence.inView, say('the sentence is whole in the room that a person sees')).toBe(true)
    expect(sentence.found, say('a finger at the centre of the sentence finds it')).toBe(true)
  }
}

/**
 * Holds `check` at open, then with the sheet's one scroll at its start, its middle and its end, and then
 * where the scroll has reached the pair (the end, where the block's last part stands in view).
 */
async function atEachPlace(
  page: Page,
  check: (shown: Measured, when: string, reached: boolean) => void
): Promise<void> {
  check(await measure(page), 'at open', false)
  for (const where of ['start', 'middle', 'end'] as const) {
    await scrollSheet(page, where)
    check(await measure(page), `with the sheet at its ${where}`, where === 'end')
  }
}

for (const scheme of ['light', 'dark'] as const) {
  for (const size of SIZES) {
    test(`the sheet of an approval that the table names keeps the pair whole at ${size.name}, ${scheme}`, async ({
      page
    }, info) => {
      await page.emulateMedia({ colorScheme: scheme })
      await withSystemTextScale(page, size.scale)
      await page.setViewportSize({ width: size.width, height: size.height })
      await openSheet(page, true)
      await expect(page.locator('.approval-decisions')).toHaveAttribute('data-look', 'pair')
      await page.screenshot({ path: screenshotPath(`approval-pair-${size.slug}-${scheme}-${info.project.name}`) })
      await atEachPlace(page, expectThePair)
      // The sheet at its end: the pair stands in view, with the sentence above it.
      await page.screenshot({ path: screenshotPath(`approval-pair-${size.slug}-end-${scheme}-${info.project.name}`) })
      // Every answer of the block comes whole into view by the sheet's scroll, with nothing over it. The
      // sentence sticks at the top edge of what is seen and covers what goes by under it, so where the block
      // is taller than the room the answer at its head is reached by a scroll up, not at the sheet's end.
      for (const id of PAIR_IDS) {
        await page.evaluate((option) => {
          const { seen } = window as unknown as { seen: SeenRoom }
          const answer = document.querySelector(`[data-option="${option}"]`)
          if (answer === null) throw new Error(`the page draws no ${option}`)
          seen.reach(answer)
        }, id)
        const reached = (await measure(page)).answers.find((each) => each.id === id)
        expect(reached?.inView, `with the scroll made to it, ${id} is whole in the room that a person sees`).toBe(true)
        expect(reached?.atCentre, `with the scroll made to it, a finger at the centre of ${id} finds it`).toBe(true)
      }
    })
  }

  test(`the sheet of an approval that the table names draws the pair beside the refusal at 390 by 844, ${scheme}`, async ({
    page
  }) => {
    await page.emulateMedia({ colorScheme: scheme })
    await page.setViewportSize({ width: 390, height: 844 })
    await openSheet(page, true)
    const shown = await measure(page)
    const { refuse, strong } = pairOf(shown)
    expect(Math.abs(refuse.top - strong.top), 'both labels fit here, so the pair stands side by side').toBeLessThanOrEqual(1)

    // The others stand above, each at the width of the whole row, and the gaps are the look's own.
    const [first, second] = shown.answers
    if (first === undefined || second === undefined) throw new Error('the foot draws no other answers')
    const row = strong.right - refuse.left
    expect(Math.abs(first.width - row), "the other answers are as wide as the pair's row").toBeLessThanOrEqual(2)
    expect(Math.abs(second.width - row)).toBeLessThanOrEqual(2)

    // The block fits this room, so every answer is in view with no scroll of the sheet.
    expect(shown.fit, 'the block fits the room').toBe('fits')
    for (const each of shown.answers) {
      expect(each.inView, `${each.id} is whole in the room that a person sees`).toBe(true)
      expect(each.top, 'the answer starts inside the foot').toBeGreaterThanOrEqual(shown.foot.top - 0.5)
      expect(each.bottom, 'the answer ends inside the foot').toBeLessThanOrEqual(shown.foot.bottom + 0.5)
    }
  })

  for (const size of [SIZES[0], SIZES[2]]) {
    test(`the sheet of an approval that the table does not name keeps every answer alike at ${size.name}, ${scheme}`, async ({
      page
    }, info) => {
      await page.emulateMedia({ colorScheme: scheme })
      await withSystemTextScale(page, size.scale)
      await page.setViewportSize({ width: size.width, height: size.height })
      await openSheet(page, false)
      const shown = await measure(page)
      expect(shown.look).toBe('neutral')
      expect(shown.answers.map((each) => each.mark)).toEqual(shown.answers.map(() => 'neutral'))
      expect(shown.answers.length, 'the answers stand in the foot').toBeGreaterThan(1)
      expect(shown.answers.map((each) => each.stands), 'no pair stands apart').toEqual(shown.answers.map(() => 'rows'))
      const widths = shown.answers.map((each) => Math.round(each.width))
      expect(new Set(widths).size, 'every answer is as wide as the others').toBe(1)
      // No answer of the foot is larger than the pair's cap: one and a half times the base size.
      const cap = 1.0625 * Math.min(shown.root, 24)
      for (const each of shown.answers) {
        expect(each.size, `${each.id} is no larger than the pair would be`).toBeLessThanOrEqual(cap + 0.01)
      }
      await page.screenshot({ path: screenshotPath(`approval-alike-${size.slug}-${scheme}-${info.project.name}`) })
    })
  }
}
