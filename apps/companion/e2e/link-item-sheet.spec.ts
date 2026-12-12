/**
 * The sheet of a quiet item that asks the phone to open a link, through the real sheet in a page, with the
 * scripted host's stand-in for the commands: it opens no address and records the lines the page drew.
 * Open is guarded by the sheet's own guard. A press before the settle time opens nothing; a press with the
 * line of the host out of the room, or under the block that commits, opens nothing; one good press opens
 * once; a second press while an open runs opens nothing. At 320 points wide and the largest text, the
 * foot's controls are whole and reached.
 */

import { expect, test, type JSHandle, type Page } from './page-errors'

import { PRESENTATION_DEADLINE } from './bounds'
import { bringIntoView } from './answer-press'
import { defineSeenRoom, type SeenRoom } from './seen-room'
import { press } from './tap'
import type { LinkFacts } from '../src/host/port'

const SESSION_MAIN = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

/** A press this long after a movement lies inside the settle time (500 ms) with room to spare. */
const INSIDE = 100

/** A press this long after the last movement or refusal comes after the settle time with room to spare. */
const AFTER = 700

/** The largest accessibility size's body text, 53 points, against 17 at the default setting. */
const LARGEST = 53 / 17

/** What of the address the facts hold. */
const FACTS: Omit<LinkFacts, 'question_id'> = {
  session_id: SESSION_MAIN,
  environment_id: 'e1000000-0000-4000-8000-000000000001',
  revision: '2',
  expires_at_ms: String(Date.now() + 1_800_000),
  host: 'shop.example.com',
  domain_start: 5,
  domain_end: 16,
  port: null,
  path: '/inbox',
  drawn: 'shop.example.com/inbox'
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
 * Opens the phone's inbox at a size, raises one quiet item in the main session whose facts are `over` laid
 * on `FACTS`, and opens the sheet that holds it. Says the item's question.
 */
async function openLinkSheet(
  page: Page,
  size: { readonly width: number; readonly height: number },
  over: Partial<LinkFacts> = {}
): Promise<string> {
  await page.setViewportSize(size)
  await page.goto('/harness.html?surface=ios&tab=attention')
  const facts = { ...FACTS, ...over }
  const questionId = await page.evaluate(
    ({ session, given }) => {
      const host = window.krTestHost
      if (host === undefined) throw new Error('the host is not held')
      host.records.raiseQuietItem(session, 'link')
      const id = host.questions.raiseItem(session)
      host.linkItems.script(id, { outcome: 'facts', facts: { ...given, question_id: id } })
      return id
    },
    { session: SESSION_MAIN, given: facts }
  )
  const card = page.locator('[data-attention^="attention.quiet_item"]').first()
  await expect(card).toBeVisible({ timeout: 15_000 })
  await card.click()
  await expect(page.getByTestId('sheet')).toHaveAttribute('data-presentation', 'here', { timeout: PRESENTATION_DEADLINE })
  await expect(page.getByTestId('link-open')).toBeVisible()
  await defineSeenRoom(page)
  return questionId
}

/** The lines the stand-in was asked to open, and the items it was asked to end. */
const opened = (page: Page) => page.evaluate(() => window.krTestHost?.linkItems.opened.length ?? -1)
const dismissed = (page: Page) => page.evaluate(() => window.krTestHost?.linkItems.dismissed.length ?? -1)

const refusedLine = (page: Page) => page.getByTestId('needs-you-refused')

/** What the page recorded of the sheet's settle state, and of the presses on it, from the moment it was armed. */
interface SettleRecord {
  /** The state as the attribute reads now: 'true', 'false', or null where no sheet is drawn. */
  last: string | null
  /** Each change of the state since the record was armed, with the page's clock at the change. */
  readonly changes: { readonly settled: string | null; readonly at: number }[]
  /** The page's clock at the start of each pointer press since the record was armed. */
  readonly presses: number[]
}

/**
 * Arms, in the page, a record of the sheet's settle state and of the presses on the page. It is armed BEFORE
 * the change that is to start the time again. The state lasts for the settle time only (500 ms), which a round
 * trip of a loaded machine can outlast, so the page records it as it comes and the case reads the record, and
 * never watches for the state from outside once the change is made.
 */
async function recordSettling(page: Page): Promise<JSHandle<SettleRecord>> {
  return page.evaluateHandle(() => {
    const state = () => document.querySelector('[data-testid="needs-you-sheet"]')?.getAttribute('data-settled') ?? null
    const record: SettleRecord = { last: state(), changes: [], presses: [] }
    new MutationObserver(() => {
      const now = state()
      if (now === record.last) return
      record.last = now
      record.changes.push({ settled: now, at: performance.now() })
    }).observe(document.documentElement, {
      attributes: true,
      attributeFilter: ['data-settled'],
      childList: true,
      subtree: true
    })
    window.addEventListener(
      'pointerdown',
      (event) => {
        record.presses.push(event.timeStamp)
      },
      true
    )
    return record
  })
}

/**
 * Resolves as soon as the record shows that the sheet's answers stopped taking a press: the time that the
 * answers stand still ran again after the record was armed. The record is polled and not the state. A failure
 * shows the record, the state now and whether the page is visible, so that a change that never came is told
 * from one that came and was not read.
 */
async function untilUnsettled(record: JSHandle<SettleRecord>): Promise<void> {
  const seen = () =>
    record.evaluate((each) => ({
      unsettled: each.changes.some((change) => change.settled === 'false'),
      changes: each.changes,
      now: each.last,
      visibility: document.visibilityState
    }))
  await expect
    .poll(seen, { message: 'the time that the answers stand still ran again', timeout: 10_000, intervals: [50] })
    .toMatchObject({ unsettled: true })
}

/** The record as text, for the message of a case: when the state changed and when each press began. */
const told = async (record: JSHandle<SettleRecord>): Promise<string> => JSON.stringify(await record.jsonValue())

/**
 * Resolves in the page once the window stands at `height` and the page's measures have stood still for three
 * frames in a row: the heights of the window and of the visual viewport, the sheet's room, the block's height
 * and the form that the sheet has taken. The page takes a new height in the frames after the change (the
 * resize, the observers of the sheet's parts, the form decided again), so a read made after a fixed sleep may
 * be a read of the height before when the machine is loaded; a read made after the page has stood still is
 * of the height asked for.
 */
async function untilHeightTaken(page: Page, height: number): Promise<void> {
  await page.evaluate(
    (target) =>
      new Promise<void>((resolve) => {
        let last = ''
        let still = 0
        const frame = () => {
          const sheet = document.querySelector('.sheet')
          const body = document.querySelector('[data-testid="needs-you-sheet"]')
          const block = document.querySelector('.dialog-footer')
          const now = JSON.stringify([
            window.innerHeight,
            window.visualViewport?.height ?? null,
            sheet === null ? null : getComputedStyle(sheet).maxHeight,
            body?.getAttribute('data-fit') ?? null,
            block?.getBoundingClientRect().height ?? null
          ])
          still = window.innerHeight === target && now === last ? still + 1 : 0
          last = now
          if (still >= 3) resolve()
          else requestAnimationFrame(frame)
        }
        requestAnimationFrame(frame)
      }),
    height
  )
}

test('a press before the settle time opens nothing, and one good press opens once', async ({ page }) => {
  await openLinkSheet(page, { width: 390, height: 844 })
  await expect(page.getByTestId('needs-you-sheet')).toHaveAttribute('data-settled', 'true')
  const settling = await recordSettling(page)
  // A turn of the phone starts the time again, however long the sheet has stood: a press inside it opens
  // nothing and says why.
  await page.evaluate(() => {
    window.dispatchEvent(new Event('resize'))
  })
  await untilUnsettled(settling)
  await page.waitForTimeout(INSIDE)
  expect(await press(page, page.getByTestId('link-open')), 'the press is a pointer’s').toBe(true)
  await expect(refusedLine(page)).toBeVisible()
  await expect(refusedLine(page)).toContainText(/Nothing opened/)
  expect(await opened(page), 'a press inside the time opened nothing').toBe(0)
  // A refused press starts the clock again: a press well after it commits, once.
  await page.waitForTimeout(AFTER)
  expect(await press(page, page.getByTestId('link-open'))).toBe(true)
  await expect.poll(() => opened(page), { message: 'a press after the time opens the line once' }).toBe(1)
  const lines = await page.evaluate(() => window.krTestHost?.linkItems.opened.map((each) => each.drawn) ?? [])
  expect(lines, 'the line that was opened is the line the page drew').toEqual(['shop.example.com/inbox'])
  await expect(page.getByTestId('needs-you-ended')).toContainText('Opened.')
  expect(await dismissed(page), 'an open is no dismissal').toBe(0)
})

test('a press when the facts arrive again inside the time opens nothing', async ({ page }) => {
  const id = await openLinkSheet(page, { width: 390, height: 844 })
  await expect(page.getByTestId('needs-you-sheet')).toHaveAttribute('data-settled', 'true')
  const settling = await recordSettling(page)
  // The item is revised on the computer: the next read lists a new revision and the facts are read again.
  await page.evaluate(
    ({ question, given }) => {
      const host = window.krTestHost
      if (host === undefined) throw new Error('the host is not held')
      host.questions.revise(question, { question: 'A program opened a link, again.' })
      host.linkItems.script(question, { outcome: 'facts', facts: { ...given, question_id: question, revision: '3' } })
    },
    { question: id, given: { ...FACTS } }
  )
  await untilUnsettled(settling)
  expect(await press(page, page.getByTestId('link-open'))).toBe(true)
  expect(await opened(page), `a press just after the facts arrive opens nothing: ${await told(settling)}`).toBe(0)
  await page.waitForTimeout(AFTER)
  expect(await press(page, page.getByTestId('link-open'))).toBe(true)
  await expect.poll(() => opened(page)).toBe(1)
})

test('a press just after the application returns to the foreground opens nothing', async ({ page }) => {
  await openLinkSheet(page, { width: 390, height: 844 })
  await expect(page.getByTestId('needs-you-sheet')).toHaveAttribute('data-settled', 'true')
  const settling = await recordSettling(page)
  // The page is hidden and shown again, as the application is when the person comes back from a browser.
  await page.evaluate(() => {
    document.dispatchEvent(new Event('visibilitychange'))
  })
  await untilUnsettled(settling)
  expect(await press(page, page.getByTestId('link-open'))).toBe(true)
  expect(await opened(page), `a press just after the return opens nothing: ${await told(settling)}`).toBe(0)
  await page.waitForTimeout(AFTER)
  expect(await press(page, page.getByTestId('link-open'))).toBe(true)
  await expect.poll(() => opened(page)).toBe(1)
})

test('a press with the line of the host out of view opens nothing', async ({ page }) => {
  // A path so long that the sheet scrolls and Open, at the end of it, lies far from the host.
  const path = `/${'x'.repeat(600)}`
  await openLinkSheet(page, { width: 390, height: 560 }, { path, drawn: `shop.example.com${path}` })
  const open = page.getByTestId('link-open')
  const host = page.getByTestId('link-host')
  const whole = (item: ReturnType<Page['getByTestId']>) =>
    item.evaluate((node) => (window as unknown as { seen: SeenRoom }).seen.whole(node))
  // The sheet is scrolled by a wheel over it, as a person scrolls, until Open is whole in the room and the
  // line of the host is not: whichever form the sheet takes, the foot's Open stands in view at the end.
  const box = await page.locator('.sheet').boundingBox()
  if (box === null) throw new Error('the sheet has no box')
  await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2)
  for (let step = 0; step < 40 && !((await whole(open)) && !(await whole(host))); step += 1) {
    await page.mouse.wheel(0, 160)
    await page.waitForTimeout(60)
  }
  await page.waitForTimeout(AFTER)
  await expect(page.getByTestId('needs-you-sheet')).toHaveAttribute('data-settled', 'true')
  expect(await whole(open), 'Open is whole in the room').toBe(true)
  expect(await whole(host), 'the line of the host is not whole in the room').toBe(false)
  expect(await press(page, open), 'a pointer made the press').toBe(true)
  await expect(refusedLine(page), 'the press says why nothing opened').toBeVisible()
  await expect(refusedLine(page)).toContainText(/Nothing opened|no room to open|Turn the phone/)
  expect(await opened(page), 'a press with the host out of view opened nothing').toBe(0)
})

test('a press with the domain of the host under the block that commits opens nothing', async ({ page }) => {
  // A path so long that the sheet scrolls, so that the block that commits sticks over what goes by under it.
  const path = `/${'x'.repeat(600)}`
  await openLinkSheet(page, { width: 390, height: 560 }, { path, drawn: `shop.example.com${path}` })
  const open = page.getByTestId('link-open')
  const host = page.getByTestId('link-host')
  await page.waitForTimeout(AFTER)
  // The host is moved down by padding above it until its line, with the domain, stands under the block's top
  // and above the sheet's lower edge: the sheet's own rectangle holds it, the block covers it.
  await page.evaluate(() => {
    const block = document.querySelector('.dialog-footer')
    const item = document.querySelector<HTMLElement>('[data-testid="link-item"]')
    const line = document.querySelector('[data-testid="link-host"]')
    if (block === null || item === null || line === null) throw new Error('the sheet is not drawn')
    const by = block.getBoundingClientRect().top + 4 - line.getBoundingClientRect().top
    const was = Number.parseFloat(getComputedStyle(item).paddingTop) || 0
    item.style.paddingTop = `${String(was + by)}px`
  })
  await page.waitForTimeout(AFTER)
  await expect(page.getByTestId('needs-you-sheet')).toHaveAttribute('data-settled', 'true')
  const standing = await page.evaluate(() => {
    const block = document.querySelector('.dialog-footer')
    const sheet = document.querySelector('.sheet')
    const domain = document.querySelector('[data-testid="link-domain"]')
    if (block === null || sheet === null || domain === null) throw new Error('the sheet is not drawn')
    const at = domain.getBoundingClientRect()
    const box = sheet.getBoundingClientRect()
    return {
      sticky: getComputedStyle(block).position === 'sticky',
      underTheBlock: at.top >= block.getBoundingClientRect().top - 1,
      inTheSheet: at.top >= box.top && at.bottom <= box.top + sheet.clientTop + sheet.clientHeight + 1
    }
  })
  expect(standing, 'the domain stands inside the sheet’s rectangle and under the block that sticks over it').toEqual({
    sticky: true,
    underTheBlock: true,
    inTheSheet: true
  })
  const whole = (item: ReturnType<Page['getByTestId']>) =>
    item.evaluate((node) => (window as unknown as { seen: SeenRoom }).seen.whole(node))
  expect(await whole(host), 'the host is not whole above the block').toBe(false)
  expect(await whole(open), 'Open is whole in the block').toBe(true)
  expect(await press(page, open), 'a pointer made the press').toBe(true)
  await expect(refusedLine(page), 'the press says why nothing opened').toBeVisible()
  expect(await opened(page), 'a press with the domain under the block opened nothing').toBe(0)
  // The refusal brought the lines of the host above the block, and the press after the time opens the line.
  await expect.poll(() => whole(host), { message: 'the lines of the host are above the block now' }).toBe(true)
  await page.waitForTimeout(AFTER)
  expect(await press(page, open)).toBe(true)
  await expect.poll(() => opened(page), { message: 'a press with the host above the block opens it once' }).toBe(1)
})

/**
 * What the sheet's form rests on and where its parts stand, read in the page with the sheet scrolled to its top.
 * The host is read by the frame of its element, as the press guard reads it.
 */
const measureFit = (page: Page) =>
  page.evaluate(() => {
    const sheet = document.querySelector<HTMLElement>('.sheet')
    const body = document.querySelector('[data-testid="needs-you-sheet"]')
    const block = document.querySelector<HTMLElement>('.dialog-footer')
    const line = document.querySelector('[data-testid="link-host"]')
    if (sheet === null || body === null || block === null || line === null) throw new Error('the sheet is not drawn')
    sheet.scrollTop = 0
    const hostBottom = line.getBoundingClientRect().bottom
    return {
      fit: body.getAttribute('data-fit') ?? '',
      screen: window.innerHeight,
      room: Number.parseFloat(getComputedStyle(sheet).maxHeight),
      above: hostBottom - sheet.getBoundingClientRect().top,
      block: block.offsetHeight,
      hostBottom,
      blockTop: block.getBoundingClientRect().top
    }
  })

/**
 * Opens the sheet of a host of many lines, its domain at the end of the last, and says the screen's height at
 * which the room is exactly what the host above the block and the block need, in this engine. How many lines the
 * host takes, and so that height, depends on the face that the engine draws the host in.
 */
async function openLongHost(page: Page): Promise<number> {
  const label = (letter: string) => letter.repeat(60)
  const host = `${label('a')}.${label('b')}.${label('c')}.example.com`
  await openLinkSheet(
    page,
    { width: 390, height: 700 },
    { host, domain_start: host.length - 'example.com'.length, domain_end: host.length, drawn: `${host}/inbox` }
  )
  await page.waitForTimeout(AFTER)
  const resting = await measureFit(page)
  const need = resting.above + resting.block
  const share = resting.room / resting.screen
  expect(
    Number.isFinite(need) && Number.isFinite(share) && share > 0,
    `the sheet's measures are numbers: ${JSON.stringify(resting)}`
  ).toBe(true)
  return need / share
}

test('the block that commits is never left over the lines of a host that the sheet takes its form for', async ({ page }) => {
  // The heights run through the line where the room holds the host above the block and the block. Wherever the
  // block stands at the sheet's lower edge the whole host is above it; where the room holds both with some to
  // spare the sheet takes that form, and where it does not hold both the block is the last part of the scroll.
  // The figures of every height are in the failure's message.
  const threshold = await openLongHost(page)
  const forms = new Set<string>()
  const ran: string[] = []
  for (let height = Math.ceil((threshold + 80) / 10) * 10; height >= Math.max(300, threshold - 80); height -= 10) {
    await page.setViewportSize({ width: 390, height })
    await untilHeightTaken(page, height)
    const state = await measureFit(page)
    const spare = state.room - (state.above + state.block)
    ran.push(`${String(height)}:${state.fit}:${spare.toFixed(0)}`)
    forms.add(state.fit)
    const where = `at ${String(height)} points high, with ${spare.toFixed(1)} points of room left over: ${JSON.stringify(state)}`
    if (state.fit === 'fits') {
      // The check allows two points: the fit's own tolerance is a point, a height that is rounded may add a half
      // of one, and half a point is to spare.
      expect(
        state.hostBottom <= state.blockTop + 2,
        `the block stays at the sheet's lower edge and the whole host is above it, ${where}`
      ).toBe(true)
    }
    if (spare >= 20) expect(state.fit, `the room holds the host above the block and the block, ${where}`).toBe('fits')
    if (spare <= -20) expect(state.fit, `the room holds not both, ${where}`).toBe('scrolls')
  }
  expect([...forms].sort(), `the heights run through both forms (height, form, room left over: ${ran.join(' ')})`).toEqual([
    'fits',
    'scrolls'
  ])
})

test('the sheet never takes the form that fits at a height where the guard finds the host under the block', async ({
  page
}) => {
  // The fit and the press guard read the host by one frame, the element's. The glyphs of the last line end above
  // that frame by what a line of 1.3 leaves under them, so a fit that read the glyphs would take the fitting
  // form for a height where the guard finds the host's frame under the block. Every whole point of height in
  // a band around the line is run, and wherever the sheet takes the fitting form the host's frame ends above the
  // block's top, within the guard's tolerance of a point and a half of one more that the block's rounded height
  // may add.
  const threshold = await openLongHost(page)
  const forms = new Set<string>()
  const ran: string[] = []
  for (let height = Math.floor(threshold) - 6; height <= Math.ceil(threshold) + 6; height += 1) {
    await page.setViewportSize({ width: 390, height })
    await untilHeightTaken(page, height)
    const state = await measureFit(page)
    const clear = state.blockTop - state.hostBottom
    ran.push(`${String(height)}:${state.fit}:${clear.toFixed(1)}`)
    forms.add(state.fit)
    if (state.fit === 'fits') {
      expect(
        clear >= -1.5,
        `at ${String(height)} points high the host's frame ends ${(-clear).toFixed(1)} points under the block's top: ${JSON.stringify(state)}`
      ).toBe(true)
    }
  }
  expect([...forms].sort(), `the band holds both forms (height, form, points between host and block: ${ran.join(' ')})`).toEqual([
    'fits',
    'scrolls'
  ])
})

test('a second press while an open runs opens nothing', async ({ page }) => {
  await openLinkSheet(page, { width: 390, height: 844 })
  await expect(page.getByTestId('needs-you-sheet')).toHaveAttribute('data-settled', 'true')
  await page.waitForTimeout(AFTER)
  // Two activations in one task, as an assistive technology or a double tap can make them: the lock is set
  // before the first returns, so the second asks for nothing.
  await page.getByTestId('link-open').evaluate((node) => {
    const control = node as HTMLButtonElement
    control.click()
    control.click()
  })
  await expect.poll(() => opened(page)).toBe(1)
  await page.waitForTimeout(AFTER)
  expect(await opened(page), 'the item was opened once').toBe(1)
})

test('a phone with no default browser says so, keeps the item and offers Open again', async ({ page }) => {
  await openLinkSheet(page, { width: 390, height: 844 })
  await page.evaluate(() => {
    const host = window.krTestHost
    if (host === undefined) throw new Error('the host is not held')
    host.linkItems.answerNextOpen({ outcome: 'refused', refusal: { kind: 'no_browser' } })
  })
  await page.waitForTimeout(AFTER)
  expect(await press(page, page.getByTestId('link-open'))).toBe(true)
  await expect(page.getByTestId('link-said')).toContainText('This phone has no default browser.')
  expect(await opened(page), 'the refused open opened nothing').toBe(0)
  expect(await dismissed(page), 'the item is not ended').toBe(0)
  await expect(page.getByTestId('link-dismiss')).toBeVisible()
  await expect(page.getByTestId('link-open')).toBeVisible()
  // The person chose a browser and came back: the return starts the time again, and Open then opens once.
  await page.evaluate(() => {
    document.dispatchEvent(new Event('visibilitychange'))
  })
  await page.waitForTimeout(AFTER)
  expect(await press(page, page.getByTestId('link-open'))).toBe(true)
  await expect.poll(() => opened(page)).toBe(1)
})

test('Dismiss ends the item and opens nothing', async ({ page }) => {
  await openLinkSheet(page, { width: 390, height: 844 })
  await page.getByTestId('link-dismiss').click()
  await expect(page.getByTestId('needs-you-ended')).toContainText('Dismissed.')
  expect(await dismissed(page)).toBe(1)
  expect(await opened(page)).toBe(0)
})

test('an open, a dismissal and a view store nothing of the address', async ({ page }) => {
  await openLinkSheet(page, { width: 390, height: 844 })
  await page.waitForTimeout(AFTER)
  const stored = () =>
    page.evaluate(() => JSON.stringify([Object.entries(window.localStorage), Object.entries(window.sessionStorage)]))
  expect(await stored(), 'a view stores nothing of the address').not.toMatch(/shop\.example\.com|\/inbox/)
  // The computer's end of the item is not confirmed, so the card stays and the dismissal can be pressed.
  await page.evaluate(() => {
    const host = window.krTestHost
    if (host === undefined) throw new Error('the host is not held')
    host.linkItems.answerNextOpen({ outcome: 'opened', ended: false })
  })
  expect(await press(page, page.getByTestId('link-open'))).toBe(true)
  await expect.poll(() => opened(page)).toBe(1)
  expect(await stored(), 'an open stores nothing of the address').not.toMatch(/shop\.example\.com|\/inbox/)
  await page.getByTestId('link-dismiss').click()
  await expect(page.getByTestId('needs-you-ended')).toContainText('Dismissed.')
  expect(await dismissed(page), 'the dismissal ended the item').toBe(1)
  expect(await stored(), 'a dismissal stores nothing of the address').not.toMatch(/shop\.example\.com|\/inbox/)
})

test('at 320 points wide and the largest text the foot’s controls are whole and reached', async ({ page }) => {
  await withSystemTextScale(page, LARGEST)
  await openLinkSheet(page, { width: 320, height: 568 })
  const open = page.getByTestId('link-open')
  const dismiss = page.getByTestId('link-dismiss')
  await bringIntoView(page, open, { dismiss })
  const facts = await page.evaluate(
    ([first, second]) => {
      const { seen } = window as unknown as { seen: SeenRoom }
      const one = document.querySelector<HTMLElement>(first)
      const two = document.querySelector<HTMLElement>(second)
      if (one === null || two === null) throw new Error('the foot is not drawn')
      return {
        open: seen.whole(one) && seen.found(one),
        dismiss: seen.whole(two) && seen.found(two),
        wide: document.documentElement.scrollWidth <= window.innerWidth
      }
    },
    ['[data-testid="link-open"]', '[data-testid="link-dismiss"]'] as const
  )
  expect(facts, 'Open and Dismiss are whole in the room, a finger finds each, and nothing is wider than the screen').toEqual({
    open: true,
    dismiss: true,
    wide: true
  })
  // The host is drawn whole, wrapped, and never cut: its text is the host.
  await expect(page.getByTestId('link-host')).toHaveText('shop.example.com')
})
