/**
 * The status dot beside a line of words.
 *
 * A small coloured dot stands before the words that say a state, in three places: the desktop's top
 * bar, the phone's connection line and a paired host's row. It is one thing and it sits one way in
 * all three. It is a circle of `max(6px, 0.46em)`, centred on the middle of the lowercase letters of
 * the first line of its words and `0.5em` from the first letter, the em being its own line's font
 * size, whether the words are on one line or wrap and at every text size. The desktop's footer says
 * no state, so it has no dot.
 *
 * The measure does not read the style under test. The level of the lowercase letters comes from the
 * baseline of the first line (the bottom of a probe with no size that stands in it) and the height
 * of the glyph `x` in the line's own font, never from a CSS unit.
 */

import { expect, test, type Locator, type Page } from '@playwright/test'

import { brokenWords, overrunning } from './layout'

/** The largest accessibility size's body text, 53 points, against 17 at the default setting. */
const LARGEST = 53 / 17

const SIZES = [
  ['the ordinary text size', 1],
  ['the largest text size', LARGEST]
] as const

const LONG_REASON =
  'Not in contact: the host at /var/lib/someone/Application Support/KalaReach/sockets/controller-0123456789abcdef0123456789abcdef.sock refused the connection, and the retry twenty seconds later did not get through either.'

const HOSTS = [
  {
    reference: 'studio-reference',
    in_use: false,
    name: 'studio',
    mark: '3fa9-1c07-b2e4-77ab',
    owner: false,
    authority: 'view sessions',
    grant_expires_at_ms: null,
    in_contact: true
  },
  {
    reference: 'attic-reference',
    in_use: false,
    name: 'attic',
    mark: '9d21-5be0-a4c8-16f3',
    owner: false,
    authority: 'view sessions',
    grant_expires_at_ms: null,
    in_contact: false
  }
] as const

/** What one dot and the first line of its words measure, in CSS pixels. */
interface DotMeasure {
  readonly width: number
  readonly height: number
  readonly radius: string
  /** The font size of the line that holds the first letter. */
  readonly font: number
  /** The dot's centre minus the middle of the lowercase letters of the first line (+ is lower). */
  readonly level: number
  /** The dot's right edge to the left edge of the first letter. */
  readonly gap: number
  /** How many lines the words take. */
  readonly lines: number
  /** How many lines of the words the dot's box covers. */
  readonly overlaps: number
}

/** The page's text scale, set before it loads, as a person who chose a larger text size has it. */
async function withTextScale(page: Page, ratio: number): Promise<void> {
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

async function open(page: Page, url: string, width: number, height: number, ratio: number): Promise<void> {
  await withTextScale(page, ratio)
  await page.setViewportSize({ width, height })
  await page.goto(url)
  await page.waitForSelector('.app-shell, .m-shell')
}

/** The dot of one line and the first line of its words, measured with no help from the dot's style. */
async function measure(line: Locator): Promise<DotMeasure> {
  return line.evaluate((element): DotMeasure => {
    const dot = element.querySelector('.status-dot') as Element
    const walker = document.createTreeWalker(element, NodeFilter.SHOW_TEXT)
    let words: Text | null = null
    for (let node = walker.nextNode(); node !== null && words === null; node = walker.nextNode()) {
      if ((node.textContent ?? '').trim() !== '') words = node as Text
    }
    if (words === null) throw new Error('the line has no words')
    const holder = words.parentElement as HTMLElement
    const style = getComputedStyle(holder)
    // The words' first line, whose left edge is the first letter's. A range over the letter alone is
    // snapped to whole pixels by WebKit, a range over the words is not.
    const all = document.createRange()
    all.selectNodeContents(words)
    const dotBox = dot.getBoundingClientRect()
    const tops: number[] = []
    let first: DOMRect | undefined
    let overlaps = 0
    for (const rect of Array.from(all.getClientRects())) {
      if (rect.width <= 0) continue
      first ??= rect
      if (!tops.some((top) => Math.abs(top - rect.top) < 2)) tops.push(rect.top)
      const across = dotBox.left < rect.right && dotBox.right > rect.left
      if (across && dotBox.top < rect.bottom && dotBox.bottom > rect.top) overlaps += 1
    }
    if (first === undefined) throw new Error('the words have no box')
    // The baseline of the first line: the bottom of an inline box with no size, set in that line.
    const probe = document.createElement('span')
    probe.style.cssText = 'display:inline-block;width:0;height:0;vertical-align:baseline'
    holder.insertBefore(probe, words)
    const baseline = probe.getBoundingClientRect().bottom
    probe.remove()
    const canvas = document.createElement('canvas').getContext('2d') as CanvasRenderingContext2D
    canvas.font = `${style.fontStyle} ${style.fontWeight} ${style.fontSize} ${style.fontFamily}`
    const xHeight = canvas.measureText('x').actualBoundingBoxAscent
    return {
      width: dotBox.width,
      height: dotBox.height,
      radius: getComputedStyle(dot).borderRadius,
      font: parseFloat(style.fontSize),
      level: dotBox.top + dotBox.height / 2 - (baseline - xHeight / 2),
      gap: first.left - dotBox.right,
      lines: tops.length,
      overlaps
    }
  })
}

/** Where one line is, how to get its words into a state and how many lines they take there. */
interface Scenario {
  readonly place: string
  /** The box of the line with the dot, whose text must stay inside it and whole; not the controls beside it. */
  readonly root: string
  readonly state: 'on one line' | 'wrapped'
  readonly url: string
  readonly width: number
  readonly height: number
  /** The sizes it is meant for: the words of a host's row wrap only at the largest. */
  readonly ratios: readonly number[]
  readonly prepare: (page: Page) => Promise<void>
  readonly line: (page: Page) => Locator
}

const topBar = (page: Page): Locator => page.locator('.topbar .connection')
const phoneLine = (page: Page): Locator => page.locator('.m-connection')
const hostRow = (page: Page, which: number): Locator =>
  page
    .locator('li.divided-row span.small.muted')
    .filter({ has: page.locator('.status-dot') })
    .nth(which)

async function setConnected(page: Page, connected: boolean, reason?: string): Promise<void> {
  await page.evaluate(
    (args) => {
      window.krTestHost?.setConnected(args.connected, args.reason)
    },
    { connected, reason }
  )
}

async function setHosts(page: Page): Promise<void> {
  await page.evaluate((hosts) => {
    window.krTestHost?.setPairing({ hosts })
  }, HOSTS)
}

const SCENARIOS: readonly Scenario[] = [
  {
    place: 'the top bar',
    root: '.topbar',
    state: 'on one line',
    url: '/harness.html',
    width: 900,
    height: 800,
    ratios: [1, LARGEST],
    prepare: async (page) => {
      await setConnected(page, true)
      await expect(topBar(page)).toContainText('Connected to this machine')
    },
    line: topBar
  },
  {
    place: 'the top bar',
    root: '.topbar',
    state: 'wrapped',
    url: '/harness.html',
    width: 480,
    height: 800,
    ratios: [1, LARGEST],
    prepare: async (page) => {
      await setConnected(page, false, LONG_REASON)
      await expect(topBar(page)).toContainText('refused the connection')
    },
    line: topBar
  },
  {
    place: "the phone's connection line",
    root: '.m-topbar',
    state: 'on one line',
    url: '/harness.html?surface=ios&tab=sessions',
    width: 390,
    height: 844,
    ratios: [1, LARGEST],
    prepare: async (page) => {
      await setConnected(page, true)
      await expect(phoneLine(page)).toContainText('In contact with this host')
    },
    line: phoneLine
  },
  {
    place: "the phone's connection line",
    root: '.m-topbar',
    state: 'wrapped',
    url: '/harness.html?surface=ios&tab=sessions',
    width: 390,
    height: 844,
    ratios: [1, LARGEST],
    prepare: async (page) => {
      await setConnected(page, false, LONG_REASON)
      await expect(phoneLine(page)).toContainText('refused the connection')
    },
    line: phoneLine
  },
  {
    place: "a paired host's row, in contact",
    root: 'li.divided-row span.small.muted',
    state: 'on one line',
    url: '/harness.html?surface=ios&tab=hosts',
    width: 390,
    height: 844,
    ratios: [1, LARGEST],
    prepare: async (page) => {
      await setHosts(page)
      await expect(hostRow(page, 0)).toContainText('In contact')
    },
    line: (page) => hostRow(page, 0)
  },
  {
    place: "a paired host's row, not in contact",
    root: 'li.divided-row span.small.muted',
    state: 'wrapped',
    url: '/harness.html?surface=ios&tab=hosts',
    // Narrower than a phone: at 320 points the two words still fit on one line at the largest size.
    width: 280,
    height: 640,
    ratios: [LARGEST],
    prepare: async (page) => {
      await setHosts(page)
      await expect(hostRow(page, 1)).toContainText('Not in contact')
    },
    line: (page) => hostRow(page, 1)
  }
]

test.describe('the status dot', () => {
  for (const scenario of SCENARIOS) {
    for (const [size, ratio] of SIZES) {
      if (!scenario.ratios.includes(ratio)) continue
      test(`${scenario.place}: the dot is one size, level and distance with words ${scenario.state}, at ${size}`, async ({
        page
      }) => {
        await open(page, scenario.url, scenario.width, scenario.height, ratio)
        await scenario.prepare(page)
        const dot = await measure(scenario.line(page))
        const em = dot.font
        const note = `${scenario.place}, ${scenario.state}, font ${em.toFixed(1)} px`
        if (scenario.state === 'wrapped') {
          expect.soft(dot.lines, `${note}: the words take more than one line`).toBeGreaterThan(1)
        } else {
          expect.soft(dot.lines, `${note}: the words take one line`).toBe(1)
        }
        const expected = Math.max(6, 0.46 * em)
        expect.soft(Math.abs(dot.width - expected), `${note}: the dot's width ${dot.width.toFixed(2)} against max(6px, 0.46em) = ${expected.toFixed(2)}`).toBeLessThanOrEqual(0.5)
        expect.soft(Math.abs(dot.height - expected), `${note}: the dot's height ${dot.height.toFixed(2)} against max(6px, 0.46em) = ${expected.toFixed(2)}`).toBeLessThanOrEqual(0.5)
        const circle = dot.radius === '50%' || parseFloat(dot.radius) >= Math.min(dot.width, dot.height) / 2
        expect.soft(Math.abs(dot.width - dot.height) < 0.05 && circle, `${note}: the dot is a circle (radius ${dot.radius})`).toBe(true)
        expect.soft(Math.abs(dot.level), `${note}: the dot's centre is ${dot.level.toFixed(2)} px lower than the middle of the lowercase letters of the first line`).toBeLessThanOrEqual(1)
        expect.soft(Math.abs(dot.gap - 0.5 * em), `${note}: the dot is ${dot.gap.toFixed(2)} px from the first letter against 0.5em = ${(0.5 * em).toFixed(2)}`).toBeLessThanOrEqual(1)
      })
    }
  }

  for (const scenario of SCENARIOS) {
    test(`${scenario.place}: with reduced motion at the largest text size the dot covers no word and no word is cut, words ${scenario.state}`, async ({
      page
    }) => {
      await page.emulateMedia({ reducedMotion: 'reduce' })
      await open(page, scenario.url, scenario.width, scenario.height, LARGEST)
      await scenario.prepare(page)
      const dot = await measure(scenario.line(page))
      expect.soft(dot.overlaps, 'the dot covers no line of its words').toBe(0)
      expect.soft(await overrunning(page, scenario.root), 'nothing is drawn past the window or its box').toEqual([])
      expect.soft(await brokenWords(page, scenario.root), 'no word is cut in two that would fit across its box').toEqual([])
    })
  }

  test('the desktop footer says no state, so it shows no dot', async ({ page }) => {
    await open(page, '/harness.html', 900, 800, 1)
    await expect(page.locator('.statusbar')).toContainText('Sessions stay on your hosts')
    await expect(page.locator('.statusbar .status-dot')).toHaveCount(0)
  })

  test('each dot is hidden from assistive technology while its words say the state', async ({ page }) => {
    await open(page, '/harness.html', 900, 800, 1)
    await expect(topBar(page)).toContainText('Connected to this machine')
    await expect(topBar(page).locator('.status-dot')).toHaveAttribute('aria-hidden', 'true')
    await open(page, '/harness.html?surface=ios&tab=sessions', 390, 844, 1)
    await expect(phoneLine(page).locator('.status-dot')).toHaveAttribute('aria-hidden', 'true')
    await open(page, '/harness.html?surface=ios&tab=hosts', 390, 844, 1)
    await setHosts(page)
    await expect(hostRow(page, 0)).toContainText('In contact')
    await expect(hostRow(page, 0).locator('.status-dot')).toHaveAttribute('aria-hidden', 'true')
    await expect(hostRow(page, 1).locator('.status-dot')).toHaveAttribute('aria-hidden', 'true')
  })
})
