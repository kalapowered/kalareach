/**
 * The phone's approval sheet where the reviewed table names the request, measured in a page: the one
 * strong answer and the refusal are the pair, equal in size, side by side where both fit and one
 * under the other where they do not, standing under the foot's rows and never scrolling with them;
 * every other answer and the way to the session stand in the rows above. At each size below, at open
 * and with the rows at their start, middle and end, both answers of the pair are whole inside the
 * sheet and the screen, a finger finds each where it is drawn, the refusal is never below or after the
 * allowing answer, the sentence about what an answer allows stands directly above the pair, and the way
 * to the session lies clear of every answer. Every answer of the foot is
 * at most the pair's size. A request the table does not name keeps every answer alike. Each case
 * keeps a picture, in light and dark.
 */

import { readFileSync } from 'node:fs'

import { expect, test, type Page } from '@playwright/test'

import { PRESENTATION_DEADLINE } from './bounds'
import { screenshotPath } from './evidence'

const SESSION_MAIN = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

/** The largest accessibility size's body text, 53 points, against 17 at the default setting. */
const LARGEST = 53 / 17

/** The smallest side of a control that a finger is given, in points. */
const TOUCH = 44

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
}

/**
 * Where the sheet, the screen, the body, the foot's rows, the way to the session and each answer of
 * the foot stand, what a finger finds at each answer's centre and just inside its lower edge, and the
 * size of its type.
 */
const measure = (page: Page) =>
  page.evaluate(() => {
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
    const rows = need('[data-testid="needs-you-foot-rows"]')
    const open = need('.nu-open')
    const body = need('.sheet > .dialog-body')
    const footer = foot.parentElement
    if (footer === null) throw new Error('the foot has no footer')
    const rowsBox = box(rows)
    const sheetForm = document.querySelector('[data-testid="needs-you-sheet"]')?.getAttribute('data-form') ?? 'ordinary'
    // What of the rows is in view: their own box where they scroll, the foot's where the foot is the one scroller.
    const viewBox = sheetForm === 'short' ? box(foot) : rowsBox
    const inRows = (where: { readonly top: number; readonly bottom: number }): boolean =>
      where.top >= viewBox.top - 0.5 && where.bottom <= viewBox.bottom + 0.5
    const answerOf = (element: HTMLElement) => {
      const where = box(element)
      const x = (where.left + where.right) / 2
      return {
        id: element.getAttribute('data-option') ?? '',
        mark: element.getAttribute('data-emphasis') ?? '',
        size: Number.parseFloat(getComputedStyle(element).fontSize),
        ...where,
        stands: element.closest('.nu-foot-pair') === null ? 'rows' : 'pair',
        // A finger at the centre of the answer, and just inside its lower edge, finds the answer.
        atCentre: document.elementFromPoint(x, (where.top + where.bottom) / 2)?.closest('[data-option]') === element,
        atEdge: document.elementFromPoint(x, where.bottom - 2)?.closest('[data-option]') === element
      }
    }
    const openBox = box(open)
    const bodyBox = box(body)
    const footerBox = box(footer)
    const lastLine = document.elementFromPoint((bodyBox.left + bodyBox.right) / 2, Math.min(bodyBox.bottom, footerBox.top) - 3)
    // The sentence about what an answer allows: where it stands, and what a finger at its centre finds.
    const sentenceElement = document.querySelector<HTMLElement>('[data-testid="approval-authority"]')
    const sentenceBox = sentenceElement === null ? null : box(sentenceElement)
    const sentenceHit =
      sentenceElement === null || sentenceBox === null
        ? null
        : document.elementFromPoint((sentenceBox.left + sentenceBox.right) / 2, (sentenceBox.top + sentenceBox.bottom) / 2)
    return {
      screen: { width: window.innerWidth, height: window.innerHeight },
      root: Number.parseFloat(getComputedStyle(document.documentElement).fontSize),
      sheet: box(need('.sheet')),
      header: box(need('.sheet > .dialog-header')),
      pairPart: box(need('.nu-foot-pair')),
      foot: box(foot),
      footer: footerBox,
      body: { ...bodyBox, lastLineIsTheBody: lastLine !== null && body.contains(lastLine) },
      rows: {
        ...rowsBox,
        gap: Number.parseFloat(getComputedStyle(rows.firstElementChild ?? rows).rowGap),
        scrollTop: rows.scrollTop,
        room: rows.scrollHeight - rows.clientHeight
      },
      open: {
        ...openBox,
        inRows: inRows(openBox),
        atCentre:
          document.elementFromPoint((openBox.left + openBox.right) / 2, (openBox.top + openBox.bottom) / 2)?.closest('.nu-open') ===
          open
      },
      look: foot.querySelector('.approval-decisions')?.getAttribute('data-look') ?? null,
      form: sheetForm,
      sentence:
        sentenceElement === null || sentenceBox === null
          ? null
          : {
              ...sentenceBox,
              inPair: sentenceElement.parentElement?.classList.contains('nu-foot-pair') === true,
              inRows: sentenceElement.closest('[data-testid="needs-you-foot-rows"]') !== null,
              gap: Number.parseFloat(getComputedStyle(sentenceElement.parentElement ?? sentenceElement).rowGap),
              found: sentenceHit !== null && sentenceElement.contains(sentenceHit)
            },
      answers: Array.from(foot.querySelectorAll<HTMLElement>('[data-option]')).map((each) => ({
        ...answerOf(each),
        inRows: inRows(box(each))
      }))
    }
  })

type Measured = Awaited<ReturnType<typeof measure>>

/** The refusal and the strong answer, from a measure of a request that the table names. */
function pairOf(shown: Measured) {
  const refuse = shown.answers.find((each) => each.mark === 'refuse')
  const strong = shown.answers.find((each) => each.mark === 'strong')
  if (refuse === undefined || strong === undefined) throw new Error('the foot draws no pair')
  return { refuse, strong }
}

/**
 * What holds of a request that the table names wherever the rows stand: both answers of the pair
 * whole inside the sheet and the screen and found by a finger, the refusal never below or after the
 * allowing answer, the two equal, no answer of the foot larger than the pair, the way to the session
 * clear of every answer, and the foot over the sheet's body and not over it.
 */
function expectThePair(shown: Measured, when: string): void {
  const { refuse, strong } = pairOf(shown)
  // The boxes that stand, in every message: top and bottom of each part, and the screen's height.
  const span = (box: { readonly top: number; readonly bottom: number }) => [Math.round(box.top), Math.round(box.bottom)]
  const numbers = JSON.stringify({
    form: shown.form,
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
  expect(shown.answers.map((each) => each.mark)).toEqual(PAIR_MARKS)
  expect(shown.answers.map((each) => each.stands), say('the pair is outside the rows')).toEqual([
    'rows',
    'rows',
    'pair',
    'pair'
  ])
  const floor = Math.min(shown.sheet.bottom, shown.screen.height)
  for (const each of [refuse, strong]) {
    expect(each.top, say(`${each.id} starts inside the sheet and the screen`)).toBeGreaterThanOrEqual(
      Math.max(shown.sheet.top, 0) - 0.5
    )
    expect(each.bottom, say(`${each.id} ends inside the sheet and the screen`)).toBeLessThanOrEqual(floor + 0.5)
    expect(each.left, say(`${each.id} starts inside the screen`)).toBeGreaterThanOrEqual(-0.5)
    expect(each.right, say(`${each.id} ends inside the screen`)).toBeLessThanOrEqual(shown.screen.width + 0.5)
    expect(each.atCentre, say(`a finger at the centre of ${each.id} finds it`)).toBe(true)
    expect(each.atEdge, say(`a finger just inside the lower edge of ${each.id} finds it`)).toBe(true)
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
  // and the lowest of those in view: an answer of the rows that has scrolled out of view lies, as
  // boxes go, below the pair, behind the rows' edge, where nothing shows it.
  for (const each of shown.answers.filter((one) => one.stands === 'pair' || one.inRows)) {
    expect(strong.bottom, say('the allowing answer is the last of the answers in view')).toBeGreaterThanOrEqual(
      each.bottom - 0.5
    )
  }

  // The answers of the rows that are in view are found by a finger as well.
  for (const each of shown.answers.filter((one) => one.stands === 'rows' && one.inRows)) {
    expect(each.atCentre, say(`a finger at the centre of ${each.id} finds it`)).toBe(true)
    expect(each.atEdge, say(`a finger just inside the lower edge of ${each.id} finds it`)).toBe(true)
  }

  // The way to the session is a gap under the last of the rows' answers and clear of the pair.
  const lastRow = shown.answers.filter((each) => each.stands === 'rows').at(-1)
  if (lastRow === undefined) throw new Error('the rows hold no answer')
  expect(shown.open.top, say('the way to the session is a gap under the last answer of the rows')).toBeGreaterThanOrEqual(
    lastRow.bottom + shown.rows.gap - 0.5
  )
  if (shown.open.inRows) {
    expect(shown.open.bottom, say('the way to the session in view is clear of the pair')).toBeLessThanOrEqual(
      Math.min(refuse.top, strong.top) + 0.5
    )
    expect(shown.open.atCentre, say('a finger at the centre of the way to the session finds it')).toBe(true)
  }

  // The foot lies under the body and not over it.
  expect(shown.body.bottom, say('the body ends where the foot begins')).toBeLessThanOrEqual(shown.footer.top + 0.5)
  expect(shown.body.lastLineIsTheBody, say('a finger at the body\'s last visible line finds the body')).toBe(true)
  expect(shown.foot.bottom, say('the foot ends inside the screen')).toBeLessThanOrEqual(shown.screen.height + 0.5)
  expect(shown.sheet.top, say('the sheet starts inside the screen')).toBeGreaterThanOrEqual(-0.5)

  // The sentence about what an answer allows stands in the part with the pair, directly above it, wherever the
  // rows stand. In the ordinary form that part never scrolls, so the sentence is whole inside the sheet and found
  // by a finger; in the short form it is the first line of the foot's own scroll, above the answers all the same.
  const { sentence } = shown
  if (sentence === null) throw new Error('the foot draws no sentence')
  const pairTop = Math.min(refuse.top, strong.top)
  expect(sentence.inPair, say('the sentence stands in the part that holds the pair')).toBe(true)
  expect(sentence.bottom, say('the sentence is above the pair')).toBeLessThanOrEqual(pairTop + 0.5)
  expect(pairTop - sentence.bottom, say("the sentence is directly above the pair, one gap of the part away")).toBeLessThanOrEqual(
    sentence.gap + 1
  )
  if (shown.form === 'ordinary') {
    expect(sentence.inRows, say('the sentence is outside the rows, which scroll')).toBe(false)
    expect(sentence.top, say('the sentence starts inside the sheet and the screen')).toBeGreaterThanOrEqual(
      Math.max(shown.sheet.top, 0) - 0.5
    )
    expect(sentence.bottom, say('the sentence ends inside the sheet and the screen')).toBeLessThanOrEqual(floor + 0.5)
    expect(sentence.found, say('a finger at the centre of the sentence finds it')).toBe(true)
  }
}

/** Holds `check` at open and with the rows scrolled to their start, their middle and their end. */
async function atEachPlace(page: Page, check: (shown: Measured, when: string) => void): Promise<void> {
  // In the short form the foot is the one scroller and the pair is the last of what it holds: it is reached by
  // the foot's scroll to its end, and the checks hold of what the foot shows there.
  const reachPair = () =>
    page.getByTestId('needs-you-foot').evaluate((element) => {
      const short = document.querySelector('[data-testid="needs-you-sheet"]')?.getAttribute('data-form') === 'short'
      if (short) element.scrollTop = element.scrollHeight
    })
  // At open, before any scroll of the foot: where the head, the one line and the part that stays fit the
  // screen, the pair is whole at once; the soft check prints the boxes that stand where it is not.
  const atOpen = await measure(page)
  if (atOpen.form === 'short') expect.soft(() => { check(atOpen, 'at open, before the foot scrolls') }).not.toThrow()
  await reachPair()
  check(await measure(page), 'at open')
  for (const [name, share] of [
    ['start', 0],
    ['middle', 0.5],
    ['end', 1]
  ] as const) {
    await page.getByTestId('needs-you-foot-rows').evaluate((element, at) => {
      element.scrollTop = (element.scrollHeight - element.clientHeight) * at
    }, share)
    await reachPair()
    check(await measure(page), `with the rows at their ${name}`)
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
      // The rows at their end: the last of them and the way to the session are in view.
      await page.screenshot({ path: screenshotPath(`approval-pair-${size.slug}-end-${scheme}-${info.project.name}`) })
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

    // Every answer is in view, with no scroll.
    expect(shown.rows.room, 'the rows have nothing to scroll').toBeLessThanOrEqual(1)
    for (const each of shown.answers) {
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
