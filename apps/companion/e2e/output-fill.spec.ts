/**
 * A session's retained output, read page by page in a browser: where the session wrote a return and an
 * erase, with nothing printed between, over and over (a repaint), where the text is short, and where
 * an older page joins a line.
 *
 * The reader joins a run of returns into one line end, so many pages of repaints read as a few lines
 * of text. The view reads older pages by itself while its text does not fill it, within the bounds of
 * eight requests and the window it holds, and never lets the live end go to make
 * room. It keeps its place when it moves itself to the foot, a short text stands at the foot of a
 * pane that has a height, and the edge of a page breaks no line.
 */

import { expect, test, type Locator, type Page } from './page-errors'

import { screenshotPath } from './evidence'

const MAIN = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

/** The bytes of one repaint: a return and an erase of the line, with nothing printed between. */
const REPAINT = '\r\u001b[K'

/** The reads of the host that a case holds and answers one by one. */
interface Held {
  readonly count: number
  answer(index: number): void
  release(): void
}

/** The main session's output is only what a case writes: what the scripted host held goes first. */
async function write(page: Page, text: string): Promise<void> {
  await page.evaluate(
    ({ session, written }) => {
      const records = window.krTestHost?.records
      if (records === undefined) throw new Error('the scripted host holds no records')
      records.forgetOutput(session, records.outputEnd(session))
      records.appendOutput(session, written)
    },
    { session: MAIN, written: text }
  )
}

/** Opens the page and the main session's Output view. */
async function openOutput(page: Page): Promise<void> {
  await page.getByRole('button', { name: 'Sessions' }).click()
  await page.getByTestId('session-row-1').click()
  await page.getByRole('tab', { name: 'Output' }).click()
}

/** Holds every read of a page of output from now on, until a case answers it. */
async function holdReads(page: Page): Promise<void> {
  await page.evaluate(() => {
    ;(window as unknown as { heldReads?: Held }).heldReads = window.krTestHost?.hold('historyPage')
  })
}

/** How many reads of a page of output the host has held since `holdReads`. */
const heldCount = (page: Page): Promise<number> =>
  page.evaluate(() => (window as unknown as { heldReads?: Held }).heldReads?.count ?? 0)

/** Answers the read that is `index`th held. */
const answerRead = (page: Page, index: number): Promise<void> =>
  page.evaluate((each) => {
    ;(window as unknown as { heldReads?: Held }).heldReads?.answer(each)
  }, index)

/** Answers every held read and lets the host answer those that follow. */
const releaseReads = (page: Page): Promise<void> =>
  page.evaluate(() => {
    ;(window as unknown as { heldReads?: Held }).heldReads?.release()
  })

/** Waits for the next two frames to be drawn: a scroll event that a write raised has been sent by then. */
const afterFrames = (page: Page): Promise<void> =>
  page.evaluate(
    () =>
      new Promise<void>((resolve) => {
        requestAnimationFrame(() => {
          requestAnimationFrame(() => {
            resolve()
          })
        })
      })
  )

/** How far the top of the word MARKER is from the top of the view, or null where it is not drawn. */
const markerPlace = (scroll: Locator): Promise<number | null> =>
  scroll.evaluate((element) => {
    const walker = document.createTreeWalker(element, NodeFilter.SHOW_TEXT)
    for (let node = walker.nextNode(); node !== null; node = walker.nextNode()) {
      const at = node.textContent?.indexOf('MARKER') ?? -1
      if (at < 0) continue
      const range = document.createRange()
      range.setStart(node, at)
      range.setEnd(node, at + 1)
      return range.getBoundingClientRect().top - (element.getBoundingClientRect().top + element.clientTop)
    }
    return null
  })

/**
 * An older page that ends inside a line of a text of 40-character rows, and a page at the end of
 * 65,536 bytes that holds the word MARKER near its start: the older page is read when the view is
 * scrolled to put MARKER at its top, and the line the two pages share is wrapped anew.
 */
const MARKER_PAGE = `${'B'.repeat(40)}\nMARKER\n${`${'f'.repeat(39)}\n`.repeat(1637)}${'f'.repeat(8)}`

test.describe("a session's retained output of returns and erases with nothing printed between", () => {
  test('is read back by the view itself until the top of the output is reached', async ({ page }) => {
    await page.goto('/harness.html')
    await page.waitForSelector('.app-shell')
    // Three pages and a bit of repaints between the first line and the last.
    await write(page, `first line\r\n${REPAINT.repeat(52_000)}last line\r\n`)
    await openOutput(page)
    const scroll = page.getByTestId('output-scroll')
    await expect(scroll).toContainText('first line')
    await expect(scroll).toContainText('last line')
    await expect(page.getByTestId('output-gap')).toBeVisible()
    // The page at the end and the three before it, and the text is a few lines, not a line for each repaint.
    await expect(scroll.locator('[data-from]')).toHaveCount(4)
    const room = await scroll.evaluate((element) => element.clientHeight - element.scrollHeight)
    expect(room).toBeGreaterThanOrEqual(0)
    await expect(scroll).toHaveAttribute('data-following', 'true')
    await page.screenshot({ path: screenshotPath(`scrollback-output-fill-${test.info().project.name}`) })
  })

  test('is read back no further than the window holds, and the live end stays', async ({ page }) => {
    await page.goto('/harness.html')
    await page.waitForSelector('.app-shell')
    // More than the window holds: thirteen pages and a bit.
    await write(page, `first line\r\n${REPAINT.repeat(220_000)}last line\r\n`)
    await openOutput(page)
    const scroll = page.getByTestId('output-scroll')
    const pages = scroll.locator('[data-from]')
    await expect(scroll).toContainText('last line')
    // The window holds eight pages: the page at the end and seven older ones, the room it has.
    await expect(pages).toHaveCount(8)
    await expect(scroll).not.toContainText('first line')
    await expect(page.getByTestId('output-gap')).toHaveCount(0)
    await expect(scroll).toHaveAttribute('data-following', 'true')
    await page.screenshot({ path: screenshotPath(`scrollback-output-bounded-${test.info().project.name}`) })

    // Nothing reads older output from here, so no page goes: the same eight pages stand after the
    // frames in which any later read would have shown, with the page at the end among them.
    const cursors = () => pages.evaluateAll((spans) => spans.map((span) => span.getAttribute('data-from')))
    const before = await cursors()
    await afterFrames(page)
    expect(await cursors()).toEqual(before)
    await expect(scroll).toContainText('last line')
    await expect(scroll).toHaveAttribute('data-following', 'true')
  })

  test('keeps following where the fill ends with the text a little over the view', async ({ page }) => {
    await page.goto('/harness.html')
    await page.waitForSelector('.app-shell')
    // Rows of exactly 20 px in a pane of 400 px at most. The page at the end holds eighteen rows and
    // shows seventeen: the window does not begin at the start of the output, so the first line of
    // its text is cut. The first older page brings that line back and is cut itself, so it adds one
    // row; each older page after it adds one row. The text is over the view by 6 px after two.
    await page.addStyleTag({ content: '.output-scroll { max-height: 400px; } .output-text { line-height: 20px; }' })
    // The six pages before the page at the end each hold one line, and 64 KiB.
    const endRows = Array.from({ length: 18 }, (_, row) => `end row ${String(row).padStart(2, '0')}\r\n`).join('')
    const block = (label: string) => `${label}${REPAINT.repeat((65_536 - label.length) / 4)}`
    const output = [1, 2, 3, 4, 5, 6].map((index) => block(`older ${String(index).padStart(2, '0')}`))
    await write(page, `${output.join('')}${endRows}${REPAINT.repeat((65_536 - endRows.length) / 4)}`)
    await holdReads(page)
    await openOutput(page)
    const scroll = page.getByTestId('output-scroll')
    const overflow = () => scroll.evaluate((element) => element.scrollHeight - element.clientHeight)

    // Each read of the view is answered as it arrives, until the text no longer fits.
    let answered = 0
    await expect
      .poll(async () => {
        const arrived = await heldCount(page)
        for (; answered < arrived; answered += 1) await answerRead(page, answered)
        return overflow()
      })
      .toBeGreaterThan(0)
    // The view moved itself to the foot to follow, and that move raised a scroll event; by the
    // second frame it has been sent and anything it asked for has been asked.
    await afterFrames(page)
    expect(await heldCount(page)).toBe(answered)
    // The text is over the view by less than a row: the last page was the only one the fill read
    // past the point where the text filled the view.
    expect(await overflow()).toBeLessThanOrEqual(20)
    await expect(scroll).toHaveAttribute('data-following', 'true')
    const foot = await scroll.evaluate((element) => element.scrollHeight - element.clientHeight - element.scrollTop)
    expect(Math.abs(foot)).toBeLessThan(2)
    await page.screenshot({ path: screenshotPath(`scrollback-output-overflow-${test.info().project.name}`) })
  })

  test('keeps every page and the foot while the pane grows and shrinks at a full window', async ({ page }) => {
    await page.goto('/harness.html')
    await page.waitForSelector('.app-shell')
    // Rows of exactly 20 px in a pane of 400 px at most: the thirteen lines at the end fit it, and the
    // pane is as high as its text.
    await page.addStyleTag({ content: '.output-scroll { max-height: 400px; } .output-text { line-height: 20px; }' })
    const endRows = Array.from({ length: 12 }, (_, row) => `end row ${String(row).padStart(2, '0')}\r\n`).join('')
    // More than the window holds: thirteen pages of repaints, then the rows.
    await write(page, `${REPAINT.repeat(220_000)}${endRows}`)
    await holdReads(page)
    await openOutput(page)
    const scroll = page.getByTestId('output-scroll')
    const cursors = () =>
      scroll.locator('[data-from]').evaluateAll((spans) => spans.map((span) => span.getAttribute('data-from')))
    const foot = () => scroll.evaluate((element) => element.scrollHeight - element.clientHeight - element.scrollTop)

    // Each read is answered as it arrives. Where the host's reads are answered, a read that the view
    // makes after its fill has ended shows in the pages it holds, not only in a count.
    let answered = 0
    const settle = async () => {
      for (let round = 0; round < 3; round += 1) {
        const arrived = await heldCount(page)
        for (; answered < arrived; answered += 1) await answerRead(page, answered)
        await afterFrames(page)
      }
    }
    await expect
      .poll(async () => {
        await settle()
        return (await cursors()).length
      })
      .toBe(8)
    await settle()
    const full = await cursors()
    expect(full).toHaveLength(8)
    await expect(scroll).toContainText('end row 11')
    expect(Math.abs(await foot())).toBeLessThan(2)

    // The pane shrinks under the text, and grows past it, again and again; the newest row stands at
    // the foot after each change, every page is still there, and the pane still follows.
    for (const height of ['200px', '400px', '240px', '400px']) {
      await scroll.evaluate((element, each) => {
        element.style.maxHeight = each
      }, height)
      await settle()
      expect(await cursors()).toEqual(full)
      await expect(scroll).toHaveAttribute('data-following', 'true')
      expect(Math.abs(await foot())).toBeLessThan(2)
    }
  })

  test('reads the newest page again by itself when a scroll of a few pixels let it go, and follows', async ({ page }) => {
    await page.goto('/harness.html')
    await page.waitForSelector('.app-shell')
    // Rows of exactly 20 px in a pane of 400 px at most: the thirteen lines at the end fit it. The seven
    // older pages of the full window hold no rows, and the page at the end holds all twelve.
    await page.addStyleTag({ content: '.output-scroll { max-height: 400px; } .output-text { line-height: 20px; }' })
    const endRows = Array.from({ length: 12 }, (_, row) => `end row ${String(row).padStart(2, '0')}\r\n`).join('')
    await write(page, `${REPAINT.repeat(220_000)}${endRows}`)
    await holdReads(page)
    await openOutput(page)
    const scroll = page.getByTestId('output-scroll')
    const cursors = () =>
      scroll.locator('[data-from]').evaluateAll((spans) => spans.map((span) => span.getAttribute('data-from')))
    const foot = () => scroll.evaluate((element) => element.scrollHeight - element.clientHeight - element.scrollTop)

    // Each read is answered as it arrives, and the frames that follow let its scroll events be sent.
    let answered = 0
    const settle = async () => {
      for (let round = 0; round < 3; round += 1) {
        const arrived = await heldCount(page)
        for (; answered < arrived; answered += 1) await answerRead(page, answered)
        await afterFrames(page)
      }
    }
    await expect
      .poll(async () => {
        await settle()
        return (await cursors()).length
      })
      .toBe(8)
    await settle()
    const full = await cursors()
    await expect(scroll).toContainText('end row 11')

    // The pane is 200 px high: the text is over it by a little, and the window follows.
    await scroll.evaluate((element) => {
      element.style.maxHeight = '200px'
    })
    await settle()
    const over = await scroll.evaluate((element) => element.scrollHeight - element.clientHeight)
    expect(over).toBeGreaterThan(0)
    expect(over).toBeLessThan(120)
    await expect(scroll).toHaveAttribute('data-following', 'true')
    expect(Math.abs(await foot())).toBeLessThan(2)

    // The reader scrolls up a few pixels. The page before the window holds no rows, and the page at
    // the end, which holds them all, goes to make room for it; the text then fits the pane, and no
    // scroll event can come. The pane reads that page again by itself, and follows.
    await scroll.evaluate((element) => {
      element.scrollTop -= 8
    })
    await expect
      .poll(async () => {
        await settle()
        return await cursors()
      })
      .toEqual(full)
    await expect(scroll).toContainText('end row 11')
    await expect(scroll).toHaveAttribute('data-following', 'true')
    expect(Math.abs(await foot())).toBeLessThan(2)
  })

  test('keeps the line being read in place when an older page that ends inside a line comes in', async ({ page }) => {
    await page.goto('/harness.html')
    await page.waitForSelector('.app-shell')
    // Forty characters to a row, exactly: a line that a page edge joins is wrapped anew.
    await page.addStyleTag({ content: '.output-text { inline-size: 40.5ch; }' })
    // The older page ends with a line of 79 characters, which is a row and 39 characters over; the
    // page at the end begins with the rest of that line, a row of 40 characters. Joined, the 40
    // take the one place left in the row of 39 and then a row of 39.
    const before = `${`${'z'.repeat(39)}\n`.repeat(1700)}${'A'.repeat(79)}`
    const end = `${'B'.repeat(40)}\nMARKER\n${`${'f'.repeat(39)}\n`.repeat(1637)}${'f'.repeat(8)}`
    expect(before.length).toBe(68_079)
    expect(end.length).toBe(65_536)
    await write(page, `${before}${end}`)
    await openOutput(page)
    const scroll = page.getByTestId('output-scroll')
    await expect(scroll).toContainText('MARKER')
    await expect(scroll).toHaveAttribute('data-following', 'true')

    /** How far the top of the word MARKER is from the top of the view. */
    const place = () =>
      scroll.evaluate((element) => {
        const walker = document.createTreeWalker(element, NodeFilter.SHOW_TEXT)
        for (let node = walker.nextNode(); node !== null; node = walker.nextNode()) {
          const at = node.textContent?.indexOf('MARKER') ?? -1
          if (at < 0) continue
          const range = document.createRange()
          range.setStart(node, at)
          range.setEnd(node, at + 1)
          return range.getBoundingClientRect().top - (element.getBoundingClientRect().top + element.clientTop)
        }
        return null
      })
    /**
     * The rows that the page at the end takes: the fragments of its text. It is the last page that
     * the view holds, whatever cursor the host gave it, since the host's output starts where what it
     * held before this case went.
     */
    const rows = () =>
      scroll.evaluate((element) => {
        const pages = element.querySelectorAll<HTMLElement>('[data-from]')
        return pages.item(pages.length - 1).getClientRects().length
      })

    // The read that the scroll asks for is held until the line's place has been measured.
    await holdReads(page)
    const start = await place()
    await scroll.evaluate((element, by) => {
      element.scrollTop += by
    }, start ?? 0)
    const placed = await place()
    expect(Math.abs(placed ?? Number.POSITIVE_INFINITY)).toBeLessThan(1)
    const rowsBefore = await rows()
    await releaseReads(page)
    await expect(scroll.locator('[data-from]')).toHaveCount(2)
    // The line the edge joins is wrapped anew, as the case is built to make it. The window did not
    // begin at the start of the output, so the page at the end showed the text after its first line
    // and the line of 40 characters was not there; joined to the 79 before it, it takes two
    // fragments of the page, one character in the row of 39 and then a row of 39. The line being
    // read has not moved.
    await expect.poll(rows).toBe(rowsBefore + 2)
    const after = await place()
    expect(Math.abs((after ?? Number.POSITIVE_INFINITY) - (placed ?? 0))).toBeLessThanOrEqual(1)
    await page.screenshot({ path: screenshotPath(`scrollback-output-place-${test.info().project.name}`) })
  })

  test('keeps the place the reader had after the older page came in, through a change of view and back', async ({
    page
  }) => {
    await page.goto('/harness.html')
    await page.waitForSelector('.app-shell')
    await page.addStyleTag({ content: '.output-text { inline-size: 40.5ch; }' })
    const before = `${`${'z'.repeat(39)}\n`.repeat(1700)}${'A'.repeat(79)}`
    await write(page, `${before}${MARKER_PAGE}`)
    await openOutput(page)
    const scroll = page.getByTestId('output-scroll')
    await expect(scroll).toContainText('MARKER')
    // Put MARKER at the top of the view, and read the page above it.
    await scroll.evaluate((element, by) => {
      element.scrollTop += by
    }, (await markerPlace(scroll)) ?? 0)
    await expect(scroll.locator('[data-from]')).toHaveCount(2)
    const restored = await markerPlace(scroll)
    expect(Math.abs(restored ?? Number.POSITIVE_INFINITY)).toBeLessThan(2)
    // To the conversation and back: the place that the view saved is the one after the restore, so
    // MARKER stands where it stood, and not a row or more lower.
    await page.getByRole('tab', { name: 'Conversation' }).click()
    await page.getByTestId('conversation').waitFor()
    await page.getByRole('tab', { name: 'Output' }).click()
    await expect(scroll).toContainText('MARKER')
    await expect
      .poll(async () => Math.abs(((await markerPlace(scroll)) ?? Number.POSITIVE_INFINITY) - (restored ?? 0)))
      .toBeLessThanOrEqual(1)
  })

  test('keeps the place of a line when the rows above it have two glyph heights', async ({ page }) => {
    await page.goto('/harness.html')
    await page.waitForSelector('.app-shell')
    await page.addStyleTag({ content: '.output-text { inline-size: 40.5ch; }' })
    // Every seventh line of the older page is a row of emoji, which most fonts draw taller than the
    // text around it; the text above the line being read is of mixed heights.
    const rows = Array.from({ length: 1900 }, (_, row) => (row % 7 === 0 ? '😀'.repeat(12) : 'z'.repeat(39)))
    const before = `${rows.join('\n')}\n${'A'.repeat(79)}`
    expect(new TextEncoder().encode(before).length).toBeGreaterThan(65_536)
    await write(page, `${before}${MARKER_PAGE}`)
    await openOutput(page)
    const scroll = page.getByTestId('output-scroll')
    await expect(scroll).toContainText('MARKER')
    await holdReads(page)
    await scroll.evaluate((element, by) => {
      element.scrollTop += by
    }, (await markerPlace(scroll)) ?? 0)
    const placed = await markerPlace(scroll)
    expect(Math.abs(placed ?? Number.POSITIVE_INFINITY)).toBeLessThan(2)
    await releaseReads(page)
    await expect(scroll.locator('[data-from]')).toHaveCount(2)
    // The older page is above MARKER now, and the line has not moved.
    await expect
      .poll(async () => Math.abs(((await markerPlace(scroll)) ?? Number.POSITIVE_INFINITY) - (placed ?? 0)))
      .toBeLessThanOrEqual(1)
  })

  test('breaks no line at the edge of a page, inside a short line of known length', async ({ page }) => {
    await page.goto('/harness.html')
    await page.waitForSelector('.app-shell')
    // Lines of forty characters, and an output that ends 24 characters into one: 65,536 is 16 over a
    // multiple of forty, so the page at the end begins 8 characters into a line, and the older page
    // ends there. The edge is inside a line that fits a row, whatever the width of the view.
    await write(page, `${`${'x'.repeat(39)}\n`.repeat(3000)}${'x'.repeat(24)}`)
    await openOutput(page)
    const scroll = page.getByTestId('output-scroll')
    const pages = scroll.locator('[data-from]')
    await expect(pages).toHaveCount(1)
    await scroll.evaluate((element) => {
      element.scrollTop = 0
    })
    await expect(pages).toHaveCount(2)
    const edge = await scroll.evaluate((element) => {
      const [first, second] = Array.from(element.querySelectorAll<HTMLElement>('[data-from]'))
      const ends = first?.getClientRects() ?? []
      const begins = second?.getClientRects() ?? []
      const last = ends[ends.length - 1]
      const next = begins[0]
      return {
        top: last === undefined || next === undefined ? null : Math.abs(last.top - next.top),
        olderEnd: (first?.textContent ?? '').slice(-9),
        newerStart: (second?.textContent ?? '').slice(0, 33)
      }
    })
    // The older page ends with the 8 characters of the line, and the page at the end has the other 31.
    expect(edge.olderEnd).toBe(`\n${'x'.repeat(8)}`)
    expect(edge.newerStart).toBe(`${'x'.repeat(31)}\n${'x'.repeat(1)}`)
    expect(edge.top).not.toBeNull()
    expect(edge.top ?? Number.POSITIVE_INFINITY).toBeLessThan(2)
    await page.screenshot({ path: screenshotPath(`scrollback-output-edge-${test.info().project.name}`) })
  })

  test('stands a short text at the foot of the pane on a phone', async ({ page }) => {
    await page.setViewportSize({ width: 390, height: 844 })
    await page.goto(`/harness.html?surface=ios&session=${MAIN}`)
    await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'terminal')
    await write(page, 'one\r\ntwo\r\nthree\r\n')
    await page.getByRole('tab', { name: 'Output', exact: true }).click()
    const scroll = page.getByTestId('output-scroll')
    await expect(scroll).toContainText('three')
    // The pane has a height of its own and the text is a few rows: the text stands at its foot, as
    // a terminal's newest lines do, so that an older page comes in above it.
    const place = await scroll.evaluate((element) => {
      const text = element.querySelector('.output-text')
      if (text === null) return null
      const style = getComputedStyle(element)
      const box = element.getBoundingClientRect()
      const floor = box.bottom - parseFloat(style.borderBottomWidth) - parseFloat(style.paddingBottom)
      const rect = text.getBoundingClientRect()
      return { foot: floor - rect.bottom, above: rect.top - box.top, overflow: element.scrollHeight - element.clientHeight }
    })
    expect(place).not.toBeNull()
    expect(Math.abs(place?.foot ?? Number.POSITIVE_INFINITY)).toBeLessThan(2)
    expect(place?.above ?? 0).toBeGreaterThan(100)
    expect(place?.overflow ?? 1).toBe(0)
    await page.screenshot({ path: screenshotPath(`scrollback-output-foot-${test.info().project.name}`) })
  })
})
