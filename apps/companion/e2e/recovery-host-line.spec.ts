/**
 * The lines that say which host holds an archive back, in a real browser engine: the three
 * sentences with the way that exists beneath each, a long host name that wraps and is never cut, and
 * a mark that a line breaks between its groups and never inside one. Each case runs at a phone's
 * width and a desktop's, at the ordinary text size and the largest, in the light colour scheme and
 * the dark. The backend is the scripted host the harness serves.
 *
 * The recovery section is the desktop shell's, and a window as narrow as a phone's has no sidebar, so
 * the narrow cases open the account sheet at the desktop's width and then narrow the window. The text
 * size is the factor the system gives the page, set before the page loads, and the face is as wide
 * as the Linux runner draws with, so that a layout that holds here holds there.
 *
 * Every screenshot goes under the test artefact directory, named for the case and the engine.
 */

import { expect, test, type Locator, type Page } from './page-errors'

import { screenshotPath } from './evidence'
import { brokenWords, overrunning } from './layout'

const SIGNED_IN = {
  state: 'signed_in',
  email: 'sam@example.com',
  name: null,
  usage_readable: false,
  machines_readable: false,
  generation: 'aaaa',
  mark: 'ab'.repeat(32),
  outcome: null
} as const

/** The largest accessibility size's body text, 53 points, against 17 at the default setting. */
const LARGEST = 53 / 17

const MARK = '3fa9-1c07-b2e4-77ab'

const LONG_NAME =
  'studio-kitchen-workstation-with-a-very-long-name-that-has-to-wrap-and-must-never-be-cut'

/** The button of the archive whose host has the long name: its row is the longest of the list. */
const LONGEST = 'recovery-copy-1a2b3c4d-0000-4000-8000-000000000001'

/** The archives of the case: one of each sentence, a bundle's own hold, and one that is offered. */
const ARCHIVES = [
  {
    archive_id: '1a2b3c4d-0000-4000-8000-000000000001',
    generation: null,
    published_at_ms: null,
    withheld: 'held_back',
    held_generation: '3',
    checkpoint_generation: '18446744073709551615',
    host: { mark: MARK, name: LONG_NAME, listed: true },
    pairing: 'none'
  },
  {
    archive_id: '1a2b3c4d-0000-4000-8000-000000000002',
    generation: null,
    published_at_ms: null,
    withheld: 'disagree',
    held_generation: null,
    checkpoint_generation: '9',
    host: { mark: '77bc-db3b-2424-b1f2', name: null, listed: true },
    pairing: 'none'
  },
  {
    archive_id: '1a2b3c4d-0000-4000-8000-000000000003',
    generation: null,
    published_at_ms: null,
    withheld: 'host_contradicts',
    held_generation: null,
    checkpoint_generation: '9',
    host: { mark: '4885-5ba2-e7cf-e3f2', name: null, listed: false },
    pairing: 'none'
  },
  {
    archive_id: '1a2b3c4d-0000-4000-8000-000000000004',
    generation: null,
    published_at_ms: null,
    withheld: 'held_back',
    held_generation: '4',
    checkpoint_generation: '6',
    host: null,
    pairing: 'none'
  },
  {
    archive_id: '1a2b3c4d-0000-4000-8000-000000000005',
    generation: '5',
    published_at_ms: Date.UTC(2026, 9, 12),
    withheld: null,
    held_generation: null,
    checkpoint_generation: null,
    host: null,
    // The one offered archive: a host this device owns has not given a checkpoint for it yet.
    pairing: 'owed'
  }
] as const

function shot(name: string): string {
  return screenshotPath(`kr-companion-recovery-host-${name}-${test.info().project.name}`)
}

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
 * Sets the page's face to one as wide as the Linux runner draws with, from the page's first frame:
 * DejaVu Sans sets the same text about a tenth wider across a line than a phone's or a Mac's face.
 */
async function withWideFace(page: Page): Promise<void> {
  await page.addInitScript(() => {
    const css = ':root { --font-ui: Verdana, "DejaVu Sans", sans-serif !important; }'
    const apply = (): boolean => {
      const root = document.documentElement as HTMLElement | null
      if (root === null) return false
      const style = document.createElement('style')
      style.textContent = css
      root.append(style)
      return true
    }
    if (!apply()) {
      new MutationObserver((_, observer) => {
        if (apply()) observer.disconnect()
      }).observe(document, { childList: true })
    }
  })
}

/** Lets every animation of the page settle before a measure or a picture. */
async function settled(page: Page): Promise<void> {
  await page.evaluate(() =>
    Promise.all(document.getAnimations().map((each) => each.finished.catch(() => undefined)))
  )
}

/** Sets the window as tall as the element is, so that a picture shows the whole of it. */
async function tallEnoughFor(page: Page, element: Locator): Promise<void> {
  const view = page.viewportSize()
  const height = await element.evaluate((each) => each.getBoundingClientRect().height)
  if (view !== null) {
    await page.setViewportSize({ width: view.width, height: Math.ceil(height) + view.height })
    await settled(page)
  }
}

/**
 * Takes a picture of the whole of `element` in a window as tall as it is, and puts the window back to the size it had.
 * The picture needs the tall window; the steps after it do not, and in a window that tall every change of layout costs
 * the engine two to three times what it costs at the first size (a frame after a part opens takes about a second
 * there, on a quiet machine, and many times that on a slow one). A case that went on in the tall window spent its
 * time limit on those frames, so it goes on in the window it began in.
 */
async function pictureInTallWindow(page: Page, element: Locator, path: string): Promise<void> {
  const view = page.viewportSize()
  await tallEnoughFor(page, element)
  try {
    // At a device scale of 2 this list passes WebKit's 32,767-pixel picture limit: take it at the CSS scale.
    await element.screenshot({ path, scale: 'css' })
  } finally {
    if (view !== null) await page.setViewportSize(view)
  }
  await settled(page)
}

/**
 * What keeps the whole of `name` from being drawn by the line `line`, as a list of faults that is empty when
 * every character of it is on the page: the name is not one piece of the line's text, the line scrolls or
 * is clipped, a line of the name lies outside the line's box or the list, or a box that clips lies over it.
 */
function nameFaults(line: Locator, name: string): Promise<string[]> {
  return line.evaluate((each, wanted) => {
    const faults: string[] = []
    const walker = document.createTreeWalker(each, NodeFilter.SHOW_TEXT)
    let held: { node: Text; at: number } | null = null
    for (let node = walker.nextNode(); node !== null && held === null; node = walker.nextNode()) {
      const at = (node as Text).data.indexOf(wanted)
      if (at >= 0) held = { node: node as Text, at }
    }
    if (held === null) return ['the name is not one piece of the line']
    const range = document.createRange()
    range.setStart(held.node, held.at)
    range.setEnd(held.node, held.at + wanted.length)
    if (each.scrollWidth > each.clientWidth + 1) faults.push('the line scrolls sideways')
    if (each.scrollHeight > each.clientHeight + 1) faults.push('the line scrolls down')
    const list = each.closest('[data-testid="recovery-copies"]')?.getBoundingClientRect()
    const own = each.getBoundingClientRect()
    const clips = (value: string): boolean => value !== 'visible' && value !== 'auto' && value !== 'scroll'
    const rects = [...range.getClientRects()]
    if (rects.length === 0) faults.push('the name has no box')
    for (const rect of rects) {
      if (rect.left < own.left - 1 || rect.right > own.right + 1 || rect.bottom > own.bottom + 1) {
        faults.push('a line of the name lies outside the line')
      }
      if (list !== undefined && (rect.left < list.left - 1 || rect.right > list.right + 1)) {
        faults.push('a line of the name lies outside the list')
      }
      // Up to the first box that scrolls on an axis, what lies outside a box that clips is clipped; past
      // it, a scroller holds the name and what it holds is meant to lie outside the boxes above.
      let sideways = true
      let down = true
      for (let up = each.parentElement; up !== null; up = up.parentElement) {
        const style = getComputedStyle(up)
        const box = up.getBoundingClientRect()
        if (
          (sideways && clips(style.overflowX) && (rect.left < box.left - 1 || rect.right > box.right + 1)) ||
          (down && clips(style.overflowY) && (rect.top < box.top - 1 || rect.bottom > box.bottom + 1))
        ) {
          faults.push(`a ${up.tagName.toLowerCase()} that clips lies over the name`)
        }
        if (style.overflowX === 'auto' || style.overflowX === 'scroll') sideways = false
        if (style.overflowY === 'auto' || style.overflowY === 'scroll') down = false
      }
    }
    return [...new Set(faults)]
  }, name)
}

/**
 * Opens the harness signed in with recovery on and the archives above, opens the account sheet and
 * lists the offline copies, then sets the window to `width`. The recovery section belongs to the desktop
 * shell, whose sidebar, and so its way to the account, goes at a window as narrow as a phone's: the
 * sheet is opened at the desktop's width and the window is narrowed with the sheet open.
 */
async function atTheCopies(page: Page, width: number, largest: boolean, scheme: 'light' | 'dark') {
  await withWideFace(page)
  if (largest) await withSystemTextScale(page, LARGEST)
  await page.setViewportSize({ width: 1280, height: 900 })
  await page.emulateMedia({ colorScheme: scheme })
  await page.goto('/harness.html')
  await page.waitForSelector('.app-shell')
  await page.evaluate(
    ([account, archives]) => {
      window.krTestHost?.account.set(account)
      window.krTestHost?.recovery.set({ state: 'on', kept_at: 'reach.kala.to' })
      window.krTestHost?.recovery.setArchives(archives)
    },
    [SIGNED_IN, ARCHIVES] as const
  )
  await page.getByRole('button', { name: /^Account/ }).click()
  const sheet = page.getByRole('dialog', { name: 'Account' })
  await sheet.getByTestId('recovery-export-offline').click()
  const copies = sheet.getByTestId('recovery-copies')
  await expect(copies).toBeVisible()
  if (width !== 1280) await page.setViewportSize({ width, height: 900 })
  await settled(page)
  return { sheet, copies }
}

for (const width of [390, 1280]) {
  for (const largest of [false, true]) {
    for (const scheme of ['light', 'dark'] as const) {
      const size = largest ? 'largest' : 'default'
      test(`says which host holds an archive back at ${width}px, ${size} text, ${scheme}`, async ({
        page
      }) => {
        const { sheet, copies } = await atTheCopies(page, width, largest, scheme)

        // The picture is taken first, so that a case that fails leaves it behind. It needs the tall window;
        // the clicks and the checks below do not, and the window is back at its first size for them.
        await pictureInTallWindow(page, copies, shot(`${width}-${size}-${scheme}`))

        // The sentences are there, with the way beneath each of the three that a host causes.
        await expect(copies).toContainText(
          `the service offers generation 3, but ${LONG_NAME} (mark ${MARK}) reported generation 18446744073709551615`
        )
        await expect(copies).toContainText('reported another backup as generation 9')
        await expect(copies).toContainText('a host that this device no longer lists')
        await expect(copies.locator('.archive-way')).toHaveCount(3)

        // Each way is folded under its summary: open the three, one after the other and each shown open
        // before the next click, so that the checks below read them too.
        const ways = copies.locator('details')
        for (const [index, summary] of (await copies.locator('details > summary').all()).entries()) {
          await summary.click()
          await expect(ways.nth(index)).toHaveJSProperty('open', true)
        }
        await expect(copies.locator('details[open]')).toHaveCount(3)

        // No line gives a reason it must not: no second claimant, no advice to forget a host.
        await expect(copies).not.toContainText(
          /two claimants|second host that reports|forget|has lost/i
        )

        // Nothing is drawn past the screen, and no word that would fit the line it is on is cut by
        // one. The check runs on each line, each way and each summary, not on the list: a button stands
        // beside the text, so the text's column is narrower than the list, and a figure of twenty digits
        // may break inside a column that is narrower than it is.
        expect(await overrunning(page, '[data-testid="recovery-copies"]')).toEqual([])
        const cut = await brokenWords(
          page,
          '[data-testid="recovery-copies"] .account-lead, [data-testid="recovery-copies"] .archive-way, [data-testid="recovery-copies"] summary'
        )
        expect(cut, 'the words that a line cuts').toEqual([])

        // A mark breaks between its groups and never inside one: each group is on one line.
        const groups = await copies.locator('.host-mark-group').evaluateAll((nodes) =>
          nodes.map((node) => ({
            text: node.textContent,
            lines: new Set([...node.getClientRects()].map((rect) => Math.round(rect.top))).size
          }))
        )
        expect(groups.length).toBeGreaterThanOrEqual(12)
        for (const group of groups) {
          expect(group.text).toMatch(/^[0-9a-f]{4}$/)
          expect(group.lines).toBe(1)
        }

        // The long name wraps inside the line and is never cut: the row of the archive whose host has it
        // draws every character of the name, inside the list and inside every box that would clip it.
        const longest = copies.locator('li').filter({ has: page.getByTestId(LONGEST) })
        expect(await nameFaults(longest.locator('.account-lead'), LONG_NAME)).toEqual([])

        // A copy is offered only for the archive the service offers.
        await expect(
          sheet.getByTestId('recovery-copy-1a2b3c4d-0000-4000-8000-000000000005')
        ).toBeEnabled()
        for (const suffix of ['1', '2', '3', '4']) {
          await expect(
            sheet.getByTestId(`recovery-copy-1a2b3c4d-0000-4000-8000-00000000000${suffix}`)
          ).toBeDisabled()
        }

      })
    }
  }
}

/** An expectation that notes its failure and lets the case go on, so that a run that fails shows each one that failed. */
const soft = { expect: expect.configure({ soft: true }) }

/** The least width the list keeps at 390 points: the card holds back 24px at most on each side. */
const LEAST_LIST_WIDTH = 256

/** The most a row of the list may stand tall at 390 points, for the longest row and for every other. */
const ROW_CEILING = {
  default: { longest: 750, others: 380 },
  largest: { longest: 6500, others: 3200 }
} as const

interface Box {
  readonly left: number
  readonly right: number
  readonly top: number
  readonly bottom: number
  readonly width: number
}

interface Row {
  /** The test id of the row's button. */
  readonly id: string
  readonly height: number
  readonly words: Box | null
  readonly button: Box | null
  /**
   * The most a closed row needs: its line, its summary, its button, the gaps between them and its own
   * padding and borders. A row taller than this holds dead space.
   */
  readonly needs: number
}

/** The boxes of each row of the list, as the page draws them. */
async function rowsOf(copies: Locator): Promise<{ readonly width: number; readonly rows: Row[] }> {
  return copies.evaluate((list) => {
    const boxOf = (element: Element | null): Box | null => {
      if (element === null) return null
      const { left, right, top, bottom, width } = element.getBoundingClientRect()
      return { left, right, top, bottom, width }
    }
    const heightOf = (element: Element | null): number =>
      element === null ? 0 : element.getBoundingClientRect().height
    const px = (value: string): number => parseFloat(value) || 0
    return {
      width: list.getBoundingClientRect().width,
      rows: [...list.children].map((row) => {
        const button = row.querySelector('button')
        const words = row.querySelector('.device-words')
        const line = words?.querySelector(':scope > .account-lead') ?? null
        const summary = words?.querySelector('summary') ?? null
        const own = getComputedStyle(row)
        const between = words === null ? 0 : px(getComputedStyle(words).rowGap)
        const needs =
          heightOf(line) +
          (summary === null ? 0 : between + heightOf(summary)) +
          heightOf(button) +
          (words !== null && button !== null ? px(own.rowGap) : 0) +
          px(own.paddingTop) +
          px(own.paddingBottom) +
          px(own.borderTopWidth) +
          px(own.borderBottomWidth)
        return {
          id: button?.getAttribute('data-testid') ?? '',
          height: row.getBoundingClientRect().height,
          words: boxOf(words),
          button: boxOf(button),
          needs
        }
      })
    }
  })
}

/** A row that holds words and a button: every row of the list but the one that closes it. */
function hasWords(row: Row): row is Row & { readonly words: Box; readonly button: Box } {
  return row.words !== null && row.button !== null
}

for (const largest of [false, true]) {
  for (const scheme of ['light', 'dark'] as const) {
    const size = largest ? 'largest' : 'default'
    test(`gives the words of each copy the width of the list at 390px, ${size} text, ${scheme}`, async ({
      page
    }) => {
      const { copies } = await atTheCopies(page, 390, largest, scheme)
      const { width, rows } = await rowsOf(copies)

      // The words take the list's width and the button stands under them, at both sizes.
      const holding = rows.filter(hasWords)
      expect(holding).toHaveLength(6)
      for (const row of holding) {
        expect(row.words.width / width, `the share of the list that the words of ${row.id} take`).toBeGreaterThanOrEqual(0.9)
        expect(row.button.top, `the button of ${row.id} stands under its words`).toBeGreaterThanOrEqual(row.words.bottom - 1)
      }
    })

    test(`keeps the width of the copies list at 390px, ${size} text, ${scheme}`, async ({
      page
    }) => {
      const { copies } = await atTheCopies(page, 390, largest, scheme)
      const { width } = await rowsOf(copies)

      // The card's inset stops growing with the text, so the list keeps its width at the largest size.
      expect(width, 'the width of the list').toBeGreaterThanOrEqual(LEAST_LIST_WIDTH)
    })

    test(`keeps each row of the copies list within its height at 390px, ${size} text, ${scheme}`, async ({
      page
    }) => {
      const { copies } = await atTheCopies(page, 390, largest, scheme)
      const { rows } = await rowsOf(copies)
      expect(rows).toHaveLength(7)

      // Each row is held on its own, so that a run that fails shows every row that is too tall.
      for (const row of rows) {
        const ceiling = ROW_CEILING[size][row.id === LONGEST ? 'longest' : 'others']
        soft.expect(row.height, `the height of the row of ${row.id}`).toBeLessThanOrEqual(ceiling)
        // A closed row is no taller than what it holds: its line, its summary, its button, the gaps
        // between them and its own padding. A row that is taller holds dead space.
        soft.expect(row.height, `the dead space of the row of ${row.id}`).toBeLessThanOrEqual(row.needs + 2)
      }
    })
  }
}

/** The test id of the one offered archive's button. */
const OFFERED_COPY = 'recovery-copy-1a2b3c4d-0000-4000-8000-000000000005'

for (const largest of [false, true]) {
  const size = largest ? 'largest' : 'default'
  test(`says once, above the list, that no host has given a checkpoint yet, and says it of the copy saved, at 390px, ${size} text`, async ({
    page
  }) => {
    const { sheet, copies } = await atTheCopies(page, 390, largest, 'light')
    const viewport = page.viewportSize()
    expect(viewport).not.toBeNull()

    // Every offered archive is owed (there is one), so the note stands once, above the list.
    const note = sheet.getByTestId('recovery-standing')
    await expect(sheet.locator('[data-testid^="recovery-standing"]')).toHaveCount(1)
    await expect(note).toContainText('This device does not yet hold a backup checkpoint from a host it owns')
    await expect(note).toContainText('cannot tell whether the service offers an older backup of this archive than a host published')
    await note.scrollIntoViewIfNeeded()
    const above = await note.boundingBox()
    const list = await copies.boundingBox()
    expect(above).not.toBeNull()
    expect(list).not.toBeNull()
    expect(above!.y + above!.height, 'the note ends above the list').toBeLessThanOrEqual(list!.y + 1)
    expect(above!.x, 'the note starts inside the window').toBeGreaterThanOrEqual(0)
    expect(above!.x + above!.width, 'the note ends inside the window').toBeLessThanOrEqual(viewport!.width)
    // It is as large as the card's other warning: the same class, so the same size.
    await expect(note).toHaveClass(/account-note/)
    await note.screenshot({ path: shot(`standing-390-${size}`) })

    // The copy that is saved says what this device did not check, and not that it asks again.
    await copies.getByTestId(OFFERED_COPY).click()
    const said = sheet.getByTestId('recovery-said')
    await expect(said).toHaveText(
      "Offline copy saved. It opens only with the kit. This device holds no backup checkpoint from a host it owns for this archive, so it did not check the copy's generation against one."
    )
    await said.scrollIntoViewIfNeeded()
    const line = await said.boundingBox()
    expect(line).not.toBeNull()
    expect(line!.x, 'the line starts inside the window').toBeGreaterThanOrEqual(0)
    expect(line!.x + line!.width, 'the line ends inside the window').toBeLessThanOrEqual(viewport!.width)
    await said.screenshot({ path: shot(`saved-copy-390-${size}`) })
  })
}

for (const width of [390, 1280]) {
  for (const largest of [false, true]) {
    const size = largest ? 'largest' : 'default'
    test(`folds the way beneath an archive under a summary at ${width}px, ${size} text`, async ({
      page
    }) => {
      const { copies } = await atTheCopies(page, width, largest, 'light')
      // A person who asked for less motion sees none when a fold opens or closes.
      await page.emulateMedia({ reducedMotion: 'reduce' })
      const folds = copies.locator('details')
      await expect(folds).toHaveCount(3)
      const bundle = copies.getByTestId('recovery-copy-bundle')

      // The animations that run on a fold or on anything it holds, a pseudo-element included. The page lets
      // nothing transition while the last input came from the keyboard, so a fold is held to this after a click.
      const animating = (fold: Locator): Promise<number> =>
        fold.evaluate(
          (each) =>
            document.getAnimations().filter((one) => {
              const target = (one.effect as KeyframeEffect | null)?.target
              return target !== null && target !== undefined && each.contains(target)
            }).length
        )

      for (let index = 0; index < 3; index += 1) {
        const fold = folds.nth(index)
        const summary = fold.locator('summary')
        const way = fold.locator('.archive-way')
        // The control that comes before the summary in the order of Tab: the bundle's own button for the first.
        const before = index === 0 ? bundle : folds.nth(index - 1).locator('summary')

        // The row's own button sets the target that every control of the row keeps.
        const target = await fold
          .locator('xpath=ancestor::li[1]')
          .getByRole('button', { name: 'Save a copy' })
          .evaluate((button) => parseFloat(getComputedStyle(button).minHeight))
        expect(target, 'the target of the row').toBeGreaterThanOrEqual(48)

        // Closed on arrival, with a label that names what it does and a control as high as the row's button.
        await expect(fold).toHaveJSProperty('open', false)
        await expect(summary).toHaveText('Restore on a host computer')
        await expect(way).toBeHidden()
        const bar = await summary.boundingBox()
        expect(bar?.height ?? 0, 'the height of the summary').toBeGreaterThanOrEqual(target)

        // Tab reaches the summary, which has the label for its name and a visible outline.
        await before.focus()
        await page.keyboard.press('Tab')
        await expect(summary).toBeFocused()
        await expect(summary).toHaveAccessibleName('Restore on a host computer')
        const outline = await summary.evaluate((each) => {
          const style = getComputedStyle(each)
          return { style: style.outlineStyle, width: parseFloat(style.outlineWidth) }
        })
        expect(outline.style, 'the outline of the focused summary').not.toBe('none')
        expect(outline.width, 'the width of the outline').toBeGreaterThanOrEqual(2)

        // Enter and Space each open the fold and close it.
        for (const key of ['Enter', 'Space']) {
          await page.keyboard.press(key)
          await expect(fold, `${key} opens the fold`).toHaveJSProperty('open', true)
          await expect(way).toBeVisible()
          await page.keyboard.press(key)
          await expect(fold, `${key} closes the fold`).toHaveJSProperty('open', false)
          await expect(way).toBeHidden()
        }

        // A click opens it with no animation, and the way then lies inside the list; a second click closes it.
        await summary.click()
        expect(await animating(fold), 'the animations after a click opens it').toBe(0)
        await expect(fold).toHaveJSProperty('open', true)
        await expect(way).toBeVisible()

        // The chevron is a square turned by 45 degrees, and a turned square reaches past its own
        // box by (sqrt 2 - 1) / 2 of its width: that corner is the open chevron's left tip. The margin before
        // it holds the tip inside the summary, clear of the focus outline that stands round the summary.
        const chevron = await summary.evaluate((each) => {
          const style = getComputedStyle(each, '::before')
          return { width: parseFloat(style.width), margin: parseFloat(style.marginInlineStart) }
        })
        expect(chevron.width, 'the width of the chevron').toBeGreaterThan(0)
        expect(chevron.margin, 'the margin before the open chevron').toBeGreaterThanOrEqual(
          (chevron.width * (Math.SQRT2 - 1)) / 2
        )

        const list = await copies.boundingBox()
        const lines = await way.boundingBox()
        expect(list).not.toBeNull()
        expect(lines).not.toBeNull()
        if (list !== null && lines !== null) {
          expect(lines.x).toBeGreaterThanOrEqual(list.x - 1)
          expect(lines.x + lines.width).toBeLessThanOrEqual(list.x + list.width + 1)
        }
        await summary.click()
        expect(await animating(fold), 'the animations after a click closes it').toBe(0)
        await expect(fold, 'a second click closes the fold').toHaveJSProperty('open', false)
        await expect(way).toBeHidden()
      }
    })
  }
}

test('keeps the button beside the words of each copy at 1280px, default text', async ({ page }) => {
  const { copies } = await atTheCopies(page, 1280, false, 'light')
  const { rows } = await rowsOf(copies)
  const holding = rows.filter(hasWords)
  expect(holding).toHaveLength(6)
  for (const row of holding) {
    expect(row.button.left, `the button of ${row.id} stands beside its words`).toBeGreaterThanOrEqual(row.words.right - 1)
    expect(row.button.top, `the button of ${row.id} stands on the first line of its words`).toBeLessThan(row.words.bottom)
  }
})

for (const largest of [false, true]) {
  for (const scheme of ['light', 'dark'] as const) {
    const size = largest ? 'largest' : 'default'
    test(`shows the mark of each paired host on the pairing row at 390px, ${size} text, ${scheme}`, async ({
      page
    }) => {
      await withWideFace(page)
      if (largest) await withSystemTextScale(page, LARGEST)
      await page.setViewportSize({ width: 390, height: 844 })
      await page.emulateMedia({ colorScheme: scheme })
      await page.goto('/harness.html?surface=ios&tab=hosts&scan=both')
      await expect(page.locator('.m-shell')).toBeVisible()
      // With no computer paired the pairing flow is the place, and it stays the place when a
      // computer pairs while it shows: the row under test is the flow's own list.
      await expect(page.getByRole('heading', { name: 'Pair another computer' })).toBeVisible()
      await page.evaluate(() => {
        window.krTestHost?.setPairing({
          hosts: [
            {
              reference: 'kitchen-reference',
              in_use: false,
              name: 'kitchen-pc',
              mark: '3fa9-1c07-b2e4-77ab',
              owner: true,
              authority: 'manage the host as an owner',
              grant_expires_at_ms: null,
              in_contact: true
            },
            {
              reference: 'kitchen-reference-2',
              in_use: false,
              name: 'kitchen-pc',
              mark: '77bc-db3b-2424-b1f2',
              owner: false,
              authority: 'view sessions',
              grant_expires_at_ms: null,
              in_contact: null
            }
          ]
        })
      })
      const list = page.getByTestId('paired-hosts')
      await expect(list.getByTestId('host-mark')).toHaveText([
        'Fingerprint 3fa9-1c07-b2e4-77ab',
        'Fingerprint 77bc-db3b-2424-b1f2'
      ])
      expect(await overrunning(page, '[data-testid="paired-hosts"]')).toEqual([])
      await settled(page)
      await tallEnoughFor(page, list)
      await list.screenshot({ path: shot(`pairing-row-390-${size}-${scheme}`) })
    })
  }
}
