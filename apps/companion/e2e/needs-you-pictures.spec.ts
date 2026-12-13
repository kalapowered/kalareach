/**
 * The phone's place "Needs you" and the sheets of its two requests, measured in a page: at 390 by 844
 * with the default text every answer stands in view in the sheet's foot with no scroll, and at 320 by
 * 720 with the largest text the sheet, one scroll, keeps its head's words and a line of the request in
 * view at its start and the safety sentence with every answer in view at its end. Each case keeps a
 * picture, in light and dark.
 */

import { expect, test, type Locator, type Page } from './page-errors'

import { pressIn, showAnswer } from './answer-press'
import { PRESENTATION_DEADLINE } from './bounds'
import { screenshotPath } from './evidence'
import { nameTheRequest } from './named-request'
import { defineSeenRoom, type SeenRoom } from './seen-room'

const SESSION_MAIN = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

/** The largest accessibility size's body text, 53 points, against 17 at the default setting. */
const LARGEST = 53 / 17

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

/** Opens the inbox and the sheet of the item that `rule` raised; `named` draws an approval with its pair. */
async function openSheet(
  page: Page,
  rule: 'attention.pending_approval' | 'attention.pending_input',
  named = false
): Promise<void> {
  await page.goto('/harness.html?surface=ios&tab=attention')
  if (named) await nameTheRequest(page)
  await page.locator(`[data-attention^="${rule}"]`).first().click()
  // The sheet arrives on a spring, and nothing is measured until it is at rest.
  await expect(page.getByTestId('sheet')).toHaveAttribute('data-presentation', 'here', {
    timeout: PRESENTATION_DEADLINE
  })
  await defineSeenRoom(page)
}

/** Scrolls the sheet's one scroll to its start or its end, as a finger does. */
const scrollSheet = (page: Page, where: 'start' | 'end') =>
  page.evaluate((to) => {
    const sheet = document.querySelector<HTMLElement>('.sheet')
    if (sheet === null) throw new Error('the sheet is not drawn')
    sheet.scrollTop = to === 'start' ? 0 : sheet.scrollHeight - sheet.clientHeight
  }, where)

/**
 * Where the sheet stands, and whether every control in the foot lies whole in the room that a person
 * sees where a finger at its centre finds it, and whether the request's first line does.
 */
const measured = (page: Page) =>
  page.evaluate(() => {
    const { seen } = window as unknown as { seen: SeenRoom }
    const sheet = document.querySelector<HTMLElement>('.sheet')?.getBoundingClientRect()
    if (sheet === undefined) throw new Error('the sheet is not drawn')
    const controls = Array.from(document.querySelectorAll<HTMLElement>('[data-testid="needs-you-foot"] button'))
    const heading = document.querySelector<HTMLElement>('[data-testid="approval"] h3, [data-testid="question-text"]')
    const firstOf = (): DOMRect | null => {
      if (heading === null) return null
      const range = document.createRange()
      range.selectNodeContents(heading)
      return range.getClientRects()[0] ?? null
    }
    // The summary's first line is brought into view by the sheet's one scroll, as a finger does.
    const before = firstOf()
    if (heading !== null && before !== null) {
      const view = seen.room(heading)
      if (before.top < view.top - 1 || before.bottom > view.bottom + 1) {
        const scroller = document.querySelector<HTMLElement>('.sheet')
        if (scroller !== null) scroller.scrollTop += (before.top + before.bottom) / 2 - (view.top + view.bottom) / 2
      }
    }
    const line = firstOf()
    return {
      sheetTop: sheet.top,
      sheetBottom: sheet.bottom,
      screen: window.innerHeight,
      // How many answers the foot draws: one that is absent leaves nothing to measure.
      count: controls.length,
      controlsOutside: controls
        .filter((each) => !(seen.whole(each) && seen.found(each)))
        .map((each) => each.textContent ?? ''),
      messageInView: heading !== null && line !== null && seen.inside(line, heading)
    }
  })

for (const scheme of ['light', 'dark'] as const) {
  test(`the place draws two cards and an agent's card, ${scheme}`, async ({ page }, info) => {
    await page.emulateMedia({ colorScheme: scheme })
    await page.setViewportSize({ width: 390, height: 844 })
    await page.goto('/harness.html?surface=ios&tab=attention')
    await page.evaluate((session) => {
      window.krTestHost?.records.raiseAgentWaiting(session, 'picture', 'Claude Code needs you')
    }, SESSION_MAIN)
    await page.evaluate(() => {
      document.dispatchEvent(new Event('visibilitychange'))
    })
    await expect(page.getByTestId('needs-you-agent-card')).toBeVisible()
    const strong = await page.evaluate(
      () =>
        document.querySelectorAll('.nu-card .btn-primary.nu-review').length === 1 &&
        document.querySelectorAll('.nu-card .btn.nu-tonal.nu-review').length === document.querySelectorAll('.nu-card').length - 1 &&
        document.querySelector('.nu-stack > li:first-child .btn-primary.nu-review') !== null
    )
    expect(strong, 'the first card has the one filled action and every other card a tonal one').toBe(true)
    await page.screenshot({ path: screenshotPath(`needs-you-place-${scheme}-${info.project.name}`) })
  })

  for (const [size, ratio] of [['default', 1], ['largest', LARGEST]] as const) {
    test(`the place draws an agent that waits and a finished turn as two cards, each with the way to its terminal, ${scheme}, ${size} text`, async ({ page }, info) => {
      await page.emulateMedia({ colorScheme: scheme })
      await withSystemTextScale(page, ratio)
      await page.setViewportSize({ width: 390, height: 844 })
      await page.goto('/harness.html?surface=ios&tab=attention')
      await page.locator('.nu-card').first().waitFor()
      // What the scripted host holds is set aside, so that these two are all that waits.
      await page.evaluate(() => {
        const records = window.krTestHost?.records
        if (records === undefined) throw new Error('the page holds no scripted host')
        window.krTestHost?.setConfirmations({ ceremony: 'touch_id', requests: [], hosts_known: true })
        const other = records.attentionItem('attention.command_failed').session_id
        if (other === null) throw new Error('the failed action names no session')
        for (const rule of [
          'attention.pending_approval',
          'attention.pending_input',
          'attention.command_failed',
          'attention.review_ready'
        ] as const) {
          const held = records.attentionItem(rule) as unknown as { rule: string }
          held.rule = 'attention.application_notice'
        }
        records.raiseAgentWaiting('8a7b6c50-22bb-4c3d-8e4f-000000000101', 'pair', 'Claude Code needs you')
        records.raiseFinishedTurn(other, 'pair', 'Codex finished a turn')
      })
      await page.evaluate(() => {
        document.dispatchEvent(new Event('visibilitychange'))
      })
      const waits = page.getByTestId('needs-you-agent-card')
      const done = page.getByTestId('needs-you-finished-card')
      await expect(waits).toBeVisible()
      await expect(done).toBeVisible()
      await expect(page.locator('[data-testid="needs-you-list"] .nu-card')).toHaveCount(2)
      await expect(waits.locator('.nu-title')).toHaveText('Claude Code needs you')
      await expect(done.locator('.nu-title')).toHaveText('Codex finished a turn')
      await expect(done.locator('.nu-wait')).toHaveText(/^\d+ (second|minute|hour|day)s? ago$/)
      // The agent that waits has the one way to its terminal. The finished turn has the same and, beside
      // it, a quiet Dismiss: a wait is not dismissed.
      await expect(waits.getByRole('button')).toHaveText(['Open terminal'])
      await expect(done.getByRole('button')).toHaveText(['Open terminal', 'Dismiss'])
      await expect(page.locator('[data-testid="needs-you-list"] button')).toHaveCount(3)
      await expect(done.locator('.btn-quiet')).toHaveCount(1)
      // The agent that waits comes first and has the one filled control; the finished turn's is tonal.
      await expect(page.locator('[data-testid="needs-you-list"] > li').first().getByTestId('needs-you-agent-card')).toBeVisible()
      await expect(waits.locator('.btn-primary')).toHaveCount(1)
      await expect(done.locator('.btn-primary')).toHaveCount(0)
      await expect(done.locator('.btn.nu-tonal')).toHaveCount(1)
      // The badge, its spoken name and the chip say two. Nothing says that nothing needs the person.
      await expect(page.locator('.m-tab-badge')).toHaveText('2')
      await expect(page.getByRole('button', { name: /^Needs you\s*, 2 waiting for you$/ })).toBeVisible()
      await expect(page.getByRole('button', { name: /^Needs you \(2\)$/ })).toBeVisible()
      await expect(page.getByTestId('needs-you-quiet')).toHaveCount(0)
      // Both cards and every control in them lie inside the screen, and the controls keep the touch size.
      for (const card of [waits, done]) {
        const box = await card.boundingBox()
        expect(box).not.toBeNull()
        expect(box?.x ?? -1).toBeGreaterThanOrEqual(0)
        expect((box?.x ?? 0) + (box?.width ?? 0)).toBeLessThanOrEqual(390)
        for (const button of await card.getByRole('button').all()) {
          const around = await button.boundingBox()
          expect(around?.height ?? 0).toBeGreaterThanOrEqual(43.5)
          expect(around?.width ?? 0).toBeGreaterThanOrEqual(43.5)
          expect((around?.x ?? -1) + (around?.width ?? 0)).toBeLessThanOrEqual(390)
        }
      }
      // The two controls of the finished turn never lie over each other: side by side while there is
      // room, and the quiet one under the other where the text is large.
      const open = await done.getByRole('button', { name: /^Open terminal/ }).boundingBox()
      const dismiss = await done.getByRole('button', { name: /^Dismiss/ }).boundingBox()
      expect(open).not.toBeNull()
      expect(dismiss).not.toBeNull()
      expect(
        (dismiss?.y ?? 0) >= (open?.y ?? 0) + (open?.height ?? 0) - 0.5 ||
          (dismiss?.x ?? 0) >= (open?.x ?? 0) + (open?.width ?? 0) - 0.5,
        'Dismiss does not lie over Open terminal'
      ).toBe(true)
      await done.scrollIntoViewIfNeeded()
      await page.screenshot({
        path: screenshotPath(`kr-needs-you-finished-turn-${scheme}-${size}-${info.project.name}`)
      })

      // Dismiss sends the finished turn away through the host: its card goes, and the number says one.
      await done.getByRole('button', { name: /^Dismiss/ }).click()
      await expect(done).toHaveCount(0)
      await expect(waits).toBeVisible()
      await expect(page.locator('.m-tab-badge')).toHaveText('1')
      await expect(page.getByRole('button', { name: /^Needs you \(1\)$/ })).toBeVisible()
    })
  }

  test(`the sheet of an approval keeps every answer in view at 390 by 844, ${scheme}`, async ({ page }, info) => {
    await page.emulateMedia({ colorScheme: scheme })
    await page.setViewportSize({ width: 390, height: 844 })
    await openSheet(page, 'attention.pending_approval')
    const box = await measured(page)
    expect(box.count, 'the foot draws the three decisions; the way to the session goes by with the request').toBe(3)
    expect(box.controlsOutside, 'controls of the foot that lie outside the room that a person sees, or that a finger misses').toEqual([])
    expect(box.messageInView, 'the summary of the request is in view').toBe(true)
    await page.screenshot({ path: screenshotPath(`needs-you-approval-${scheme}-${info.project.name}`) })
  })

  test(`the sheet of a question shows Send answer without and with a choice, ${scheme}`, async ({ page }, info) => {
    await page.emulateMedia({ colorScheme: scheme })
    await page.setViewportSize({ width: 390, height: 844 })
    await openSheet(page, 'attention.pending_input')
    const box = await measured(page)
    expect(box.count, 'the foot draws Send answer; the way to the session goes by with the request').toBe(1)
    expect(box.controlsOutside, 'controls of the foot that lie outside the room that a person sees, or that a finger misses').toEqual([])
    await page.screenshot({ path: screenshotPath(`needs-you-question-none-${scheme}-${info.project.name}`) })
    await page.getByTestId('question').first().getByRole('radio').first().check()
    await page.screenshot({ path: screenshotPath(`needs-you-question-chosen-${scheme}-${info.project.name}`) })
  })

  test(`the sheet of an approval at 320 by 720 with the largest text, ${scheme}`, async ({ page }, info) => {
    await page.emulateMedia({ colorScheme: scheme })
    await withSystemTextScale(page, LARGEST)
    await page.setViewportSize({ width: 320, height: 720 })
    await openSheet(page, 'attention.pending_approval')
    // The sheet stays on the screen, and the sheet's scroll from its start reaches a line of the summary.
    const box = await measured(page)
    expect(box.sheetTop, 'the sheet starts inside the screen').toBeGreaterThanOrEqual(0)
    expect(box.sheetBottom, 'the sheet ends inside the screen').toBeLessThanOrEqual(box.screen + 0.5)
    await scrollSheet(page, 'start')
    await page.screenshot({ path: screenshotPath(`needs-you-approval-largest-${scheme}-${info.project.name}`) })
    expect((await measured(page)).messageInView, "the summary's first line is reached, whole in the room that a person sees").toBe(true)

    // The sheet's scroll reaches the end: the whole of the safety sentence and every answer are in view
    // there, and the way to the session is reached by the same scroll.
    await scrollSheet(page, 'end')
    const end = await page.evaluate(() => {
      const { seen } = window as unknown as { seen: SeenRoom }
      const sentence = document.querySelector<HTMLElement>('[data-testid="approval-authority"]')
      const answers = Array.from(document.querySelectorAll<HTMLElement>('.approval-decisions [data-option]'))
      if (sentence === null) throw new Error('the foot draws no sentence')
      return {
        sentence: { whole: seen.whole(sentence), found: seen.found(sentence) },
        answers: answers.map((each) => ({ id: each.getAttribute('data-option') ?? '', whole: seen.whole(each), found: seen.found(each) }))
      }
    })
    expect(end.sentence, 'the whole sentence is in view at the end of the sheet').toEqual({ whole: true, found: true })
    expect(end.answers.length, 'the sheet draws the answers').toBeGreaterThan(0)
    for (const each of end.answers) {
      expect(each, `${each.id} is in view at the end of the sheet`).toEqual({ id: each.id, whole: true, found: true })
    }
    await page.screenshot({ path: screenshotPath(`needs-you-approval-largest-end-${scheme}-${info.project.name}`) })
    const way = await page.evaluate(() => {
      const { seen } = window as unknown as { seen: SeenRoom }
      const open = document.querySelector<HTMLElement>('.nu-open')
      if (open === null) throw new Error('the sheet draws no way to the session')
      seen.reach(open)
      return { whole: seen.whole(open), found: seen.found(open) }
    })
    expect(way, 'the way to the session is reached by the sheet scroll, whole and found').toEqual({ whole: true, found: true })
  })
}

/** How long the sheet is left to stand still before a press: the settle time, with room to spare. */
const AFTER = 700

/** How far an edge may differ between two readings of one rectangle: the quarter of a pixel that the sheet declares. */
const SAME_PLACE = 0.25

/** The allowing answer at the size it has at rest (a pressed answer is drawn smaller about its centre), and the height of the line's slot. */
const answerAndSlot = (page: Page) =>
  page.evaluate(() => {
    const answers = Array.from(document.querySelectorAll<HTMLElement>('.approval-pair [data-option]'))
    const answer = answers[answers.length - 1]
    const slot = document.querySelector('[data-testid="needs-you-line"]')
    if (answer === undefined || slot === null) throw new Error('the sheet is not drawn')
    const at = answer.getBoundingClientRect()
    const { a, d } = new DOMMatrixReadOnly(getComputedStyle(answer).transform)
    const across = at.width / (a > 0 ? a : 1) / 2
    const down = at.height / (d > 0 ? d : 1) / 2
    const x = (at.left + at.right) / 2
    const y = (at.top + at.bottom) / 2
    return { left: x - across, top: y - down, right: x + across, bottom: y + down, slot: slot.getBoundingClientRect().height }
  })

/**
 * The line's room as the sheet draws it, and as it was before the unseen copies of every line stood in it (the
 * slot's own minimum of two and eight tenths of a line of its text): its height, and whether the block that
 * commits fits the room, in each. The old room is put back by style alone, and the block is left to read again.
 */
async function measureLine(page: Page): Promise<{ note: number; after: number; before: number; fitAfter: string | null; fitBefore: string | null }> {
  const read = () =>
    page.evaluate(() => {
      const slot = document.querySelector<HTMLElement>('[data-testid="needs-you-line"]')
      const sheet = document.querySelector('[data-testid="needs-you-sheet"]')
      if (slot === null || sheet === null) throw new Error('the sheet is not drawn')
      return {
        note: Number.parseFloat(getComputedStyle(slot).fontSize),
        room: slot.getBoundingClientRect().height,
        fit: sheet.getAttribute('data-fit')
      }
    })
  const now = await read()
  await page.evaluate((note) => {
    const slot = document.querySelector<HTMLElement>('[data-testid="needs-you-line"]')
    if (slot === null) throw new Error('the sheet is not drawn')
    for (const copy of Array.from(slot.querySelectorAll<HTMLElement>('.nu-foot-line-unseen'))) copy.style.display = 'none'
    slot.style.minBlockSize = `${String(note * 2.8)}px`
  }, now.note)
  // The block's own size has changed: the sheet reads the fit again when its observers report it.
  await page.waitForTimeout(400)
  const old = await read()
  return { note: now.note, after: now.room, before: old.room, fitAfter: now.fit, fitBefore: old.fit }
}

async function watchResize(page: Page, answer: Locator) {
  // Freeze only after the sheet has opened and scrolled. Browser round trips must not spend the 500 ms.
  await page.clock.pauseAt(new Date((await page.evaluate(() => Date.now())) + 5_000))
  const watch = await answer.evaluateHandle((button) => {
    const records = window.krTestHost?.records
    if (records === undefined) throw new Error('the page holds no scripted host')
    // The answers are in the dialog footer. Their clock is in the body of the same dialog.
    const dialog = button.closest('[data-testid="sheet"]')
    const sheet = dialog?.querySelector('[data-testid="needs-you-sheet"]')
    if (!sheet || sheet.getAttribute('data-settled') !== 'true') throw new Error('the approval sheet is not at rest')
    const start = performance.now()
    const observed = { sends: 0, presses: [] as { at: number; trusted: boolean; settled: string | null }[] }
    const respond = records.respond.bind(records)
    records.respond = (params, unconfirmed) => {
      observed.sends++
      return respond(params, unconfirmed)
    }
    button.addEventListener('pointerdown', (event) => {
      const at = event.timeStamp - start
      const settled = sheet.getAttribute('data-settled')
      console.log('Approval pointerdown', { start, stamp: event.timeStamp, now: performance.now(), at, settled })
      observed.presses.push({ at, trusted: event.isTrusted, settled })
    }, true)
    window.dispatchEvent(new Event('resize'))
    return observed
  })
  await expect(page.getByTestId('needs-you-sheet')).toHaveAttribute('data-settled', 'false')
  await page.clock.runFor(100)
  return watch
}

// The line's room is reserved whole before any line stands: with the slot empty and with a line in it, the
// answers stand at the same place (a quarter of a pixel), and so does the slot's own height. At 390 by 844 the
// line is the tallest one (no room, with the way to the terminal), made by a room cut at the side; at 320 by
// 568 with the largest text it is the one that a press inside the settle time leaves, made by a change of the
// room, since a scroll that the sheet makes by itself would move the answers for its own reason.
for (const size of [
  { width: 390, height: 844, scale: 1, slug: '390x844', cut: true, form: 'fits' },
  { width: 320, height: 568, scale: LARGEST, slug: '320x568-largest', cut: false, form: 'scrolls' }
] as const) {
  test(`the room of the refusal's line stands whole before the line: the answers stay put, empty and with the line, at ${size.slug}`, async ({
    page
  }, info) => {
    if (!size.cut) await page.clock.install()
    await withSystemTextScale(page, size.scale)
    await page.setViewportSize({ width: size.width, height: size.height })
    await openSheet(page, 'attention.pending_approval', true)
    await expect(page.getByTestId('needs-you-sheet')).toHaveAttribute('data-settled', 'true')
    if (!size.cut) await scrollSheet(page, 'end')
    await page.waitForTimeout(AFTER)
    const empty = await answerAndSlot(page)
    await page.screenshot({ path: screenshotPath(`needs-you-slot-${size.slug}-empty-${info.project.name}`) })
    const answer = page.locator('.approval-pair [data-option]').last()
    const watch = size.cut ? null : await watchResize(page, answer)
    if (size.cut) {
      await page.evaluate(() => {
        const pair = document.querySelector('.approval-pair')
        if (pair === null) throw new Error('the pair is not drawn')
        Object.defineProperty(window, 'visualViewport', {
          configurable: true,
          value: {
            offsetLeft: pair.getBoundingClientRect().left + 3,
            offsetTop: 0,
            width: window.innerWidth,
            height: window.innerHeight,
            scale: 1,
            addEventListener: () => undefined,
            removeEventListener: () => undefined
          }
        })
      })
    }
    // The press is refused for the room that changed under it; a finger at the answer's centre makes it, in
    // the form that the sheet has at this size.
    await pressIn(page, answer, size.form)
    await expect(page.getByTestId('needs-you-refused'), 'the refused press leaves its line').toBeVisible()
    const inside = { at: 100, trusted: true, settled: 'false' }
    if (watch !== null) {
      await expect(page.getByTestId('needs-you-refused')).toHaveText('Nothing was sent: the sheet had just moved. Press again.')
      expect(await watch.jsonValue()).toEqual({ sends: 0, presses: [inside] })
    }
    const withLine = await answerAndSlot(page)
    await page.screenshot({ path: screenshotPath(`needs-you-slot-${size.slug}-line-${info.project.name}`) })
    const moved = Math.max(
      Math.abs(empty.left - withLine.left),
      Math.abs(empty.top - withLine.top),
      Math.abs(empty.right - withLine.right),
      Math.abs(empty.bottom - withLine.bottom)
    )
    const where = JSON.stringify({ empty, withLine })
    expect(Math.abs(empty.slot - withLine.slot), `the slot is as high with its line as without: ${where}`).toBeLessThanOrEqual(SAME_PLACE)
    expect(moved, `the answers stand at the same place with the line and without it: ${where}`).toBeLessThanOrEqual(SAME_PLACE)
    if (watch !== null) {
      await page.clock.runFor(AFTER)
      await expect(page.getByTestId('needs-you-sheet')).toHaveAttribute('data-settled', 'true')
      expect(await watch.jsonValue()).toEqual({ sends: 0, presses: [inside] })
      await pressIn(page, answer, size.form)
      await expect.poll(() => watch.jsonValue()).toEqual({
        sends: 1, presses: [inside, { at: 100 + AFTER, trusted: true, settled: 'true' }]
      })
      await page.clock.resume()
    }
  })
}

// What the reserved room costs: its height before and after, and whether a sheet that fitted its room now
// scrolls, at each size and text size that the frame spec holds the sheet to, for both kinds of request. The
// figures are printed; the claim is that the room never shrinks.
test("the room of the refusal's line at the sizes of the frame spec: its height before and after, and the block's fit", async ({ page }) => {
  test.setTimeout(240_000)
  const sizes = [
    { width: 390, height: 844, scale: 1 },
    { width: 390, height: 844, scale: 1.5 },
    { width: 320, height: 568, scale: 1 },
    { width: 320, height: 568, scale: 1.5 },
    { width: 320, height: 568, scale: LARGEST },
    { width: 844, height: 390, scale: 1 },
    { width: 844, height: 390, scale: LARGEST },
    { width: 667, height: 375, scale: 1 },
    { width: 667, height: 375, scale: LARGEST }
  ]
  const lines: string[] = []
  const shrunk: string[] = []
  for (const kind of ['attention.pending_approval', 'attention.pending_input'] as const) {
    for (const size of sizes) {
      await withSystemTextScale(page, size.scale)
      await page.setViewportSize({ width: size.width, height: size.height })
      await openSheet(page, kind, kind === 'attention.pending_approval')
      await expect(page.getByTestId('needs-you-sheet')).toHaveAttribute('data-settled', 'true')
      const room = await measureLine(page)
      const text = `${kind.replace('attention.pending_', '')} ${String(size.width)}x${String(size.height)} text ${String(Math.round(size.scale * 100))}%: note ${room.note.toFixed(1)}px, room before ${room.before.toFixed(2)} after ${room.after.toFixed(2)}, fit before ${String(room.fitBefore)} after ${String(room.fitAfter)}`
      lines.push(text)
      if (room.after < room.before - SAME_PLACE) shrunk.push(text)
    }
  }
  console.log(`LINE-ROOM\n${lines.join('\n')}`)
  expect(shrunk, 'the line\'s room is never lower than the fixed room it replaces').toEqual([])
})

// The sheet as it opens, with the request's first line in view, and after a person's scroll to the answers, in
// whichever form the size gives it: a paired approval at 390 by 844 with text at 200% and a question with the
// largest text.
for (const where of [
  { slug: 'approval-390x844-200', rule: 'attention.pending_approval' as const, scale: 2 },
  { slug: 'question-390x844-largest', rule: 'attention.pending_input' as const, scale: LARGEST }
]) {
  test(`the sheet as it opens and after a person's scroll to the answers: ${where.slug}`, async ({ page }, info) => {
    await withSystemTextScale(page, where.scale)
    await page.setViewportSize({ width: 390, height: 844 })
    await openSheet(page, where.rule, where.rule === 'attention.pending_approval')
    await expect(page.getByTestId('needs-you-sheet')).toHaveAttribute('data-settled', 'true')
    await page.screenshot({ path: screenshotPath(`needs-you-view-${where.slug}-open-${info.project.name}`) })
    if (where.rule === 'attention.pending_input') await page.getByTestId('question').first().getByRole('radio').first().check()
    const answer =
      where.rule === 'attention.pending_approval'
        ? page.locator('.approval-pair [data-option]').last()
        : page.getByTestId('needs-you-foot').getByRole('button', { name: 'Send answer' })
    const needs: Record<string, Locator> =
      where.rule === 'attention.pending_approval'
        ? { 'the refusal': page.locator('.approval-pair [data-option]').first(), 'the sentence': page.getByTestId('approval-authority') }
        : {}
    try {
      await showAnswer(page, answer, needs)
    } finally {
      await page.screenshot({ path: screenshotPath(`needs-you-view-${where.slug}-answers-${info.project.name}`) })
    }
  })
}
