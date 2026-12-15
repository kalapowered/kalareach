/**
 * The bars do not grow with the text, and the content does. At every screen and text size the tab bar
 * is one row with every tab whole inside it, the header's control lies whole inside the header and
 * the title takes two lines at most, and the chips of the place wrap onto further rows with none cut
 * and no sideways scroll. Each case keeps a picture of the largest text.
 */

import { expect, test, type Locator } from './page-errors'

import { screenshotPath } from './evidence'
import { LARGEST, SCREENS, TARGET, TEXTS, raiseRequests, readNow, withSystemTextScale } from './phone-sizes'

interface Box {
  readonly left: number
  readonly right: number
  readonly top: number
  readonly bottom: number
}

/** Whether `inner` lies whole inside `outer`, to within half a pixel. */
const inside = (inner: Box, outer: Box): boolean =>
  inner.left >= outer.left - 0.5 &&
  inner.right <= outer.right + 0.5 &&
  inner.top >= outer.top - 0.5 &&
  inner.bottom <= outer.bottom + 0.5

for (const surface of ['ios', 'android'] as const) {
  for (const screen of SCREENS) {
    for (const text of TEXTS) {
      test(`the bars keep one row and the chips wrap whole on ${surface}, ${screen.name}, ${text.name}`, async ({ page }, info) => {
        await withSystemTextScale(page, text.scale)
        await page.setViewportSize({ width: screen.width, height: screen.height })
        await page.goto(`/harness.html?surface=${surface}&tab=attention`)
        await page.waitForSelector('.m-shell')
        await raiseRequests(page, 1)
        await expect(page.locator('.m-filter').first()).toBeVisible()
        const seen = await page.evaluate(() => {
          const edges = (box: DOMRect) => ({ left: box.left, right: box.right, top: box.top, bottom: box.bottom })
          const bar = document.querySelector('.m-tabbar') as HTMLElement
          const tabs = Array.from(bar.querySelectorAll<HTMLElement>('.m-tab'))
          const badge = bar.querySelector<HTMLElement>('.m-tab-badge')
          const head = document.querySelector('.m-topbar') as HTMLElement
          const title = head.querySelector('h1') as HTMLElement
          const lines = new Set<number>()
          const words = document.createRange()
          words.selectNodeContents(title)
          for (const rect of Array.from(words.getClientRects())) lines.add(Math.round(rect.top))
          const control = head.querySelector('[aria-label="Settings"]') as HTMLElement
          const place = document.querySelector('.m-main') as HTMLElement
          return {
            bar: edges(bar.getBoundingClientRect()),
            tabs: tabs.map((tab) => ({
              name: tab.querySelector('.m-tab-label')?.textContent ?? '',
              box: edges(tab.getBoundingClientRect()),
              cut: (tab.querySelector('.m-tab-label') as HTMLElement).scrollWidth - (tab.querySelector('.m-tab-label') as HTMLElement).clientWidth,
              glyph: edges((tab.querySelector('.m-tab-glyph') as HTMLElement).getBoundingClientRect())
            })),
            badge: badge === null ? null : edges(badge.getBoundingClientRect()),
            head: edges(head.getBoundingClientRect()),
            titleLines: lines.size,
            control: edges(control.getBoundingClientRect()),
            place: edges(place.getBoundingClientRect()),
            placeSideways: place.scrollWidth - place.clientWidth,
            chips: Array.from(document.querySelectorAll<HTMLElement>('.m-filter')).map((chip) => ({
              name: chip.textContent ?? '',
              box: edges(chip.getBoundingClientRect())
            })),
            width: window.innerWidth,
            labelSize: parseFloat(getComputedStyle(tabs[0]?.querySelector('.m-tab-label') as HTMLElement).fontSize)
          }
        })

        // The tab bar: one row (every tab's top is the bar's one row), every tab whole inside the bar,
        // its label whole, its glyph and its badge inside its own tab, a finger's target, a capped label.
        expect(seen.tabs.map((each) => each.name)).toEqual(['Needs you', 'Sessions', 'Computers'])
        expect(new Set(seen.tabs.map((each) => Math.round(each.box.top))).size, 'the tabs share one row').toBe(1)
        const tallest = Math.max(...seen.tabs.map((each) => each.box.bottom - each.box.top))
        expect(seen.bar.bottom - seen.bar.top, "the bar is one row's height").toBeLessThanOrEqual(tallest + 2.5)
        for (const each of seen.tabs) {
          expect(inside(each.box, seen.bar), `the tab ${each.name} lies whole inside the bar`).toBe(true)
          expect(each.cut, `the label ${each.name} is whole`).toBeLessThanOrEqual(1)
          expect(inside(each.glyph, each.box), `the glyph of ${each.name} lies inside its tab`).toBe(true)
          expect(each.box.bottom - each.box.top, `the tab ${each.name} is a finger's height`).toBeGreaterThanOrEqual(TARGET[surface] - 0.5)
        }
        expect(seen.badge, 'the first tab holds its count').not.toBeNull()
        if (seen.badge !== null) {
          const first = seen.tabs[0]
          expect(first !== undefined && inside(seen.badge, first.box), 'the badge lies whole inside its tab').toBe(true)
        }
        expect(seen.labelSize, 'the labels stop growing at their cap').toBeLessThanOrEqual(14.01)

        // The header: the title takes two lines at most; the control lies whole inside the header, inside
        // the screen, at the right edge, and is a finger's size.
        expect(seen.titleLines, 'the title takes two lines at most').toBeLessThanOrEqual(2)
        expect(inside(seen.control, seen.head), 'the settings control lies whole inside the header').toBe(true)
        expect(seen.control.right, 'the settings control is inside the screen').toBeLessThanOrEqual(seen.width + 0.5)
        expect(seen.control.right - seen.control.left, 'the control is a finger wide').toBeGreaterThanOrEqual(TARGET[surface] - 0.5)
        expect(seen.control.bottom - seen.control.top, 'the control is a finger high').toBeGreaterThanOrEqual(TARGET[surface] - 0.5)

        // The chips: each whole inside the place's width, a finger high, and the place does not scroll sideways.
        expect(seen.chips.length).toBeGreaterThanOrEqual(2)
        for (const chip of seen.chips) {
          expect(chip.box.left, `the chip ${chip.name} starts inside the screen`).toBeGreaterThanOrEqual(-0.5)
          expect(chip.box.right, `the chip ${chip.name} ends inside the screen`).toBeLessThanOrEqual(seen.width + 0.5)
          expect(chip.box.right, `the chip ${chip.name} ends inside the place`).toBeLessThanOrEqual(seen.place.right + 0.5)
          expect(chip.box.bottom - chip.box.top, `the chip ${chip.name} is a finger high`).toBeGreaterThanOrEqual(TARGET[surface] - 0.5)
        }
        expect(seen.placeSideways, 'the place does not scroll sideways').toBeLessThanOrEqual(1)
        if (text.scale === LARGEST && surface === 'ios') {
          await page.screenshot({ path: screenshotPath(`phone-bars-${String(screen.width)}-${info.project.name}`) })
        }
      })
    }
  }
}

test('the bars and session list respect the physical safe edges in RTL', async ({ page, browserName }) => {
  const surface = browserName === 'webkit' ? 'ios' : 'android'
  const insets = { left: 44, right: 4 }
  await page.setViewportSize({ width: 320, height: 568 })
  const open = async (query: string) => {
    await page.goto(`/harness.html?surface=${surface}&${query}`)
    await page.evaluate(({ left, right }) => {
      const root = document.documentElement
      root.dir = 'rtl'
      root.style.setProperty('--safe-left', `${left}px`)
      root.style.setProperty('--safe-right', `${right}px`)
    }, insets)
  }

  const check = async (part: string, left: Locator, right = left) => {
    await expect(left).toBeVisible()
    await expect(right).toBeVisible()
    const leftGap = (await left.evaluate((el) => el.getBoundingClientRect().left)) - insets.left
    const rightGap = (await right.evaluate((el) => innerWidth - el.getBoundingClientRect().right)) - insets.right
    expect.soft(Math.min(leftGap, rightGap), `${part} clears both insets`).toBeGreaterThanOrEqual(-0.5)
    expect.soft(leftGap, `${part} keeps equal gaps inside the safe area`).toBeCloseTo(rightGap, 0)
  }

  await open('tab=sessions')
  const tabs = page.getByRole('navigation', { name: 'Sections' }).getByRole('button')
  await check('tab bar', tabs.last(), tabs.first())
  await check('session row', page.locator('button.pl-row[data-session]').first())
  const session = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
  const badge = tabs.first().locator('.m-tab-badge')
  await expect(badge).toHaveText('4')
  await page.evaluate((id) => {
    const host = window.krTestHost
    if (!host) throw new Error('No scripted host')
    for (let n = 5; n <= 100; n++) host.records.raiseFinishedTurn(id, `turn-${String(n)}`, null)
  }, session)
  await readNow(page)
  await expect(tabs.first()).toHaveAccessibleName(/^Needs you\s*, 100 waiting for you$/)
  await expect(badge).toHaveText('99+')
  // WebKit can overlap adjacent character boxes. Their centres show the order on screen.
  const [first, second, plus] = await badge.evaluate((element) => {
    const text = element.firstChild
    if (!(text instanceof Text)) throw new Error('Missing badge count')
    const range = document.createRange()
    return [0, 1, 2].map(offset => {
      range.setStart(text, offset)
      range.setEnd(text, offset + 1)
      const { left, width } = range.getBoundingClientRect()
      if (!width) throw new Error('Missing badge character')
      return left + width / 2
    })
  })
  expect.soft(first).toBeLessThan(second)
  expect.soft(plus, 'the plus follows both digits in RTL').toBeGreaterThan(second)

  await open(`session=${session}`)
  await check(
    'session bar',
    page.getByRole('button', { name: 'Settings', exact: true }),
    page.getByRole('button', { name: /^Back to sessions/ })
  )
})
