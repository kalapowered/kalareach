/**
 * The status dot beside a line of words.
 *
 * A small coloured dot stands before the words that say a state, in three places: the desktop's top
 * bar, the phone's connection line and a paired host's row. It is one thing and it sits one way in
 * all three. It is a circle of `max(6px, 0.46em)`, centred on the middle of the lowercase letters of
 * the first line of its words and `0.5em` from the first letter, the em being its own line's font
 * size, whether the words are on one line or wrap and at every text size. Where the words wrap, the
 * dot hangs in front of them: every later line starts under the first line's words, not under the
 * dot. The desktop's footer says no state, so it has no dot.
 *
 * The measure does not read the style under test. The level of the lowercase letters comes from the
 * baseline of the first line (the bottom of a probe with no size that stands in it) and the height
 * of the glyph `x` in the line's own font, never from a CSS unit. It counts the lines that show:
 * those inside the box of the block that holds the words, so a block that a rule cuts to two lines
 * shows two, whatever text lies beyond the cut.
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

/** What one dot and the visible lines of its words measure, in CSS pixels. */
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
  /** The dot's right edge. */
  readonly dotRight: number
  /** How many lines of the words show: the lines inside the box of the block that holds the words. */
  readonly lines: number
  /** How many more lines the text has beyond that box, which a cut on the block hides. */
  readonly hidden: number
  /** The height of the block's box. */
  readonly boxHeight: number
  /** The distance from the top of the first visible line to the top of the second (0 with one). */
  readonly pitch: number
  /** The left edge of each visible line, the first line's first. */
  readonly starts: readonly number[]
  /** How many visible lines of the words the dot's box covers. */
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

/**
 * The dot of one line and the visible lines of its words, measured with no help from the dot's style.
 * The words are the text node's own parent, whatever its class: its box is what shows, so a line of
 * text that lies beyond that box (a block cut to two lines still has the rest of its text laid out)
 * is not a line that a person sees and is counted apart.
 */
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
    const block = holder.getBoundingClientRect()
    // The words' lines, whose left edge is the first letter's. A range over the letter alone is
    // snapped to whole pixels by WebKit, a range over the words is not.
    const all = document.createRange()
    all.selectNodeContents(words)
    const dotBox = dot.getBoundingClientRect()
    const shown: { top: number; left: number }[] = []
    const beyond: number[] = []
    let first: DOMRect | undefined
    let overlaps = 0
    for (const rect of Array.from(all.getClientRects())) {
      if (rect.width <= 0) continue
      if (rect.bottom > block.bottom + 1) {
        if (!beyond.some((top) => Math.abs(top - rect.top) < 2)) beyond.push(rect.top)
        continue
      }
      first ??= rect
      const row = shown.find((entry) => Math.abs(entry.top - rect.top) < 2)
      if (row === undefined) shown.push({ top: rect.top, left: rect.left })
      else row.left = Math.min(row.left, rect.left)
      const across = dotBox.left < rect.right && dotBox.right > rect.left
      if (across && dotBox.top < rect.bottom && dotBox.bottom > rect.top) overlaps += 1
    }
    if (first === undefined) throw new Error('the words have no visible box')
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
      dotRight: dotBox.right,
      lines: shown.length,
      hidden: beyond.length,
      boxHeight: block.height,
      pitch: shown.length > 1 ? (shown[1] as { top: number }).top - (shown[0] as { top: number }).top : 0,
      starts: shown.map((entry) => entry.left),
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
  /** The words' block is cut to two lines by a rule of the place, and its text is longer than that. */
  readonly cut?: boolean
  /** The block shows all of its text, however many lines that takes: no rule of the place cuts it. */
  readonly whole?: boolean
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
    // At 480 points and the largest size the connection label needs two lines.
    place: 'the top bar, connected',
    root: '.topbar',
    state: 'wrapped',
    url: '/harness.html',
    width: 480,
    height: 800,
    ratios: [LARGEST],
    prepare: async (page) => {
      await setConnected(page, true)
      await expect(topBar(page)).toContainText('Connected to this machine')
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
    cut: true,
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
    // The slow try's sentence is the application's own and shows whole, where a host's own words are
    // cut to two lines: the block that holds it has no cut, and the dot stays on the first line. 320
    // points is the narrowest width the page supports. In the font these cases were measured in, the
    // sentence needs two lines there, so a cut at two lines would not show in this case; the
    // slow-try spec widens the face until the sentence needs three, and holds that cut.
    place: "the phone's connection line, with a slow try still running",
    root: '.m-topbar',
    state: 'wrapped',
    whole: true,
    url: '/harness.html?surface=ios&tab=sessions',
    width: 320,
    height: 844,
    ratios: [LARGEST],
    prepare: async (page) => {
      await setConnected(page, false, 'the relay closed this connection')
      await page.evaluate(() => {
        window.krTestHost?.setStillReaching('paired')
      })
      await expect(phoneLine(page)).toContainText('still trying to reach the host you chose')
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
      test(`${scenario.place}: the dot is one size, level and distance and a later line starts under the words, with words ${scenario.state}, at ${size}`, async ({
        page
      }) => {
        await open(page, scenario.url, scenario.width, scenario.height, ratio)
        await scenario.prepare(page)
        const dot = await measure(scenario.line(page))
        const em = dot.font
        const note = `${scenario.place}, ${scenario.state}, font ${em.toFixed(1)} px`
        if (scenario.state === 'wrapped') {
          expect.soft(dot.lines, `${note}: the words show more than one line`).toBeGreaterThan(1)
        } else {
          expect.soft(dot.lines, `${note}: the words show one line`).toBe(1)
        }
        if (scenario.cut === true) {
          // What shows is two lines: the block's box is two lines high, and the rest of the text lies beyond it.
          expect.soft(dot.lines, `${note}: the cut block shows two lines`).toBe(2)
          expect.soft(dot.hidden, `${note}: the text has lines beyond the cut`).toBeGreaterThan(0)
          expect.soft(
            Math.abs(dot.boxHeight - 2 * dot.pitch),
            `${note}: the block is ${dot.boxHeight.toFixed(2)} px high against two lines of ${dot.pitch.toFixed(2)} px`
          ).toBeLessThanOrEqual(1)
        }
        if (scenario.whole === true) {
          // Every line of the text shows: none lies beyond the block's box, which is as high as its lines.
          expect.soft(dot.hidden, `${note}: no line of the text lies beyond the block`).toBe(0)
          expect.soft(
            Math.abs(dot.boxHeight - dot.lines * dot.pitch),
            `${note}: the block is ${dot.boxHeight.toFixed(2)} px high against ${dot.lines} lines of ${dot.pitch.toFixed(2)} px`
          ).toBeLessThanOrEqual(1)
        }
        // A line of the words after the first starts under the first line's words, never under the dot.
        const first = dot.starts[0]
        for (const [index, start] of dot.starts.entries()) {
          if (index === 0) continue
          expect.soft(
            Math.abs(start - first),
            `${note}: line ${index + 1} of the words starts ${start.toFixed(2)} px, the first line's words at ${first.toFixed(2)} px`
          ).toBeLessThanOrEqual(1)
          expect.soft(start, `${note}: line ${index + 1} starts under the dot, which ends at ${dot.dotRight.toFixed(2)} px`).toBeGreaterThanOrEqual(dot.dotRight)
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

  test('under forced colours each dot keeps its shape as a ring in the system text colour', async ({
    page
  }) => {
    // The browser replaces a background in forced colours, so a dot that is only a background would
    // vanish and leave its gap; the words say the state, so every dot may be the same ring, in
    // contact or not. Every scenario is read: four have a dot that is in contact and four have
    // one that is not.
    await page.emulateMedia({ forcedColors: 'active' })
    const seen = new Set<boolean>()
    for (const scenario of SCENARIOS) {
      await open(page, scenario.url, scenario.width, scenario.height, 1)
      await scenario.prepare(page)
      expect(await page.evaluate(() => matchMedia('(forced-colors: active)').matches), `${scenario.place}: forced colours are on`).toBe(true)
      const ring = await scenario.line(page).evaluate((element) => {
        const dot = element.querySelector('.status-dot') as Element
        const style = getComputedStyle(dot)
        const box = dot.getBoundingClientRect()
        // WebKit matches the media query but keeps the page's own colours, so the system's text
        // colour is read from a probe that asks for it, not from the words.
        const probe = document.createElement('span')
        probe.style.color = 'CanvasText'
        document.body.append(probe)
        const system = getComputedStyle(probe).color
        probe.remove()
        return {
          offline: dot.classList.contains('offline'),
          sides: [
            { side: 'top', width: style.borderTopWidth, kind: style.borderTopStyle, colour: style.borderTopColor },
            { side: 'right', width: style.borderRightWidth, kind: style.borderRightStyle, colour: style.borderRightColor },
            { side: 'bottom', width: style.borderBottomWidth, kind: style.borderBottomStyle, colour: style.borderBottomColor },
            { side: 'left', width: style.borderLeftWidth, kind: style.borderLeftStyle, colour: style.borderLeftColor }
          ],
          system,
          size: box.width,
          font: parseFloat(getComputedStyle(dot.parentElement as Element).fontSize)
        }
      })
      seen.add(ring.offline)
      const label = `${scenario.place}, ${ring.offline ? 'not in contact' : 'in contact'}`
      for (const side of ring.sides) {
        expect(side.width, `${label}: the ${side.side} border is 1px`).toBe('1px')
        expect(side.kind, `${label}: the ${side.side} border is drawn`).toBe('solid')
        expect(side.colour, `${label}: the ${side.side} border is in the system text colour`).toBe(ring.system)
      }
      expect(Math.abs(ring.size - Math.max(6, 0.46 * ring.font)), `${label}: the ring is the dot's size`).toBeLessThanOrEqual(0.5)
    }
    expect([...seen].sort(), 'a dot that is in contact and one that is not were both read').toEqual([false, true])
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
