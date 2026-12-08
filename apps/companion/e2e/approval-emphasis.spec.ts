/**
 * The phone's approval sheet where the reviewed table names the request, measured in a page: the one
 * strong answer and the refusal are the last row, equal in size, side by side where both fit and one
 * under the other where they do not, and every other answer stands above at full width. At 390 by 844
 * every answer is in view; at 320 by 720 with the largest text both answers of the pair are in view
 * together at the end of the foot. A request the table does not name keeps every answer alike. Each
 * case keeps a picture, in light and dark.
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
  await expect(page.locator('[data-testid="needs-you-foot"] .approval-decisions [data-option]').first()).toBeEnabled()
}

/** Where the foot, the screen and each answer of the foot stand, and what each answer says of itself. */
const measured = (page: Page) =>
  page.evaluate(() => {
    const foot = document.querySelector<HTMLElement>('[data-testid="needs-you-foot"]')
    if (foot === null) throw new Error('the foot is not drawn')
    const box = (element: Element) => {
      const { left, top, right, bottom, width, height } = element.getBoundingClientRect()
      return { left, top, right, bottom, width, height }
    }
    return {
      screen: { width: window.innerWidth, height: window.innerHeight },
      foot: box(foot),
      look: foot.querySelector('.approval-decisions')?.getAttribute('data-look') ?? null,
      answers: Array.from(foot.querySelectorAll<HTMLElement>('.approval-decisions [data-option]')).map((each) => ({
        id: each.getAttribute('data-option') ?? '',
        mark: each.getAttribute('data-emphasis') ?? '',
        ...box(each)
      }))
    }
  })

type Measured = Awaited<ReturnType<typeof measured>>

/** The refusal and the strong answer, from a measure of a request that the table names. */
function pairOf(shown: Measured) {
  const refuse = shown.answers.find((each) => each.mark === 'refuse')
  const strong = shown.answers.find((each) => each.mark === 'strong')
  if (refuse === undefined || strong === undefined) throw new Error('the foot draws no pair')
  return { refuse, strong }
}

/** What holds of the pair wherever it stands: equal in size, never above the others, a finger's size. */
function expectThePair(shown: Measured): void {
  const { refuse, strong } = pairOf(shown)
  expect(shown.answers.map((each) => each.id), 'the others above, in the data order, then the pair').toEqual(PAIR_IDS)
  expect(shown.answers.map((each) => each.mark)).toEqual(PAIR_MARKS)
  expect(Math.abs(refuse.width - strong.width), 'the pair is equal in width').toBeLessThanOrEqual(2)
  expect(Math.abs(refuse.height - strong.height), 'the pair is equal in height').toBeLessThanOrEqual(1)
  for (const each of [refuse, strong]) {
    expect(each.width, 'a finger fits across it').toBeGreaterThanOrEqual(TOUCH)
    expect(each.height, 'a finger fits down it').toBeGreaterThanOrEqual(TOUCH)
  }
  for (const each of shown.answers) {
    expect(strong.bottom, 'the strong answer is the last thing of the answers').toBeGreaterThanOrEqual(each.bottom - 0.5)
  }
  const side = Math.abs(refuse.top - strong.top) <= 1
  if (side) {
    expect(refuse.left, 'side by side, the refusal first and the strong answer at the thumb').toBeLessThan(strong.left)
  } else {
    expect(strong.top, 'where they do not fit, the refusal is above').toBeGreaterThan(refuse.bottom - 0.5)
    expect(refuse.width, 'where they wrap, each takes the foot\'s full width').toBeGreaterThanOrEqual(
      (shown.answers[0]?.width ?? 0) - 2
    )
  }
}

for (const scheme of ['light', 'dark'] as const) {
  test(`the sheet of an approval that the table names draws the pair as the last row at 390 by 844, ${scheme}`, async ({
    page
  }, info) => {
    await page.emulateMedia({ colorScheme: scheme })
    await page.setViewportSize({ width: 390, height: 844 })
    await openSheet(page, true)
    await expect(page.locator('.approval-decisions')).toHaveAttribute('data-look', 'pair')
    const shown = await measured(page)
    expectThePair(shown)
    const { refuse, strong } = pairOf(shown)
    expect(Math.abs(refuse.top - strong.top), 'both labels fit here, so the pair stands side by side').toBeLessThanOrEqual(1)

    // The others stand above, each at the width of the whole row, and the gaps are the look's own.
    const [first, second] = shown.answers
    if (first === undefined || second === undefined) throw new Error('the foot draws no other answers')
    const row = strong.right - refuse.left
    expect(Math.abs(first.width - row), 'the other answers are as wide as the pair\'s row').toBeLessThanOrEqual(2)
    expect(Math.abs(second.width - row)).toBeLessThanOrEqual(2)
    const between = Math.abs(strong.left - refuse.right - (second.top - first.bottom))
    expect(between, 'the gap inside the pair is the gap between the rows').toBeLessThanOrEqual(1)

    // Every answer is in view in the foot, with no scroll.
    for (const each of shown.answers) {
      expect(each.top, 'the answer starts inside the foot').toBeGreaterThanOrEqual(shown.foot.top - 0.5)
      expect(each.bottom, 'the answer ends inside the foot').toBeLessThanOrEqual(shown.foot.bottom + 0.5)
    }
    expect(shown.foot.bottom, 'the foot ends inside the screen').toBeLessThanOrEqual(shown.screen.height + 0.5)
    await page.screenshot({ path: screenshotPath(`approval-pair-${scheme}-${info.project.name}`) })
  })

  test(`the sheet of an approval that the table names keeps both answers of the pair in view at 320 by 720 with the largest text, ${scheme}`, async ({
    page
  }, info) => {
    await page.emulateMedia({ colorScheme: scheme })
    await withSystemTextScale(page, LARGEST)
    await page.setViewportSize({ width: 320, height: 720 })
    await openSheet(page, true)
    await expect(page.locator('.approval-decisions')).toHaveAttribute('data-look', 'pair')
    await page.locator('[data-testid="needs-you-foot"]').evaluate((element) => {
      element.scrollTop = element.scrollHeight
    })
    const shown = await measured(page)
    expectThePair(shown)
    expect(shown.foot.bottom, 'the foot ends inside the screen').toBeLessThanOrEqual(shown.screen.height + 0.5)
    const { refuse, strong } = pairOf(shown)
    for (const each of [refuse, strong]) {
      expect(each.top, 'the answer starts in view in the foot').toBeGreaterThanOrEqual(shown.foot.top - 0.5)
      expect(each.bottom, 'the answer ends in view in the foot').toBeLessThanOrEqual(shown.foot.bottom + 0.5)
      expect(each.left, 'the answer starts inside the screen').toBeGreaterThanOrEqual(0)
      expect(each.right, 'the answer ends inside the screen').toBeLessThanOrEqual(shown.screen.width + 0.5)
    }

    // The two labels of the pair share one size, and it is not smaller than the safety sentence's.
    const sizes = await page.evaluate(() => {
      const size = (selector: string): number => {
        const element = document.querySelector(`[data-testid="needs-you-foot"] ${selector}`)
        return element === null ? Number.NaN : Number.parseFloat(getComputedStyle(element).fontSize)
      }
      return {
        refuse: size('[data-emphasis="refuse"]'),
        strong: size('[data-emphasis="strong"]'),
        sentence: size('[data-testid="approval-authority"]')
      }
    })
    expect(sizes.refuse, 'the two labels have one size').toBe(sizes.strong)
    expect(sizes.strong, 'the labels are not smaller than the safety sentence').toBeGreaterThanOrEqual(sizes.sentence)
    await page.screenshot({ path: screenshotPath(`approval-pair-largest-${scheme}-${info.project.name}`) })
  })

  test(`the sheet of an approval that the table does not name keeps every answer alike, ${scheme}`, async ({
    page
  }, info) => {
    await page.emulateMedia({ colorScheme: scheme })
    await page.setViewportSize({ width: 390, height: 844 })
    await openSheet(page, false)
    const shown = await measured(page)
    expect(shown.look).toBe('neutral')
    expect(shown.answers.map((each) => each.mark)).toEqual(shown.answers.map(() => 'neutral'))
    expect(shown.answers.length, 'the answers stand in the foot').toBeGreaterThan(1)
    const widths = shown.answers.map((each) => Math.round(each.width))
    expect(new Set(widths).size, 'every answer is as wide as the others').toBe(1)
    await page.screenshot({ path: screenshotPath(`approval-alike-${scheme}-${info.project.name}`) })
  })
}
