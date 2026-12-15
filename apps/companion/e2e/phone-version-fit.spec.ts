/**
 * The line of the sessions place for a failure that a difference of versions explains, on the
 * narrowest phone at the largest text: the line starts inside the screen and is reached whole by the
 * place's own scroll, the rows stand under it, and the line brings no motion of its own. Its three
 * forms are drawn with one computer, where it stands above the rows, and with several, where it
 * stands under the heading of the computer in use.
 */

import { expect, test, type Page } from './page-errors'

import { screenshotPath } from './evidence'
import { overrunning } from './layout'

const LARGEST = 53 / 17
const WIDTH = 320

interface Form {
  readonly name: string
  readonly fit: 'older' | 'newer'
  readonly owner: boolean
  readonly says: readonly string[]
}

const FORMS: readonly Form[] = [
  {
    name: 'older, to the owner',
    fit: 'older',
    owner: true,
    says: ['Studio Mac needs a KalaReach update.', 'Run kr host update there.']
  },
  {
    name: 'older, to a device that is not the owner',
    fit: 'older',
    owner: false,
    says: ['Studio Mac needs a KalaReach update.', 'Ask its owner.']
  },
  {
    name: 'newer',
    fit: 'newer',
    owner: true,
    says: ['Studio Mac has a newer KalaReach than this app.', 'Update this app when its update is out.']
  }
]

/** Opens the sessions place at 320 points wide and the largest text, with its computers in place. */
async function openAtLargest(
  page: Page,
  surface: 'ios' | 'android',
  options: { readonly name: string; readonly owner: boolean; readonly several: boolean }
): Promise<void> {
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
  }, LARGEST)
  await page.setViewportSize({ width: WIDTH, height: 720 })
  await page.goto(`/harness.html?surface=${surface}&tab=sessions`)
  await page.waitForSelector('.m-shell')
  await page.evaluate((given) => {
    const row = (reference: string, name: string, inUse: boolean, mark: string, owner: boolean) => ({
      reference,
      in_use: inUse,
      name,
      mark,
      owner,
      authority: 'view sessions',
      grant_expires_at_ms: null,
      in_contact: inUse
    })
    window.krTestHost?.setHostInUse({ kind: 'paired', reference: 'studio-reference', name: given.name })
    window.krTestHost?.setPairing({
      hosts: [
        row('studio-reference', given.name, true, '3fa9-1c07-b2e4-77ab', given.owner),
        ...(given.several ? [row('build-reference', 'Office PC', false, '41b2-9c0d-77e1-02aa', true)] : [])
      ]
    })
  }, options)
  // The list of the computer in use is read, and its rows stand, before anything fails.
  await expect(page.locator('.pl-row[data-session]').first()).toBeVisible()
}

/** Fails every later read of the list as an answer that the two versions explain. */
async function failByVersion(page: Page, fit: 'older' | 'newer'): Promise<void> {
  await page.evaluate((given) => {
    window.krTestHost?.failSessionListsByVersion(given)
  }, fit)
  // The list is read again on its cadence, so the line comes within a few seconds.
  await expect(page.getByTestId('version-fit-line')).toBeVisible({ timeout: 20_000 })
}

/** Where everything that matters stands, in points, for the line that `lineId` names. */
function measure(
  page: Page,
  lineId = 'version-fit-line'
): Promise<{
  readonly screen: number
  readonly screenHeight: number
  readonly pageWidth: number
  readonly line: { readonly top: number; readonly bottom: number; readonly left: number; readonly right: number }
  readonly lineScroll: number
  readonly lineClient: number
  readonly heading: { readonly bottom: number } | null
  readonly rows: readonly { readonly top: number; readonly left: number; readonly right: number }[]
  readonly motion: number
}> {
  return page.evaluate((id) => {
    const line = document.querySelector<HTMLElement>(`[data-testid="${id}"]`)
    if (line === null) throw new Error('the line is not on the screen')
    const box = line.getBoundingClientRect()
    const heading = document.querySelector('[data-testid="computer-heading"]')?.getBoundingClientRect()
    return {
      screen: window.innerWidth,
      screenHeight: window.innerHeight,
      pageWidth: document.documentElement.scrollWidth,
      line: { top: box.top, bottom: box.bottom, left: box.left, right: box.right },
      lineScroll: line.scrollWidth,
      lineClient: line.clientWidth,
      heading: heading === undefined ? null : { bottom: heading.bottom },
      rows: Array.from(document.querySelectorAll('.pl-row[data-session]')).map((row) => {
        const found = row.getBoundingClientRect()
        return { top: found.top, left: found.left, right: found.right }
      }),
      motion: line.getAnimations({ subtree: true }).length
    }
  }, lineId)
}

/**
 * The law is reach by the place's own scroll, not the whole line in one screen. At the largest text on
 * a screen 320 points wide the place is longer than the screen, and a line that begins on the screen
 * can end under its lower edge: a person reaches the rest by the scroll of the place, as they reach
 * every row. So a case reads the line at the place's top, where it must START inside the screen, and
 * then calls this: it moves the place's own scroller (`.m-main`, the element that a finger moves in
 * this place, and no other element's scroll) so that the line's top comes to the top of the scroller's
 * visible part, held inside the scroll range, and reads again. Where the line is not taller than the
 * visible part, its top and its bottom are inside it and the element at its centre is the line or
 * inside it (nothing lies over it). Where the line IS taller than the visible part, it prints one line
 * that begins `VERSION-LINE-LIMIT` with both heights and asserts that the line's end comes inside the
 * visible part at the scroll's next position.
 */
async function reachByScroll(page: Page, lineId = 'version-fit-line'): Promise<void> {
  const reached = await page.evaluate(async (id) => {
    const line = document.querySelector<HTMLElement>(`[data-testid="${id}"]`)
    if (line === null) throw new Error('the line is not on the screen')
    const scroller = line.closest<HTMLElement>('.m-main')
    if (scroller === null) throw new Error('the place has no scroller of its own')
    const settle = (): Promise<void> =>
      new Promise((resolve) => {
        requestAnimationFrame(() => {
          requestAnimationFrame(() => {
            resolve()
          })
        })
      })
    const read = () => {
      const view = scroller.getBoundingClientRect()
      const box = line.getBoundingClientRect()
      const over = document.elementFromPoint((box.left + box.right) / 2, (box.top + box.bottom) / 2)
      return {
        viewTop: view.top,
        viewBottom: view.bottom,
        top: box.top,
        bottom: box.bottom,
        clear: over !== null && line.contains(over)
      }
    }
    // The line's top to the top of the visible part: the scroller keeps it inside its own range.
    scroller.scrollTop += line.getBoundingClientRect().top - scroller.getBoundingClientRect().top
    await settle()
    const first = read()
    const tall = first.bottom - first.top > first.viewBottom - first.viewTop
    if (!tall) return { tall, ...first, lineHeight: first.bottom - first.top, viewHeight: first.viewBottom - first.viewTop }
    // The line is taller than the visible part: the next position of the scroll brings its end in.
    scroller.scrollTop += read().bottom - read().viewBottom
    await settle()
    const next = read()
    return { tall, ...next, lineHeight: next.bottom - next.top, viewHeight: next.viewBottom - next.viewTop }
  }, lineId)
  // An engine may round a scroll position to a whole pixel, so a position after a scroll is held to within one pixel.
  if (reached.tall) {
    console.log(
      `VERSION-LINE-LIMIT the line is ${String(reached.lineHeight)} high and the visible part of the place is ${String(reached.viewHeight)} high`
    )
    expect(reached.bottom, 'the end of the line comes inside the visible part at the next position').toBeLessThanOrEqual(
      reached.viewBottom + 1
    )
    expect(reached.bottom, 'the end of the line is not above the visible part').toBeGreaterThanOrEqual(reached.viewTop - 1)
    return
  }
  expect(reached.top, 'the line starts inside the visible part of the place').toBeGreaterThanOrEqual(reached.viewTop - 1)
  expect(reached.bottom, 'the line ends inside the visible part of the place').toBeLessThanOrEqual(
    reached.viewBottom + 1
  )
  expect(reached.clear, 'nothing lies over the line: the element at its centre is the line or inside it').toBe(true)
}

for (const surface of ['ios', 'android'] as const) {
  for (const form of FORMS) {
    for (const several of [false, true]) {
      test(`keeps the line whole inside 320 points at the largest text, ${form.name}, ${several ? 'with several computers' : 'with one computer'}, ${surface}`, async ({
        page
      }) => {
        await openAtLargest(page, surface, { name: 'Studio Mac', owner: form.owner, several })
        await failByVersion(page, form.fit)

        const line = page.getByTestId('version-fit-line')
        await expect(page.getByTestId('version-fit-line')).toHaveCount(1)
        for (const words of form.says) await expect(line).toContainText(words)
        // Nothing else says the same thing again, and no advice to update stands beside the line.
        await expect(page.getByText('They load again when your computer answers')).toHaveCount(0)
        await expect(page.getByText('their versions do not agree')).toHaveCount(0)

        const found = await measure(page)
        expect(found.line.left, 'the line starts inside the screen').toBeGreaterThanOrEqual(0)
        expect(found.line.right, 'the line ends inside the screen').toBeLessThanOrEqual(WIDTH)
        // At the place's top the line starts on the screen; the rest is reached by the place's own scroll.
        expect(found.line.top, 'the line starts below the top of the screen').toBeGreaterThanOrEqual(0)
        expect(found.line.top, 'the line starts above the bottom of the screen').toBeLessThan(found.screenHeight)
        expect(found.lineScroll, 'the words of the line fit its box').toBeLessThanOrEqual(found.lineClient)
        expect(found.pageWidth, 'the page does not scroll sideways').toBeLessThanOrEqual(found.screen)
        expect(await overrunning(page, '.pl-place')).toEqual([])
        // The rows stay in the list, inside the screen's width, below the line.
        expect(found.rows.length).toBeGreaterThan(0)
        for (const row of found.rows) {
          expect(row.left, 'a row starts inside the screen').toBeGreaterThanOrEqual(0)
          expect(row.right, 'a row ends inside the screen').toBeLessThanOrEqual(WIDTH)
          expect(row.top, 'a row stands under the line').toBeGreaterThanOrEqual(found.line.bottom)
        }
        // With several computers the line is under the heading of the computer in use.
        if (several) {
          expect(found.heading, 'the computer in use has its heading').not.toBeNull()
          expect(found.line.top).toBeGreaterThanOrEqual(found.heading?.bottom ?? Infinity)
        }
        // It arrives with the state: the line has no animation or transition of its own.
        expect(found.motion, 'the line has no animation or transition running').toBe(0)
        // The whole line is reached by the place's own scroll (the rows were read at the top, above).
        await reachByScroll(page)
        await page.screenshot({
          path: screenshotPath(
            `kr-phone-version-fit-${form.fit}${form.owner ? '' : '-guest'}-${several ? 'several' : 'one'}-${surface}-${test.info().project.name}`
          )
        })
      })
    }
  }
}

// A computer that answered and whose answer could not be read says one line with no act where no fit
// explains it, and with a fit says the line of that fit: both start inside the screen and are reached
// whole by the place's own scroll (`reachByScroll`).
for (const surface of ['ios', 'android'] as const) {
  for (const several of [false, true]) {
    test(`keeps the line of an answer that could not be read whole inside 320 points at the largest text, ${several ? 'with several computers' : 'with one computer'}, ${surface}`, async ({
      page
    }) => {
      await openAtLargest(page, surface, { name: 'Studio Mac', owner: true, several })
      await page.evaluate(() => {
        window.krTestHost?.setUnreadContact()
      })
      const line = page.getByTestId('host-unread-words')
      await expect(line).toHaveText("Could not read Studio Mac's answer.")
      await expect(page.getByTestId('version-fit-line')).toHaveCount(0)

      const found = await measure(page, 'host-unread-words')
      expect(found.line.left, 'the line starts inside the screen').toBeGreaterThanOrEqual(0)
      expect(found.line.right, 'the line ends inside the screen').toBeLessThanOrEqual(WIDTH)
      // At the place's top the line starts on the screen; the rest is reached by the place's own scroll.
      expect(found.line.top, 'the line starts below the top of the screen').toBeGreaterThanOrEqual(0)
      expect(found.line.top, 'the line starts above the bottom of the screen').toBeLessThan(found.screenHeight)
      expect(found.lineScroll, 'the words of the line fit their box').toBeLessThanOrEqual(found.lineClient)
      expect(found.pageWidth, 'the page does not scroll sideways').toBeLessThanOrEqual(found.screen)
      expect(await overrunning(page, '.pl-place')).toEqual([])
      // The rows that were read stay, and the first stands under the line.
      expect(found.rows.length, 'the rows stay in the list').toBeGreaterThan(0)
      for (const row of found.rows) {
        expect(row.left, 'a row starts inside the screen').toBeGreaterThanOrEqual(0)
        expect(row.right, 'a row ends inside the screen').toBeLessThanOrEqual(WIDTH)
      }
      expect(found.rows[0]?.top, 'the first row stands under the line').toBeGreaterThanOrEqual(found.line.bottom)
      if (several) {
        expect(found.heading, 'the computer in use has its heading').not.toBeNull()
        expect(found.line.top).toBeGreaterThanOrEqual(found.heading?.bottom ?? Infinity)
      }
      expect(found.motion, 'the line has no animation or transition running').toBe(0)
      await reachByScroll(page, 'host-unread-words')
      await page.screenshot({
        path: screenshotPath(
          `kr-phone-version-fit-unread-${several ? 'several' : 'one'}-${surface}-${test.info().project.name}`
        )
      })
    })
  }
}

// A computer's name that is one long word breaks where the screen ends, and the line is reached whole
// by the place's own scroll.
test('keeps a long computer name inside 320 points at the largest text in the line', async ({ page }) => {
  const name = 'Studio-Mac-in-the-upstairs-office-of-the-old-house'
  await openAtLargest(page, 'ios', { name, owner: true, several: true })
  await failByVersion(page, 'older')
  await expect(page.getByTestId('version-fit-line')).toContainText(`${name} needs a KalaReach update.`)
  const found = await measure(page)
  expect(found.line.left).toBeGreaterThanOrEqual(0)
  expect(found.line.right).toBeLessThanOrEqual(WIDTH)
  expect(found.line.top, 'the line starts below the top of the screen').toBeGreaterThanOrEqual(0)
  expect(found.line.top, 'the line starts above the bottom of the screen').toBeLessThan(found.screenHeight)
  expect(found.pageWidth).toBeLessThanOrEqual(found.screen)
  expect(await overrunning(page, '.pl-place')).toEqual([])
  await reachByScroll(page)
})

test('keeps the title of an open that could not be read inside the phone bar, in two lines at most, at the largest text', async ({
  page
}) => {
  const name = 'Studio-Mac-in-the-upstairs-office-of-the-old-house'
  await openAtLargest(page, 'ios', { name, owner: true, several: false })
  await page.evaluate(() => {
    window.krTestHost?.setOpenUnread({ versionFit: 'older' })
  })
  await expect(page.locator('.m-connection > span')).toContainText(`${name} needs a KalaReach update.`)
  const found = await page.evaluate(() => {
    const words = document.querySelector<HTMLElement>('.m-connection > span')
    const bar = document.querySelector<HTMLElement>('.m-topbar')
    if (words === null || bar === null) throw new Error('the phone bar has no title')
    const barBox = bar.getBoundingClientRect()
    const outside: string[] = []
    const walk = document.createTreeWalker(words, NodeFilter.SHOW_TEXT)
    for (let node = walk.nextNode(); node !== null; node = walk.nextNode()) {
      const range = document.createRange()
      range.selectNodeContents(node)
      for (const each of Array.from(range.getClientRects())) {
        if (each.width > 0 && (each.left < barBox.left - 0.5 || each.right > barBox.right + 0.5)) {
          outside.push(`${String(each.left)} to ${String(each.right)}`)
        }
      }
    }
    return {
      outside,
      lines: Math.round(words.getBoundingClientRect().height / parseFloat(getComputedStyle(words).lineHeight)),
      sideways: document.documentElement.scrollWidth - document.documentElement.clientWidth
    }
  })
  expect(found.outside, 'every line of the title lies inside the width of the bar').toEqual([])
  expect(found.lines, 'the title takes two lines at most').toBeLessThanOrEqual(2)
  expect(found.sideways, 'the page does not scroll sideways').toBeLessThanOrEqual(0)
  expect(await overrunning(page, '.m-connection')).toEqual([])
  await page.screenshot({ path: screenshotPath(`kr-phone-version-fit-bar-title-${test.info().project.name}`) })
})
