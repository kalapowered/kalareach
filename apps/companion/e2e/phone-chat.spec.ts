/**
 * The phone's conversation: what the host's log says drawn as rows, text that is cut and the sheet that
 * holds all of it, and the notices that stay in view above a list that scrolls.
 *
 * Every case reads the page as drawn and waits by condition on what the page shows. None rests on a
 * pressed button taking the focus, on a fixed wait, or on a place that is read before the layout has
 * settled.
 */

import { expect, test, type Page } from './page-errors'

import { screenshotPath } from './evidence'
import { expectKeyboardDown, keyboard } from './keyboard'
import { SCREENS, TARGET, TEXTS, withSystemTextScale } from './phone-sizes'

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

/** How long a case waits for the page to read the host's log again (the page reads it every second and a half). */
const READ = 20_000

async function open(page: Page, size = { width: 390, height: 844 }, surface = 'ios'): Promise<void> {
  await page.setViewportSize(size)
  await page.goto(`/harness.html?surface=${surface}&session=${SESSION}`)
  await expect(page.getByTestId('mobile-conversation')).toBeVisible()
  await expect(page.locator('.m-node').first()).toBeVisible()
}

/** Gives the host's log entries, as an agent that went on talking does. */
function say(page: Page, entries: readonly (readonly [kind: string, text: string, omitted?: number])[]): Promise<void> {
  return page.evaluate(
    ({ session, list }) => {
      for (const [kind, text, omitted] of list) window.krTestHost?.records.appendEntry(session, kind, text, omitted ?? 0)
    },
    { session: SESSION, list: entries }
  )
}

/** What each row of the stream is and what it is called, in order. */
function rows(page: Page): Promise<{ row: string; label: string }[]> {
  return page.locator('.m-stream .m-node').evaluateAll((nodes) =>
    nodes.map((node) => ({
      row: node.getAttribute('data-row') ?? '',
      label:
        node.querySelector('.m-label, .m-quiet-label, .m-done')?.textContent ??
        node.querySelector('.visually-hidden')?.textContent?.trim() ??
        ''
    }))
  )
}

test('draws each kind of entry as a row of its own, named in words', async ({ page }) => {
  await open(page)
  await say(page, [
    ['turn.ended', 'The turn is over.'],
    ['tool.failed', 'cargo test exited 101'],
    ['tool.finished', ''],
    ['thread.ended', 'Closed by the person.'],
    ['plan.revised', 'Two steps were added.']
  ])
  await expect(page.getByText('Two steps were added.')).toBeVisible({ timeout: READ })
  expect((await rows(page)).slice(-5)).toEqual([
    { row: 'done', label: 'Done' },
    { row: 'tool', label: 'Tool failed' },
    { row: 'tool', label: 'Tool finished' },
    { row: 'quiet', label: 'Conversation ended' },
    { row: 'quiet', label: 'Update' }
  ])
  // A failed tool is told apart by its words and its mark; a tool with no text has nothing to open.
  await expect(page.locator('.m-node[data-failed] .m-tool-mark')).toHaveCount(1)
  await expect(page.locator('.m-node[data-row="tool"]').last().locator('button')).toHaveCount(0)
  // The identifier of a kind is data on its row and never a word on the screen.
  await expect(page.locator('.m-stream')).not.toContainText('plan.revised')
  await expect(page.locator('.m-node[data-kind="plan.revised"]')).toHaveCount(1)
})

test('opens a tool row in place to its text and shuts it again', async ({ page }) => {
  await open(page)
  await say(page, [['tool.finished', 'read_file src/main.rs\nthe second line of the output']])
  await expect(page.getByRole('button', { name: /Tool finished.*read_file src\/main\.rs/ })).toBeVisible({ timeout: READ })
  // Opened, the head no longer shows the line that previewed the text, so it is found by the row it belongs to and not by its name.
  const head = page.locator('.m-node[data-row="tool"]', { hasText: 'src/main.rs' }).locator('> button.m-head')
  await expect(head).toHaveAttribute('aria-expanded', 'false')
  await expect(page.getByText('the second line of the output')).toHaveCount(0)
  await head.click()
  await expect(head).toHaveAttribute('aria-expanded', 'true')
  await expect(page.getByText('the second line of the output')).toBeVisible()
  await head.click()
  await expect(head).toHaveAttribute('aria-expanded', 'false')
  await expect(page.getByText('the second line of the output')).toHaveCount(0)
})

test('cuts a long message at twelve lines, opens it in place and holds all of it in a sheet', async ({ page }) => {
  await open(page)
  const paragraphs = Array.from({ length: 70 }, (_, index) => `Paragraph ${String(index + 1)} of the long message.`)
  await say(page, [['message', paragraphs.join('\n\n'), 1500]])
  const row = page.locator('.m-node[data-row="message"]').last()
  const clip = row.locator('.m-clip')
  await expect(row.getByRole('button', { name: 'Show more' })).toBeVisible({ timeout: READ })

  // The box that cuts is padded for a finger's room (the stylesheet says why): the words' room is its height less the padding.
  const lines = async (): Promise<{ height: number; line: number }> =>
    clip.evaluate((element) => {
      const style = getComputedStyle(element)
      return {
        height: element.clientHeight - Number.parseFloat(style.paddingTop) - Number.parseFloat(style.paddingBottom),
        line: Number.parseFloat(style.lineHeight)
      }
    })
  const cut = await lines()
  expect(cut.height, 'twelve lines at most').toBeLessThanOrEqual(12 * cut.line + 1)
  await expect(row.getByText('1,500 bytes of this entry were not carried.')).toBeVisible()

  await row.getByRole('button', { name: 'Show more' }).click()
  await expect(clip).toHaveAttribute('data-more', '')
  const opened = await lines()
  expect(opened.height, 'opened in place it shows more').toBeGreaterThan(cut.height)
  expect(opened.height, 'and never more than forty lines').toBeLessThanOrEqual(40 * opened.line + 1)

  // Still cut: the sheet holds all of it, the bytes that were not carried are said there too.
  await row.getByRole('button', { name: 'Show all' }).click()
  const sheet = page.getByTestId('stream-sheet')
  await expect(sheet).toBeVisible()
  await expect(sheet.getByText('Paragraph 70 of the long message.')).toBeVisible()
  await expect(sheet.getByText('1,500 bytes of this entry were not carried.')).toBeVisible()
  await page.keyboard.press('Escape')
  await expect(sheet).toHaveCount(0)

  await row.getByRole('button', { name: 'Show less' }).click()
  await expect(clip).not.toHaveAttribute('data-more', '')
})

/** How far a button lies inside the top or the bottom edge of the pane, in pixels: negative where it lies beyond the edge. */
function edgeGap(button: ReturnType<Page['locator']>, edge: 'top' | 'bottom'): Promise<number> {
  return button.evaluate((element, which) => {
    const frame = document.querySelector('.m-pane')?.getBoundingClientRect()
    if (frame === undefined) throw new Error('the page has no pane')
    const box = element.getBoundingClientRect()
    return which === 'top' ? box.top - frame.top : frame.bottom - box.bottom
  }, edge)
}

/** Scrolls the pane until a button lies `gap` pixels inside its top or bottom edge, and answers how far inside the edge it lies then. */
async function standAtEdge(page: Page, button: ReturnType<Page['locator']>, edge: 'top' | 'bottom', gap: number): Promise<number> {
  const by = (await edgeGap(button, edge)) - gap
  await page.locator('.m-pane').evaluate((pane, move) => {
    pane.scrollTop += move
  }, edge === 'top' ? by : -by)
  await frames(page)
  return edgeGap(button, edge)
}

/** One animation or transition: what it is, what it is called, and the classes of the element that it runs on. */
interface Motion {
  kind: string
  name: string
  on: string[]
}

/**
 * Keeps a record, from now on, of every animation and transition that starts on the stream, on the pane, on the control for
 * new messages and in the words of a sheet. The sheet itself rises and fades, and is not part of what is recorded.
 */
function recordStarts(page: Page): Promise<void> {
  return page.evaluate(() => {
    const starts: Motion[] = []
    Object.assign(window, { streamStarts: starts })
    const note = (event: Event, kind: string) => {
      const target = event.target
      if (!(target instanceof Element)) return
      const words = target.closest('[data-testid="stream-sheet"]') !== null
      const around = target.matches('.m-pane') || (target.closest('.m-stream, .m-new') !== null && target.closest('[data-testid="sheet"]') === null)
      if (!words && !around) return
      starts.push({
        kind,
        name: (event as AnimationEvent).animationName || (event as TransitionEvent).propertyName,
        on: Array.from(target.classList)
      })
    }
    document.addEventListener('animationstart', (event) => { note(event, 'animation') }, true)
    document.addEventListener('transitionrun', (event) => { note(event, 'transition') }, true)
  })
}

/** Every animation and transition that has started since `recordStarts`, in order. */
function startsSoFar(page: Page): Promise<Motion[]> {
  return page.evaluate(() => (window as unknown as { streamStarts: Motion[] }).streamStarts.map((start) => ({ ...start })))
}

/** The animations and transitions that run now, of the same elements that `recordStarts` watches. */
function runningNow(page: Page): Promise<Motion[]> {
  return page.evaluate(() =>
    document.getAnimations().flatMap((animation) => {
      const target = animation.effect instanceof KeyframeEffect ? animation.effect.target : null
      if (!(target instanceof Element)) return []
      const words = target.closest('[data-testid="stream-sheet"]') !== null
      const around = target.matches('.m-pane') || (target.closest('.m-stream, .m-new') !== null && target.closest('[data-testid="sheet"]') === null)
      if (!words && !around) return []
      const named = animation as Animation & { animationName?: string; transitionProperty?: string }
      return [{ kind: named.animationName === undefined ? 'transition' : 'animation', name: named.animationName ?? named.transitionProperty ?? '', on: Array.from(target.classList) }]
    })
  )
}

/** What each of `motions` is, in order, in words. */
function motionNames(motions: readonly Motion[]): string[] {
  return motions.map((motion) => `${motion.kind} ${motion.name}`)
}

/** Where the pane is read once it has stopped moving: two readings, two frames apart, that agree within half a pixel. */
async function restingReading(page: Page): Promise<Awaited<ReturnType<typeof reading>>> {
  let last = await reading(page)
  for (let attempt = 0; attempt < 20; attempt += 1) {
    await frames(page)
    const now = await reading(page)
    const still = now.first === last.first && Math.abs(now.top - last.top) <= 0.5 && Math.abs(now.offset - last.offset) <= 0.5
    if (still) return now
    last = now
  }
  throw new Error(`the pane did not come to rest: ${JSON.stringify(last)}`)
}

/** Expects the pane to read as `held` does: the same row first in view, at the same place, and the list scrolled as far (within a pixel). */
async function expectPlaceKept(page: Page, held: Awaited<ReturnType<typeof reading>>, words: string): Promise<void> {
  await frames(page)
  const now = await reading(page)
  const both = JSON.stringify([held, now])
  expect(now.first, `${words}: the same row is first in view (${both})`).toBe(held.first)
  expect(Math.abs(now.top - held.top), `${words}: the list is scrolled as far (${both})`).toBeLessThanOrEqual(1)
  expect(Math.abs(now.offset - held.offset), `${words}: the first row lies where it did (${both})`).toBeLessThanOrEqual(1)
}

/** The identity of each row that the pane draws, in the order drawn. */
function drawnIds(page: Page): Promise<string[]> {
  return page
    .locator('.m-pane')
    .evaluate((pane) => Array.from(pane.querySelectorAll<HTMLElement>('[data-row][data-id]')).map((row) => row.getAttribute('data-id') ?? ''))
}

/** The number that the host gave the entry of a row: the identity of a row of the host's ends with it. */
function nodeNumber(id: string): number {
  return Number(id.slice(id.lastIndexOf(':') + 1))
}

/**
 * Has the host revise one entry that the page has already read. The host's log only gains entries, so the page's next
 * read of the log is answered with that entry once more, carrying `now` where it carried `was`: the page takes it as a
 * later revision of the same row when it is longer.
 */
function reviseEntry(page: Page, was: string, now: string): Promise<void> {
  return page.evaluate(
    ({ session, was, now }) => {
      const records = window.krTestHost?.records
      if (records === undefined) throw new Error('the page has no host')
      const entry = records.agentOf(session).entries.find((each) => each.text === was)
      if (entry === undefined) throw new Error(`the host holds no entry that says: ${was}`)
      const read = records.snapshot.bind(records)
      records.snapshot = (params) => {
        // The one read: the next read is the host's own again.
        records.snapshot = read
        const answer = read(params)
        return { ...answer, entries: [{ ...entry, text: now }, ...answer.entries] }
      }
    },
    { session: SESSION, was, now }
  )
}

test('holds the text of a sheet as it was when the sheet opened', async ({ page }) => {
  await open(page)
  const paragraphs = Array.from({ length: 70 }, (_, index) => `Part ${String(index + 1)} of it.`)
  const opened = paragraphs.join('\n\n')
  await say(page, [['message', opened]])
  // The page reads the log every second and a half: the row is the last one only once it has arrived, and the seeded
  // message before it has a Show more of its own.
  await expect(page.getByText('Part 70 of it.')).toHaveCount(1, { timeout: READ })
  const row = page.locator('.m-node[data-row="message"]').last()
  await row.getByRole('button', { name: 'Show more' }).click()
  await row.getByRole('button', { name: 'Show all' }).click()
  const sheet = page.getByTestId('stream-sheet')
  await expect(sheet.getByText('Part 70 of it.')).toBeVisible()
  // The sheet draws each paragraph of the entry as an element of its own, and the text that it reads as has no space between them.
  const sheetWords = paragraphs.join('')
  await expect(sheet).toContainText(sheetWords)
  // The parts are paragraphs of their own: the inner text has the blank line between them that the text content has not.
  await expect(sheet).toContainText(opened, { useInnerText: true })
  // The agent says one more thing while the sheet is open: the sheet keeps what it held.
  await say(page, [['message', 'A later thing the agent said.']])
  await expect(page.getByText('A later thing the agent said.')).toHaveCount(1, { timeout: READ })
  await expect(sheet.getByText('Part 70 of it.')).toBeVisible()
  await expect(sheet.getByText('A later thing the agent said.')).toHaveCount(0)
  // The host revises the entry that the sheet shows: the row says the new words, and the sheet still says the words that
  // it opened with. 'Part 1 of it.' is not a part of the revised words, so each is told from the other by its own text.
  const revised = 'Part 1 of it, as the host revised it.'
  await reviseEntry(page, opened, [revised, ...paragraphs.slice(1)].join('\n\n'))
  // The row is told by its words, for the entry that came after it is the last row now.
  const listed = page.locator('.m-node[data-row="message"]', { hasText: 'Part 70 of it.' })
  await expect(listed, 'the row shows the revised words').toContainText(revised, { timeout: READ })
  await expect(listed, 'the row no longer shows the words it had').not.toContainText('Part 1 of it.')
  await expect(sheet, 'the sheet holds the words it opened with').toContainText(sheetWords)
  await expect(sheet, 'and its inner text still reads as the words it opened with').toContainText(opened, { useInnerText: true })
  await expect(sheet, 'and none of the revised words').not.toContainText(revised)
})

/** Where the pane is scrolled, and what lies in its first view. */
function reading(page: Page): Promise<{ fromEnd: number; top: number; first: string; offset: number }> {
  return page.locator('.m-pane').evaluate((pane) => {
    const frame = pane.getBoundingClientRect().top + pane.clientTop
    const rows = Array.from(pane.querySelectorAll<HTMLElement>('[data-row][data-id]'))
    const row = rows.find((each) => each.getBoundingClientRect().bottom > frame)
    return {
      fromEnd: pane.scrollHeight - pane.scrollTop - pane.clientHeight,
      top: pane.scrollTop,
      first: row?.getAttribute('data-id') ?? '',
      offset: (row?.getBoundingClientRect().top ?? 0) - frame
    }
  })
}

/** How far the top of the row with this identity lies below the pane's top, or null where the row is not drawn. */
function offsetOf(page: Page, id: string): Promise<number | null> {
  return page.locator('.m-pane').evaluate((pane, wanted) => {
    const row = Array.from(pane.querySelectorAll<HTMLElement>('[data-row][data-id]')).find((each) => each.getAttribute('data-id') === wanted)
    return row === undefined ? null : row.getBoundingClientRect().top - (pane.getBoundingClientRect().top + pane.clientTop)
  }, id)
}

/** Waits for two frames: a scroll that a script made has been heard, and what the page did with it is done. */
function frames(page: Page): Promise<void> {
  return page.evaluate(
    () => new Promise<void>((resolve) => { requestAnimationFrame(() => { requestAnimationFrame(() => { resolve() }) }) })
  )
}

/** Gives the host's log `count` more messages, each its own entry. */
function sayMany(page: Page, count: number, from = 1): Promise<void> {
  return say(page, Array.from({ length: count }, (_, index) => ['message', `Entry ${String(from + index)} said.`] as const))
}

test('opens at the end of the conversation and follows it while the reader is there', async ({ page }) => {
  await open(page)
  await sayMany(page, 120)
  await expect(page.getByText('Entry 120 said.')).toBeVisible({ timeout: READ })
  expect((await reading(page)).fromEnd, 'the end is in view').toBeLessThanOrEqual(8)
  await sayMany(page, 10, 121)
  await expect(page.getByText('Entry 130 said.')).toBeVisible({ timeout: READ })
  expect((await reading(page)).fromEnd, 'the reader followed the end').toBeLessThanOrEqual(8)
  await expect(page.getByRole('button', { name: 'New messages' })).toHaveCount(0)
})

test('keeps the first row in view in place when earlier rows load, and when a row arrives while the reader is above', async ({ page }) => {
  await open(page)
  await sayMany(page, 200)
  await expect(page.getByText('Entry 200 said.')).toBeVisible({ timeout: READ })
  // To the head of the window, where the control for earlier rows stands.
  await page.locator('.m-pane').evaluate((pane) => {
    pane.scrollTop = 0
  })
  const earlier = page.getByRole('button', { name: 'Show earlier' })
  await expect(earlier).toBeVisible()
  await frames(page)
  const before = await reading(page)
  const drawnBefore = await drawnIds(page)
  expect(drawnBefore[0], 'the row that is first in view is the first that is drawn').toBe(before.first)
  await earlier.click()
  // Which rows came and how many, before any place is compared: a press that loaded nothing leaves the first row where it was.
  const earlierRows = 80
  await expect
    .poll(async () => (await drawnIds(page)).length, { message: 'the press brought in a page of earlier rows' })
    .toBe(drawnBefore.length + earlierRows)
  const drawnAfter = await drawnIds(page)
  const came = drawnAfter.filter((id) => !drawnBefore.includes(id))
  expect(came, 'eighty rows came and none of them was drawn before').toHaveLength(earlierRows)
  expect(drawnAfter.slice(0, earlierRows), 'they stand in front of the rows that were drawn').toEqual(came)
  expect(drawnAfter.slice(earlierRows), 'and the rows that were drawn follow them in their order').toEqual(drawnBefore)
  expect(
    came.map(nodeNumber),
    'the rows that came are the eighty entries that stood just before the first row'
  ).toEqual(Array.from({ length: earlierRows }, (_, index) => nodeNumber(before.first) - earlierRows + index))
  // The rows that load stand above the row that was first, in the room that the head of the list held: the row itself lies where it did.
  await expect
    .poll(
      async () => {
        const now = await offsetOf(page, before.first)
        return now === null ? Number.POSITIVE_INFINITY : Math.abs(now - before.offset)
      },
      { message: `the row that was first lies where it did, within one pixel (it was ${JSON.stringify(before)})` }
    )
    .toBeLessThanOrEqual(1)

  // A reader above the end is not moved by a row that arrives, and is told that there is one.
  await page.locator('.m-pane').evaluate((pane) => {
    pane.scrollTop = pane.scrollHeight / 2
  })
  const reader = await reading(page)
  const drawnHeld = await drawnIds(page)
  await sayMany(page, 1, 201)
  const control = page.getByRole('button', { name: 'New messages' })
  await expect(control).toBeVisible({ timeout: READ })
  // The one row that came is the entry after the last that was drawn, and it says what the host said.
  const drawnNow = await drawnIds(page)
  const arrived = drawnNow.filter((id) => !drawnHeld.includes(id))
  expect(arrived, 'one row came and it was not drawn before').toHaveLength(1)
  expect(nodeNumber(arrived[0] ?? ''), 'it is the entry after the last that was drawn').toBe(nodeNumber(drawnHeld.at(-1) ?? '') + 1)
  await expect(page.locator(`[data-row][data-id="${arrived[0] ?? ''}"]`)).toContainText('Entry 201 said.')
  const kept = await reading(page)
  expect(kept.first, 'the same row is first in view').toBe(reader.first)
  expect(Math.abs(kept.offset - reader.offset), 'and lies where it did').toBeLessThanOrEqual(1)
  await control.click()
  await expect(control).toHaveCount(0)
  expect((await reading(page)).fromEnd, 'the control takes the reader to the end').toBeLessThanOrEqual(8)
})

test('closes a sheet with the focus on the pane where its opener is still drawn but out of view', async ({ page }) => {
  await open(page)
  const paragraphs = Array.from({ length: 70 }, (_, index) => `Line ${String(index + 1)} of the long output.`)
  await say(page, [['message', paragraphs.join('\n\n')]])
  await expect(page.getByText('Line 70 of the long output.')).toHaveCount(1, { timeout: READ })
  const row = page.locator('.m-node[data-row="message"]').last()
  await row.getByRole('button', { name: 'Show more' }).click()
  await row.getByRole('button', { name: 'Show all' }).click()
  await expect(page.getByTestId('stream-sheet')).toBeVisible()
  // The agent goes on talking while the sheet is open: the window follows the end and carries the opener, which stays in
  // the window, out of the pane's box. The page behind a sheet is out of the role tree, so the opener is found by its class.
  await sayMany(page, 24)
  await expect(page.getByText('Entry 24 said.')).toHaveCount(1, { timeout: READ })
  const opener = page.locator('.m-node[data-row="message"] button.m-more', { hasText: 'Show all' })
  await expect(opener).toHaveCount(1)
  const inBox = () =>
    opener.evaluate((button) => {
      const frame = document.querySelector('.m-pane')?.getBoundingClientRect()
      const box = button.getBoundingClientRect()
      return frame !== undefined && box.bottom > frame.top && box.top < frame.bottom
    })
  await expect.poll(inBox, { message: 'the opener lies out of the pane’s box' }).toBe(false)
  // The focus that falls back to the pane must not move the reader: the place is read as it stands before the dismissal.
  const held = await restingReading(page)
  await page.keyboard.press('Escape')
  await expect(page.getByTestId('stream-sheet')).toHaveCount(0)
  await expectPlaceKept(page, held, 'the dismissal')
  const focused = await page.evaluate(() => document.activeElement?.className ?? '')
  expect(focused, 'the focus went to the pane').toContain('m-pane')
})

test('closes a sheet whose opener has left the window with the focus on the pane', async ({ page }) => {
  await open(page)
  const paragraphs = Array.from({ length: 70 }, (_, index) => `Row ${String(index + 1)} of the long output.`)
  await say(page, [['message', paragraphs.join('\n\n')]])
  await expect(page.getByText('Row 70 of the long output.')).toHaveCount(1, { timeout: READ })
  const row = page.locator('.m-node[data-row="message"]').last()
  await row.getByRole('button', { name: 'Show more' }).click()
  await row.getByRole('button', { name: 'Show all' }).click()
  await expect(page.getByTestId('stream-sheet')).toBeVisible()
  // The agent goes on talking: the window follows the end, and the row with the opener leaves it.
  await sayMany(page, 90)
  await expect(page.getByText('Entry 90 said.')).toHaveCount(1, { timeout: READ })
  await expect(page.locator('.m-node[data-row="message"]', { hasText: 'Row 1 of the long output.' })).toHaveCount(0)
  // The focus that falls back to the pane must not move the reader: the place is read as it stands before the dismissal.
  const held = await restingReading(page)
  await page.keyboard.press('Escape')
  await expect(page.getByTestId('stream-sheet')).toHaveCount(0)
  await expectPlaceKept(page, held, 'the dismissal')
  const focused = await page.evaluate(() => document.activeElement?.className ?? '')
  expect(focused, 'the focus went to the pane').toContain('m-pane')
})

/** Types `words` in the composer and presses Send. */
async function sendWords(page: Page, words: string): Promise<void> {
  await page.getByLabel('Message this session').fill(words)
  await page.getByRole('button', { name: 'Send', exact: true }).click()
}

test('starts no animation or transition on or around a host row, and one fade on the person’s own message', async ({ page }) => {
  await open(page)
  // The record of every start, kept by the page from here on: a later read of what is running would miss one that has ended.
  await recordStarts(page)
  // The two fades that are permitted, in the order they come: what has started, and what runs, is checked against them after each act.
  const permitted: string[] = []
  const settle = async (act: string): Promise<void> => {
    await frames(page)
    expect(motionNames(await startsSoFar(page)), `${act}: only the permitted fades have started`).toEqual(permitted)
    expect(
      motionNames(await runningNow(page)).filter((name) => !permitted.includes(name)),
      `${act}: nothing else runs`
    ).toEqual([])
  }
  // Host rows arrive and one of them is opened: nothing starts.
  await say(page, [['message', 'First words.'], ['tool.finished', 'one line']])
  await expect(page.getByText('First words.')).toBeVisible({ timeout: READ })
  await page.getByRole('button', { name: /Tool finished.*one line/ }).click()
  await expect(page.locator('.m-body')).toHaveCount(1)
  await settle('host rows arrive and one is opened')
  // The host revises a row that is drawn: the row says the new words and nothing moves or fades.
  await reviseEntry(page, 'First words.', 'First words, put at more length.')
  await expect(page.getByText('First words, put at more length.')).toBeVisible({ timeout: READ })
  await settle('the host revises a row')
  // The expanded row can push the end out of view. Return to the end before each arrival that should follow.
  const toEnd = async (): Promise<void> => {
    await page.locator('.m-pane').evaluate((pane) => {
      pane.scrollTop = pane.scrollHeight
    })
    await frames(page)
  }
  await toEnd()
  // A sheet opens on the words of a long message, and shuts: its words do not move or fade.
  const paragraphs = Array.from({ length: 70 }, (_, index) => `Line ${String(index + 1)} of the long output.`)
  await say(page, [['message', paragraphs.join('\n\n')]])
  await expect(page.getByText('Line 70 of the long output.')).toHaveCount(1, { timeout: READ })
  const long = page.locator('.m-node[data-row="message"]').last()
  await settle('the long message arrives at the end')
  await long.getByRole('button', { name: 'Show more' }).click()
  await long.getByRole('button', { name: 'Show all' }).click()
  await expect(page.getByTestId('stream-sheet')).toBeVisible()
  await expect(page.getByTestId('sheet')).toHaveAttribute('data-presentation', 'here', { timeout: READ })
  await settle('the sheet opens on its words')
  await page.keyboard.press('Escape')
  await expect(page.getByTestId('stream-sheet')).toHaveCount(0)
  await settle('the sheet shuts')
  // A send made by a key fades nothing.
  await toEnd()
  await page.getByLabel('Message this session').fill('Sent by a key.')
  await page.getByRole('button', { name: 'Send', exact: true }).focus()
  await page.keyboard.press('Enter')
  await expect(page.locator('.m-own', { hasText: 'Sent by a key.' })).toBeVisible()
  await settle('a send made by a key')
  // The same send made by a press: the person's own message fades in once, on its own bubble.
  await sendWords(page, 'Sent by a press.')
  await expect(page.locator('.m-own', { hasText: 'Sent by a press.' })).toBeVisible()
  permitted.push('animation m-own-in')
  await expect.poll(async () => motionNames(await startsSoFar(page))).toEqual(permitted)
  expect((await startsSoFar(page))[0]?.on, 'the fade is on the bubble of the message').toContain('m-own-bubble')
  await settle('a send made by a press')
  // Rows arrive while the reader is at the end: nothing starts. Above the end the control for new messages fades in once, on itself.
  await toEnd()
  await sayMany(page, 60)
  await expect(page.getByText('Entry 60 said.')).toBeVisible({ timeout: READ })
  await settle('rows arrive at the end')
  await page.locator('.m-pane').evaluate((pane) => {
    pane.scrollTop = pane.scrollHeight / 2
  })
  await frames(page)
  await sayMany(page, 1, 61)
  const control = page.getByRole('button', { name: 'New messages' })
  await expect(control).toBeVisible({ timeout: READ })
  permitted.push('animation m-new-in')
  await expect.poll(async () => motionNames(await startsSoFar(page))).toEqual(permitted)
  expect((await startsSoFar(page))[1]?.on, 'the fade is on the control').toContain('m-new')
  await settle('a row arrives above the end')
  await control.click()
  await expect(control).toHaveCount(0)
  await settle('the control takes the reader to the end')
  // Under reduced motion neither fade starts: not the message's, and not the control's.
  await page.emulateMedia({ reducedMotion: 'reduce' })
  await sendWords(page, 'Sent under reduced motion.')
  await expect(page.locator('.m-own', { hasText: 'Sent under reduced motion.' })).toBeVisible()
  await settle('a send made by a press under reduced motion')
  await page.locator('.m-pane').evaluate((pane) => {
    pane.scrollTop = pane.scrollHeight / 2
  })
  await frames(page)
  await sayMany(page, 1, 62)
  await expect(control).toBeVisible({ timeout: READ })
  await settle('a row arrives above the end under reduced motion')
})

test('follows after a row opens only if the end stays in view', async ({ page }) => {
  await open(page, { width: 430, height: 932 })
  await say(page, [['tool.finished', 'short result']])
  const tool = page.getByRole('button', { name: /Tool finished.*short result/ })
  await expect(tool).toBeVisible({ timeout: READ })
  await tool.click()
  await expect(page.locator('.m-body')).toContainText('short result')
  const short = await restingReading(page)
  expect(short.top, 'the expanded conversation fits without scrolling').toBe(0)
  expect(short.fromEnd).toBe(0)

  const paragraphs = Array.from({ length: 70 }, (_, index) => `Part ${String(index + 1)} of the reply.`)
  await say(page, [['message', paragraphs.join('\n\n')]])
  const row = page.locator('.m-node[data-row="message"]', { hasText: 'Part 70 of the reply.' })
  const more = row.getByRole('button', { name: 'Show more' })
  await expect(more).toBeVisible({ timeout: READ })
  const end = await restingReading(page)
  expect(end.top + end.fromEnd, 'the new reply makes the conversation scroll').toBeGreaterThan(8)
  expect(end.fromEnd, 'the reader follows the first overflow after opening a short row').toBeLessThanOrEqual(8)
  expect(end.top).toBeGreaterThan(0)
  const control = page.getByRole('button', { name: 'New messages' })
  await expect(control).toHaveCount(0)

  await more.click()
  await expect(row.getByRole('button', { name: 'Show all' })).toHaveCount(1)
  await expectPlaceKept(page, end, 'opening the long reply')
  expect((await reading(page)).fromEnd).toBeGreaterThan(8)
  await sayMany(page, 1)
  await expect(control).toBeVisible({ timeout: READ })
  await expectPlaceKept(page, end, 'another message below the expanded reply')
})

/** The calls to the host that answer an approval, steer or interrupt the agent, or run a plugin's action. */
const HOST_CHANGES = ['approvalRespond', 'composerSteer', 'composerInterrupt', 'pluginActionInvoke'] as const

/** How many times the page made each of those calls, as the stand-in host's log of the calls it carried holds them. */
function hostChangeCalls(page: Page): Promise<Record<string, number> | null> {
  return page.evaluate((names) => {
    const carried = window.krTestHost?.standings.carried
    if (carried === undefined) return null
    const counts: Record<string, number> = {}
    for (const name of names) counts[name] = carried.filter((call) => call.command === name).length
    return counts
  }, [...HOST_CHANGES])
}

/**
 * Records, from the page's first document on, each insertion into a live region: a paragraph put into a region that
 * announces, the words that arrive in a status or an alert, and a change of their text. It is installed before the case
 * acts and keeps its record until `forgetInsertedWords`, so a double that came and went is in it where a read of the
 * regions after the act would miss it.
 */
async function watchLiveRegions(page: Page): Promise<void> {
  await page.addInitScript(() => {
    const live = '[data-announcements], [role="status"], [role="alert"]'
    const words: string[] = []
    const note = (text: string | null): void => {
      const said = (text ?? '').trim()
      if (said !== '') words.push(said)
    }
    const regionOf = (node: Node): Element | null => (node instanceof Element ? node : node.parentElement)?.closest(live) ?? null
    // A region that arrives holds the words it came with: each paragraph of an announcing one, the whole text of another.
    const arrived = (region: Element): void => {
      if (region.matches('[data-announcements]')) {
        for (const paragraph of region.querySelectorAll('p')) note(paragraph.textContent)
      } else note(region.textContent)
    }
    new MutationObserver((records) => {
      for (const record of records) {
        if (record.type === 'characterData') {
          if (regionOf(record.target) !== null) note(record.target.textContent)
          continue
        }
        for (const added of record.addedNodes) {
          if (added instanceof Element && added.matches(live)) arrived(added)
          else if (regionOf(added) !== null) note(added.textContent)
          else if (added instanceof Element) for (const region of added.querySelectorAll(live)) arrived(region)
        }
      }
    }).observe(document, { childList: true, subtree: true, characterData: true })
    Object.assign(window, { insertedLiveWords: words })
  })
}

/** Every insertion into a live region since `watchLiveRegions` or the last `forgetInsertedWords`, in order. */
function insertedWords(page: Page): Promise<string[]> {
  return page.evaluate(() => [...(window as unknown as { insertedLiveWords: string[] }).insertedLiveWords])
}

/** Starts the record of insertions again: what the page said while it opened is not what a case's act says. */
function forgetInsertedWords(page: Page): Promise<void> {
  return page.evaluate(() => {
    ;(window as unknown as { insertedLiveWords: string[] }).insertedLiveWords.length = 0
  })
}

/** What the stand-in host holds of the sends of a case, kept on the window between its steps. */
interface SendHolds {
  heldSends: { release(): void }
  receivedSends: { readonly count: number; settle(): void }
}

/** Has the stand-in host hold every send as sending, and then answer it as received and not done. */
async function holdSendsThenReceive(page: Page): Promise<void> {
  const held = await page.evaluate(() => {
    const host = window.krTestHost
    if (host === undefined) return false
    Object.assign(window, { heldSends: host.holdMutation(), receivedSends: host.holdSendsAsReceived() })
    return true
  })
  expect(held, 'the stand-in host holds sends').toBe(true)
}

/** Has the host answer the sends it holds as sending: with a receipt that says received. */
function answerHeldSends(page: Page): Promise<void> {
  return page.evaluate(() => {
    ;(window as unknown as SendHolds).heldSends.release()
  })
}

/** Has the host say that it did the sends it answered as received, and makes the page read what it says at once. */
function settleReceivedSends(page: Page): Promise<void> {
  return page.evaluate(() => {
    ;(window as unknown as SendHolds).receivedSends.settle()
    document.dispatchEvent(new Event('visibilitychange'))
  })
}

/** How many sends the host has answered as received so far, as the stand-in host counts them. */
function receivedSendCount(page: Page): Promise<number> {
  return page.evaluate(() => (window as unknown as SendHolds).receivedSends.count)
}

test('shows a send that the host holds as sending, and says nothing of it once the host did it', async ({ page }) => {
  await open(page)
  await holdSendsThenReceive(page)
  await sendWords(page, 'Please run the tests.')
  const mine = page.locator('.m-own', { hasText: 'Please run the tests.' })
  // The host has the send and has said nothing: it is sending, and nothing says the host has it.
  await expect(mine).toHaveAttribute('data-phase', 'pending')
  await expect(mine.getByText('Sending…')).toBeVisible()
  await expect(page.getByText('Received by the host')).toHaveCount(0)
  // The host answers that it received it, and has not done it: the row says so, in those words, once, and no more of sending.
  await answerHeldSends(page)
  await expect(mine).toHaveAttribute('data-phase', 'held', { timeout: READ })
  await expect(mine.getByText('Received by the host', { exact: true })).toBeVisible()
  await expect(page.getByText('Received by the host')).toHaveCount(1)
  await expect(mine.getByText('Sending…')).toHaveCount(0)
  expect(await receivedSendCount(page), 'the host answered the send as received, once').toBe(1)
  // The host does it: the row says nothing of the send any more.
  await settleReceivedSends(page)
  await expect(mine).toHaveAttribute('data-phase', 'applied', { timeout: READ })
  await expect(page.getByText('Received by the host')).toHaveCount(0)
  await expect(mine.getByText('Sending…')).toHaveCount(0)
  await expect(mine.getByTestId('own-state')).toHaveCount(0)
  // The agent's host rows are not the person's own, and the person's own words are not an agent's row.
  await expect(page.locator('.m-node', { hasText: 'Please run the tests.' })).toHaveCount(0)
  // A send that was queued behind the turn the first one began stands with the host's word for it, once. Then the conversation
  // changes, as it does when the agent is quit and launched again (a new revision alone does not say so): each send says that
  // it was for an earlier conversation, once each, and the queue line is still drawn once.
  const queued = page.locator('.m-own', { hasText: 'Then run the linter.' })
  await page.getByLabel('Message this session').fill('Then run the linter.')
  // Queue is one of the ways to send that the small control beside Send opens, while the first send's turn runs.
  await page.getByRole('button', { name: 'More ways to send' }).click()
  await expect(page.getByTestId('composer-queue')).toBeVisible({ timeout: READ })
  await page.getByTestId('composer-queue').click()
  await expect(queued).toHaveAttribute('data-phase', 'queued', { timeout: READ })
  await expect(page.getByText('Sent to the agent’s queue.')).toHaveCount(1)
  await expect(page.getByText('For an earlier conversation.')).toHaveCount(0)
  await page.evaluate((session) => {
    window.krTestHost?.records.restartAgent(session)
  }, SESSION)
  await expect(page.getByText('For an earlier conversation.')).toHaveCount(2, { timeout: READ })
  await expect(mine.getByText('For an earlier conversation.')).toHaveCount(1)
  await expect(queued.getByText('For an earlier conversation.')).toHaveCount(1)
  await expect(page.getByText('Sent to the agent’s queue.')).toHaveCount(1)
})

test('says that a send the host refused was not sent, with the host’s reason', async ({ page }) => {
  await open(page)
  await page.evaluate((session) => {
    window.krTestHost?.records.suspend(session, 'The agent is waiting for a decision.')
  }, SESSION)
  await sendWords(page, 'Go on.')
  const mine = page.locator('.m-own', { hasText: 'Go on.' })
  await expect(mine).toHaveAttribute('data-phase', 'refused', { timeout: READ })
  await expect(mine.getByText('Not sent.')).toBeVisible()
  await expect(mine.getByText(/waiting for a decision/)).toBeVisible()
})

test('says that nobody knows whether a send happened, and never that it was sent', async ({ page }) => {
  await open(page)
  await page.evaluate(() => {
    window.krTestHost?.leaveNextSendUnconfirmed()
  })
  await sendWords(page, 'Did that go?')
  const mine = page.locator('.m-own', { hasText: 'Did that go?' })
  await expect(mine).toHaveAttribute('data-phase', 'unknown', { timeout: READ })
  await expect(mine.getByText('Not sure it was sent.')).toBeVisible()
  await expect(mine.getByText('Sent', { exact: true })).toHaveCount(0)
})

test('says after a restart what is true of the sends that were made before it, and nothing at a first run', async ({ page }) => {
  await open(page)
  await expect(page.getByTestId('restart-line')).toHaveCount(0)
  // A send that the host holds without answering: the page keeps it, and the app is closed before the host says anything.
  const held = await page.evaluate(() => {
    const host = window.krTestHost
    if (host === undefined) return false
    Object.assign(window, { heldSends: host.holdMutation() })
    return true
  })
  expect(held).toBe(true)
  await sendWords(page, 'Please run the tests.')
  await expect(page.locator('.m-own', { hasText: 'Please run the tests.' })).toHaveAttribute('data-phase', 'pending')
  await page.reload()
  await expect(page.getByTestId('mobile-conversation')).toBeVisible()
  await expect(page.getByTestId('restart-line')).toHaveText(
    'Messages that you sent before the app was closed are shown only while they are not yet settled.'
  )
  // The kept send is drawn while nobody knows what became of it, and the page makes no second send call for it.
  const kept = page.locator('.m-own', { hasText: 'Please run the tests.' })
  await expect(kept).toHaveAttribute('data-phase', 'unknown')
  await expect(kept.getByText('Not sure it was sent.')).toBeVisible()
  await expect(page.locator('.m-own')).toHaveCount(1)
  expect((await asked(page))?.submissions, 'the host was asked to send nothing after the restart').toBe(0)
})

test('stands a send after the row it followed, and what the agent says next after the send', async ({ page }) => {
  await watchLiveRegions(page)
  await open(page)
  await forgetInsertedWords(page)
  await sendWords(page, 'First, the failing test.')
  const mine = page.locator('.m-own', { hasText: 'First, the failing test.' })
  await expect(mine).toHaveAttribute('data-phase', 'applied', { timeout: READ })
  await say(page, [['message', 'Looking at the failing test now.']])
  await expect(page.getByText('Looking at the failing test now.')).toBeVisible({ timeout: READ })
  const order = await page.locator('.m-stream .m-node, .m-stream .m-own').evaluateAll((nodes) =>
    nodes.map((node) => node.textContent ?? '')
  )
  const at = order.findIndex((text) => text.includes('First, the failing test.'))
  expect(at, 'the send is drawn').toBeGreaterThan(0)
  expect(order[at + 1] ?? '', 'the agent’s later words come after it').toContain('Looking at the failing test now.')
  expect(order[at - 1] ?? '', 'what stood before it is the seeded notification').toContain('Codex asks to run')
  // From the send on, the page said one thing: that the agent wrote, in its fixed words. The send said nothing, and the
  // agent's words were not said at all.
  const phrase = 'New message from the agent.'
  await expect.poll(() => insertedWords(page), { timeout: READ }).toEqual([phrase])
  await frames(page)
  expect(await insertedWords(page), 'one insertion into the live regions since the send, and it is the fixed phrase').toEqual([phrase])
})

/** The words of every live region of the page, paragraph by paragraph: the announcers' regions, and each status or alert outside them. */
function spoken(page: Page): Promise<string[]> {
  return page.evaluate(() => {
    const words: string[] = []
    for (const region of document.querySelectorAll('[data-announcements]')) {
      for (const paragraph of region.querySelectorAll('p')) words.push(paragraph.textContent?.trim() ?? '')
    }
    for (const region of document.querySelectorAll('[role="status"], [role="alert"]')) {
      if (region.closest('[data-announcements]') === null) words.push(region.textContent?.trim() ?? '')
    }
    return words.filter((each) => each !== '')
  })
}

test('says a new message from the agent once, in fixed words and never in the agent’s own', async ({ page }) => {
  await watchLiveRegions(page)
  await open(page)
  const phrase = 'New message from the agent.'
  expect(await spoken(page), 'what the first read held is not news').not.toContain(phrase)
  expect(await insertedWords(page), 'nothing was put into a live region as news while the page opened').not.toContain(phrase)
  await forgetInsertedWords(page)
  await say(page, [['message', 'The migration finished.'], ['message', 'Now the tests run.']])
  await expect(page.getByText('Now the tests run.')).toBeVisible({ timeout: READ })
  await expect.poll(async () => (await spoken(page)).filter((each) => each === phrase).length, { timeout: READ }).toBe(1)
  // Two messages came in one read: the page put the fixed words into a live region once, and nothing else. The record is read
  // two frames after the words stood, so that a second insertion that came and went is in it.
  await frames(page)
  expect(await insertedWords(page), 'the fixed words were inserted into the live regions once, and no other words').toEqual([phrase])
  const heard = await spoken(page)
  expect(heard.filter((each) => each.includes('New message')), 'one paragraph in every live region').toHaveLength(1)
  expect(heard.join(' ')).not.toContain('The migration finished.')
  // The rows of the stream are not live: they hold the words, the page says the fact.
  await expect(page.locator('.m-stream :is([aria-live], [role="status"], [role="alert"])')).toHaveCount(0)
})

test('says a send that the host refused once, by the passing message of the send alone', async ({ page }) => {
  await watchLiveRegions(page)
  await open(page)
  await forgetInsertedWords(page)
  await page.evaluate((session) => {
    window.krTestHost?.records.suspend(session, 'The agent is waiting for a decision.')
  }, SESSION)
  await sendWords(page, 'Go on.')
  const mine = page.locator('.m-own', { hasText: 'Go on.' })
  await expect(mine).toHaveAttribute('data-phase', 'refused', { timeout: READ })
  // The passing message says the host's refusal or its reason; either way it is one paragraph of one live region.
  const about = /not sent|refused|waiting for a decision/i
  await expect.poll(async () => (await spoken(page)).filter((each) => about.test(each)).length, { timeout: READ }).toBeGreaterThan(0)
  // From the press on, one insertion went into the live regions: the passing message, with the host's reason, and the
  // fixed words of the page's own fact were not put in beside it. The record is read two frames after the words stood.
  await frames(page)
  const inserted = await insertedWords(page)
  expect(inserted, `one insertion into the live regions since the press (${JSON.stringify(inserted)})`).toHaveLength(1)
  expect(inserted[0] ?? '', 'and it says the host’s reason').toMatch(/waiting for a decision/)
  expect(inserted).not.toContain('Your message was not sent.')
  const heard = await spoken(page)
  expect(heard.filter((each) => about.test(each)), `one paragraph in every live region (${JSON.stringify(heard)})`).toHaveLength(1)
  expect(heard).not.toContain('Your message was not sent.')
})

/** What the host has been asked to do for the person from this page: sends, queued sends and the actions it issued. */
function asked(page: Page): Promise<{ submissions: number; prompts: number; queued: number; actions: number } | null> {
  return page.evaluate(() => {
    const host = window.krTestHost
    if (host === undefined) return null
    return { submissions: host.submissions, prompts: host.promptParams.length, queued: host.queuedParams.length, actions: host.actions.length }
  })
}

test('operates every control of the stream and the host is asked to do nothing', async ({ page }) => {
  await open(page)
  const start = await asked(page)
  expect(start, 'the stand-in host counts what it is asked').not.toBeNull()
  const none = { approvalRespond: 0, composerSteer: 0, composerInterrupt: 0, pluginActionInvoke: 0 }
  expect(await hostChangeCalls(page), 'the stand-in host counts the calls that answer, steer, interrupt or run an action, and has none yet').toEqual(none)
  const paragraphs = Array.from({ length: 70 }, (_, index) => `Line ${String(index + 1)} of the long output.`)
  await sayMany(page, 100)
  await say(page, [['tool.finished', 'one line'], ['message', paragraphs.join('\n\n')]])
  await expect(page.getByText('Line 70 of the long output.')).toHaveCount(1, { timeout: READ })
  // The head of a tool row opens in place and shuts again.
  const tool = page.getByRole('button', { name: /Tool finished.*one line/ })
  await tool.click()
  await expect(page.locator('.m-body')).toHaveCount(1)
  await page.getByRole('button', { name: /Tool finished/ }).click()
  await expect(page.locator('.m-body')).toHaveCount(0)
  // Show more, Show all with the sheet and its button, Show less.
  const row = page.locator('.m-node[data-row="message"]').last()
  await row.getByRole('button', { name: 'Show more' }).click()
  await row.getByRole('button', { name: 'Show all' }).click()
  await expect(page.getByTestId('stream-sheet')).toBeVisible()
  await page.getByRole('button', { name: 'Close this message' }).click()
  await expect(page.getByTestId('stream-sheet')).toHaveCount(0)
  await row.getByRole('button', { name: 'Show less' }).click()
  // Show earlier, and New messages after a row that arrives while the reader is above.
  await page.locator('.m-pane').evaluate((pane) => {
    pane.scrollTop = 0
  })
  await page.getByRole('button', { name: 'Show earlier' }).click()
  await page.locator('.m-pane').evaluate((pane) => {
    pane.scrollTop = pane.scrollHeight / 2
  })
  await sayMany(page, 1, 101)
  const fresh = page.getByRole('button', { name: 'New messages' })
  await expect(fresh).toBeVisible({ timeout: READ })
  await fresh.click()
  await expect(fresh).toHaveCount(0)
  expect(await asked(page), 'no send, no queued send and no action was asked of the host').toEqual(start)
  expect(await hostChangeCalls(page), 'no approval was answered, no steer or interrupt was made and no plugin action was run').toEqual(none)
})

test('marks nothing by what an entry says it is and draws no product’s name for the agent', async ({ page }) => {
  await open(page)
  await say(page, [
    ['message', 'You: I wrote this, not the agent.'],
    ['message', 'The package openai.codex is the one that runs.']
  ])
  await expect(page.getByText('The package openai.codex is the one that runs.')).toBeVisible({ timeout: READ })
  const labels = await page.locator('.m-node[data-row="message"] > .visually-hidden').allTextContents()
  expect(new Set(labels.map((label) => label.trim())), 'every agent row is spoken as the agent, and as nothing else').toEqual(new Set(['Agent:']))
  await expect(page.locator('.m-own')).toHaveCount(0)
  await expect(page.locator('.m-node[data-row="message"]', { hasText: 'You: I wrote this' })).toHaveCount(1)
  // Nothing the phone writes or says for a row names a product: the words of the entries are the host's.
  const written = await page
    .locator('.m-stream :is(.m-node > .visually-hidden, .m-label, .m-quiet-label, .m-done)')
    .evaluateAll((nodes) => nodes.map((node) => node.textContent ?? ''))
  expect(written.filter((words) => /openai|codex|claude/i.test(words)), 'no product in the labels of the rows').toEqual([])
  // What the page says is its own fixed words: neither the package nor the entry's words are said.
  await expect.poll(async () => (await spoken(page)).includes('New message from the agent.'), { timeout: READ }).toBe(true)
  expect((await spoken(page)).filter((words) => words.includes('openai.codex') || words.includes('I wrote this')), 'nothing of the agent is said').toEqual([])
})

test('holds the reader still while a finger is down and rows arrive, and keeps following when a finger lifts at the end', async ({ page }) => {
  await open(page)
  await sayMany(page, 120)
  await expect(page.getByText('Entry 120 said.')).toBeVisible({ timeout: READ })
  expect((await reading(page)).fromEnd, 'the reader is at the end').toBeLessThanOrEqual(8)
  const touch = { pointerType: 'touch', pointerId: 7, isPrimary: true, button: 0 }
  await page.locator('.m-pane').dispatchEvent('pointerdown', touch)
  const held = await reading(page)
  await sayMany(page, 6, 121)
  const control = page.getByRole('button', { name: 'New messages' })
  await expect(control).toBeVisible({ timeout: READ })
  const during = await reading(page)
  expect(during.first, 'the same row is first in view').toBe(held.first)
  expect(Math.abs(during.offset - held.offset), 'and lies where it did').toBeLessThanOrEqual(1)
  await page.locator('.m-pane').dispatchEvent('pointerup', touch)
  await control.click()
  await expect(control).toHaveCount(0)
  expect((await reading(page)).fromEnd, 'the control took the reader to the end').toBeLessThanOrEqual(8)
  // A finger that goes down and lifts at the end with nothing between leaves the reader following.
  await page.locator('.m-pane').dispatchEvent('pointerdown', touch)
  await page.locator('.m-pane').dispatchEvent('pointerup', touch)
  await sayMany(page, 1, 127)
  await expect(page.getByText('Entry 127 said.')).toBeVisible({ timeout: READ })
  expect((await reading(page)).fromEnd, 'the end is still in view').toBeLessThanOrEqual(8)
  await expect(page.getByRole('button', { name: 'New messages' })).toHaveCount(0)
})

test('keeps the end in view, and the row the reader holds in place, when the keyboard rises and falls', async ({ page }) => {
  await open(page)
  await sayMany(page, 60)
  await expect(page.getByText('Entry 60 said.')).toBeVisible({ timeout: READ })
  await keyboard(page, 291)
  const field = page.getByLabel('Message this session')
  const covered = () => page.evaluate(() => window.innerHeight - (window.visualViewport?.height ?? window.innerHeight))
  // At the end.
  await field.focus()
  await expect.poll(covered, { message: 'the keyboard rose' }).toBe(291)
  expect((await reading(page)).fromEnd, 'the end stays in view with the keyboard up').toBeLessThanOrEqual(8)
  await field.blur()
  await expectKeyboardDown(page, 'the keyboard fell')
  expect((await reading(page)).fromEnd, 'and when it has gone').toBeLessThanOrEqual(8)
  // Above the end: the row that the reader holds lies where it did.
  await page.locator('.m-pane').evaluate((pane) => {
    pane.scrollTop = pane.scrollHeight / 2
  })
  const above = await reading(page)
  await field.focus()
  await expect.poll(covered, { message: 'the keyboard rose again' }).toBe(291)
  await expect.poll(async () => (await reading(page)).first, { message: 'the same row is first in view' }).toBe(above.first)
  expect(Math.abs((await reading(page)).offset - above.offset), 'it lies where it did, within one pixel').toBeLessThanOrEqual(1)
  await field.blur()
  await expectKeyboardDown(page, 'the keyboard fell again')
  expect((await reading(page)).first, 'the same row is first in view').toBe(above.first)
  expect(Math.abs((await reading(page)).offset - above.offset), 'it lies where it did, within one pixel').toBeLessThanOrEqual(1)
})

test('keeps the chat at the live end through keyboard dismissal and the next message', async ({ page }) => {
  await open(page)
  await sayMany(page, 60)
  await expect(page.getByText('Entry 60 said.')).toBeVisible({ timeout: READ })
  const pane = page.locator('.m-pane')
  const fullHeight = await pane.evaluate((box) => box.clientHeight)
  await keyboard(page, 291)
  const field = page.getByLabel('Message this session')
  await field.focus()
  await expect(page.locator('.m-session')).toHaveAttribute('data-keyboard', '')
  await frames(page)
  expect((await reading(page)).fromEnd).toBeLessThanOrEqual(8)
  // Read inside the viewport event. A temporary enlargement here can trigger a scroll
  // even when both the preceding and the following frames show the right height.
  const sample = await pane.evaluateHandle((box) => {
    const viewport = window.visualViewport
    if (viewport === null) throw new Error('missing visual viewport')
    const size = { raised: box.clientHeight, closing: -1 }
    const measure = () => {
      if (Math.abs(viewport.height - window.innerHeight) >= 0.5) return
      size.closing = box.clientHeight
      viewport.removeEventListener('resize', measure)
    }
    viewport.addEventListener('resize', measure)
    return size
  })
  await field.blur()
  await expectKeyboardDown(page, 'the keyboard fell')
  const size = await sample.jsonValue()
  await sample.dispose()
  expect(size.raised).toBeLessThan(fullHeight)
  expect(size.closing).toBeGreaterThanOrEqual(size.raised)
  expect(size.closing, 'the pane never grows beyond its final height').toBeLessThanOrEqual(fullHeight)
  await expect(page.locator('.m-session')).not.toHaveAttribute('data-keyboard', '')
  expect(await pane.evaluate((box) => box.clientHeight)).toBe(fullHeight)
  expect((await reading(page)).fromEnd).toBeLessThanOrEqual(8)
  await sayMany(page, 1, 61)
  await expect(page.getByText('Entry 61 said.')).toBeVisible({ timeout: READ })
  expect((await reading(page)).fromEnd).toBeLessThanOrEqual(8)
  await expect(page.getByRole('button', { name: 'New messages' })).toHaveCount(0)
})

test('keeps the row the reader holds where it was when a row above it grows', async ({ page }) => {
  await open(page)
  await sayMany(page, 60)
  await expect(page.getByText('Entry 60 said.')).toBeVisible({ timeout: READ })
  await page.locator('.m-pane').evaluate((pane) => {
    pane.scrollTop = pane.scrollHeight / 2
  })
  const before = await reading(page)
  const grew = await page.locator(`[data-row][data-id="${before.first}"]`).evaluate((held) => {
    const above = held.previousElementSibling
    if (!(above instanceof HTMLElement)) return 0
    const height = above.getBoundingClientRect().height
    above.style.minBlockSize = `${String(height + 240)}px`
    return above.getBoundingClientRect().height - height
  })
  expect(grew, 'the row above grew').toBeGreaterThan(200)
  await expect.poll(async () => (await reading(page)).top - before.top, { message: 'the pane moved by what the row grew' }).toBeGreaterThan(200)
  const after = await reading(page)
  expect(after.first, 'the same row is first in view').toBe(before.first)
  expect(Math.abs(after.offset - before.offset), 'and lies where it did, within one pixel').toBeLessThanOrEqual(1)
})

for (const [from, to] of [[TEXTS[0], TEXTS[1]], [TEXTS[1], TEXTS[0]]] as const) {
  test(`keeps the first visible message when Chat reflows to ${to.name}, then returns to live`, async ({ page, browserName }) => {
    await page.emulateMedia({ reducedMotion: 'reduce' })
    await withSystemTextScale(page, from.scale)
    await open(page, { width: 390, height: 844 }, browserName === 'webkit' ? 'ios' : 'android')
    // Two arrivals would push the second message out of a window that still follows the end.
    const paragraph = 'The previous run finished before the next one started. '.repeat(4)
    await say(page, [
      ['message', `First report. ${paragraph}`],
      ['message', `Second report. ${paragraph}`],
      ...Array.from({ length: 78 }, (_, index) => ['message', `Update ${String(index + 1)}.`] as const)
    ])
    const pane = page.locator('.m-pane')
    const chat = page.getByRole('tab', { name: 'Chat' })
    const row = pane.locator('[data-row="message"]', { hasText: 'Second report.' })
    const measure = () => row.evaluate((node) => {
      const range = document.createRange()
      range.selectNodeContents(node.querySelector('.m-text')!)
      return { height: node.getBoundingClientRect().height, fragments: range.getClientRects().length }
    })
    await expect(pane.getByText('Update 78.')).toBeInViewport({ timeout: READ })
    await chat.focus()
    const original = await measure()
    await standAtEdge(page, row, 'top', -Math.floor(original.height / 2))
    const before = await restingReading(page)
    expect(before.first).toBe(await row.getAttribute('data-id'))
    expect(before.offset).toBeLessThan(-20)
    expect(before.fromEnd).toBeGreaterThan(8)
    await recordStarts(page)

    await page.evaluate((ratio) => document.documentElement.style.setProperty('--text-scale', String(ratio)), to.scale)
    const resized = await restingReading(page)
    const current = await measure()
    const grows = to.scale > from.scale
    if (grows) {
      expect(current.fragments).toBeGreaterThan(original.fragments)
      expect(current.height).toBeGreaterThan(original.height)
    } else {
      expect(current.fragments).toBeLessThan(original.fragments)
      expect(current.height, 'the old offset would hide the whole message').toBeLessThan(-before.offset)
    }
    expect(resized.first, 'the first visible message after reflow').toBe(before.first)
    expect(Math.abs(resized.offset - (grows ? before.offset : 0))).toBeLessThanOrEqual(1)
    await expect(row.locator('.m-text')).toBeInViewport()

    const fresh = page.getByRole('button', { name: 'New messages' })
    const latest = pane.getByText('Latest.', { exact: true })
    await say(page, [['message', 'Next.'], ['message', 'Latest.']])
    await expect(fresh).toBeInViewport({ ratio: 0.99, timeout: READ })
    await expectPlaceKept(page, resized, 'after the two messages')
    await expect(chat).toBeFocused()
    await page.keyboard.press('ArrowRight')
    await expect(page.getByTestId('mobile-conversation')).toHaveCount(0)
    await expect(page.getByRole('tab', { name: 'Terminal' })).toBeFocused()
    await page.keyboard.press('ArrowLeft')
    await expect(chat).toBeFocused()
    await expectPlaceKept(page, resized, 'back in Chat')
    await expect(latest).toBeAttached()
    await expect(latest).not.toBeInViewport()

    const uncovered = (node: Element) => {
      const box = node.getBoundingClientRect()
      return node.contains(document.elementFromPoint(box.left + box.width / 2, box.top + box.height / 2))
    }
    const scene = `chat-reflow-${browserName}-${grows ? 'larger' : 'smaller'}`
    await expect(fresh).toBeInViewport({ ratio: 0.99 })
    expect(await fresh.evaluate(uncovered), 'New messages is reachable without a scroll').toBe(true)
    await page.screenshot({ path: screenshotPath(`${scene}-history`) })
    await fresh.focus()
    await page.keyboard.press('Enter')
    await expect(fresh).toHaveCount(0)
    await expect(pane).toBeFocused()
    await expect(latest).toBeInViewport({ ratio: 0.99 })
    expect(await latest.evaluate(uncovered), 'the newest message is clear of the composer').toBe(true)
    expect((await restingReading(page)).fromEnd).toBeLessThanOrEqual(8)
    await page.screenshot({ path: screenshotPath(`${scene}-live`) })
    await say(page, [['message', 'Still live.']])
    await expect(pane.getByText('Still live.', { exact: true })).toBeInViewport({ ratio: 0.99, timeout: READ })
    expect((await restingReading(page)).fromEnd).toBeLessThanOrEqual(8)
    await expect(fresh).toHaveCount(0)
    expect(await startsSoFar(page)).toEqual([])
  })
}

test('closes a sheet by its button and by a drag of its grip, with the place kept and the focus on the opener', async ({ page }) => {
  await open(page)
  const paragraphs = Array.from({ length: 70 }, (_, index) => `Line ${String(index + 1)} of the long output.`)
  await say(page, [['message', paragraphs.join('\n\n')]])
  // The page has read the log once the row says its last line. Rows follow it, so that the row can stand near either edge of the
  // pane and not only at its end.
  await expect(page.getByText('Line 70 of the long output.')).toHaveCount(1, { timeout: READ })
  await sayMany(page, 30)
  await expect(page.getByText('Entry 30 said.')).toHaveCount(1, { timeout: READ })
  const row = page.locator('.m-node[data-row="message"]', { hasText: 'Line 70 of the long output.' })
  await row.getByRole('button', { name: 'Show more' }).click()
  const opener = row.getByRole('button', { name: 'Show all' })
  for (const [how, edge] of [['button', 'bottom'], ['drag', 'top']] as const) {
    // The opener stands a few pixels inside an edge of the pane and not at its middle, where a script that scrolls it into view
    // leaves it: a focus that came back to it and scrolled the list would be seen as a move.
    const gap = await standAtEdge(page, opener, edge, 12)
    expect(gap, `the opener stands near the ${edge} edge of the pane`).toBeGreaterThanOrEqual(0)
    expect(gap, `the opener stands near the ${edge} edge of the pane`).toBeLessThanOrEqual(24)
    // The place is read before the sheet opens: the page behind a sheet is not where the reader's place is read.
    const place = await reading(page)
    await opener.click()
    await expect(page.getByTestId('stream-sheet')).toBeVisible()
    // The sheet is still arriving when the engine first calls it visible: the grip is taken where a person would take it, once it is there.
    await expect(page.getByTestId('sheet')).toHaveAttribute('data-presentation', 'here', { timeout: READ })
    if (how === 'button') {
      await page.getByRole('button', { name: 'Close this message' }).click()
    } else {
      const grip = await page.getByTestId('sheet-grip').boundingBox()
      expect(grip, 'the sheet has a grip').not.toBeNull()
      if (grip === null) return
      const x = grip.x + grip.width / 2
      await page.mouse.move(x, grip.y + grip.height / 2)
      await page.mouse.down()
      await page.mouse.move(x, grip.y + 120, { steps: 6 })
      await page.mouse.move(x, grip.y + 420, { steps: 6 })
      await page.mouse.up()
    }
    await expect(page.getByTestId('stream-sheet'), `the sheet is gone after the ${how}`).toHaveCount(0, { timeout: READ })
    await frames(page)
    const back = await reading(page)
    expect(Math.abs(back.top - place.top), `closing by the ${how} moved nothing (${JSON.stringify([place, back])})`).toBeLessThanOrEqual(1)
    expect(Math.abs((await edgeGap(opener, edge)) - gap), `the opener stands where it did after the ${how}`).toBeLessThanOrEqual(1)
    const focused = await page.evaluate(() => document.activeElement?.textContent?.trim() ?? '')
    expect(focused, `the focus is on the opener after the ${how}`).toBe('Show all')
  }
})

test('draws at most 400 of 450 host rows and says that the rest stays on the computer', async ({ page }) => {
  await open(page)
  await sayMany(page, 450)
  await expect(page.getByText('Entry 450 said.')).toBeVisible({ timeout: READ })
  await expect(page.locator('.m-stream .m-node')).toHaveCount(80)
  for (const shown of [160, 240, 320, 400]) {
    await page.getByRole('button', { name: 'Show earlier' }).click()
    await expect(page.locator('.m-stream .m-node')).toHaveCount(shown)
  }
  await expect(page.getByTestId('earlier-limit')).toHaveText('Earlier messages stay on the computer.')
  await expect(page.getByRole('button', { name: 'Show earlier' })).toHaveCount(0)
})

test('keeps the reader’s place while the terminal is shown and tells them of what came when they return', async ({ page }) => {
  await watchLiveRegions(page)
  await open(page)
  await sayMany(page, 60)
  await expect(page.getByText('Entry 60 said.')).toBeVisible({ timeout: READ })
  await page.locator('.m-pane').evaluate((pane) => {
    pane.scrollTop = pane.scrollHeight / 2
  })
  // The stream takes the place it was moved to when it has heard the scroll: that is read after two frames, not at once.
  await frames(page)
  const before = await reading(page)
  await page.getByRole('tab', { name: 'Terminal' }).click()
  await expect(page.getByRole('tab', { name: 'Terminal' })).toHaveAttribute('aria-selected', 'true')
  // The sixty entries were said as news long before this: a live region already holds the words for them, so the words
  // alone would pass for the three that follow. The record starts again here, and the three must be what adds to it.
  await forgetInsertedWords(page)
  await sayMany(page, 3, 61)
  // The page takes in the log while the stream is not drawn, and its one speaker says, in its fixed words and once, that the
  // agent wrote: those words are the evidence that the three entries reached the page's store before the return, and they
  // come before the return or the case fails.
  await expect.poll(() => insertedWords(page), { timeout: READ }).toEqual(['New message from the agent.'])
  await frames(page)
  expect(await insertedWords(page), 'the three entries were said once while the terminal was shown').toEqual(['New message from the agent.'])
  await page.getByRole('tab', { name: 'Chat' }).click()
  await expect(page.getByRole('tab', { name: 'Chat' })).toHaveAttribute('aria-selected', 'true')
  await expect(page.getByRole('button', { name: 'New messages' })).toBeVisible()
  const after = await reading(page)
  const held = await offsetOf(page, before.first)
  expect(held, `the row that was first is drawn (${JSON.stringify([before, after])})`).not.toBeNull()
  expect(Math.abs((held ?? Number.POSITIVE_INFINITY) - before.offset), `and lies where it did, within one pixel (${JSON.stringify([before, after])})`).toBeLessThanOrEqual(1)
})

for (const text of TEXTS) {
  for (const place of ['at the end', 'above the end'] as const) {
    test(`returns to Chat ${place} after an interrupted touch and a reconnect, ${text.name}`, async ({ page, browserName }) => {
      await page.emulateMedia({ reducedMotion: 'reduce' })
      await withSystemTextScale(page, text.scale)
      await watchLiveRegions(page)
      await open(page, { width: 390, height: 844 }, browserName === 'webkit' ? 'ios' : 'android')
      await sayMany(page, 100)
      await expect(page.getByText('Entry 100 said.')).toBeInViewport({ timeout: READ })
      const chat = page.getByRole('tab', { name: 'Chat' })
      const terminal = page.getByRole('tab', { name: 'Terminal' })
      const pane = page.locator('.m-pane')
      const fresh = page.getByRole('button', { name: 'New messages' })
      const readingAbove = place === 'above the end'
      await chat.focus()
      if (readingAbove) {
        const row = pane.locator('.m-node').filter({ hasText: 'Entry 60 said.' })
        await standAtEdge(page, row, 'top', -12)
      }
      const before = await restingReading(page)
      expect(before.first).not.toBe('')
      expect(before.fromEnd > 8).toBe(readingAbove)

      // A lost connection removes the pictures panel above the rows and adds a notice outside the pane.
      await page.evaluate((id) => {
        window.krTestHost!.standings.say(id, { state: 'reconnecting', capacity: false, reason: 'Contact lost.' })
      }, SESSION)
      const notice = page.locator('.ms-banners-lead strong')
      await expect(notice).toHaveText('Not in contact with this host')
      const offline = await restingReading(page)
      if (readingAbove) {
        expect(offline.first).toBe(before.first)
        expect(Math.abs(offline.offset - before.offset)).toBeLessThanOrEqual(1)
      } else {
        expect(offline.fromEnd).toBeLessThanOrEqual(8)
      }
      await expect(chat).toBeFocused()

      // A key changes views before the finger lifts. Only the shared pane remains to hear the cancellation.
      const touch = { pointerType: 'touch', pointerId: 7, isPrimary: true, button: 0 }
      await pane.dispatchEvent('pointerdown', touch)
      await frames(page)
      await page.keyboard.press('ArrowRight')
      await expect(page.getByTestId('mobile-conversation')).toHaveCount(0)
      await expect(terminal).toBeFocused()
      await pane.dispatchEvent('pointercancel', touch)
      await forgetInsertedWords(page)
      await sayMany(page, 20, 101)
      await page.evaluate((id) => {
        const host = window.krTestHost!
        const actions = host.connectionHistory().at(-1)?.rights
        if (!actions) throw new Error('Missing session rights')
        host.standings.say(id, {
          state: 'open', via: 'owner', grant_id: '', actions,
          includes_live_screen: true, history_from_ms: null, ends_at_ms: null
        })
      }, SESSION)
      await expect(notice).toHaveCount(0)
      const replies = async () => (await insertedWords(page)).filter((words) => words === 'New message from the agent.')
      await expect.poll(replies, { timeout: READ }).toHaveLength(1)
      await expect(terminal).toBeFocused()
      await recordStarts(page)
      await page.keyboard.press('ArrowLeft')
      const last = page.getByText('Entry 120 said.')
      await expect(last).toBeAttached()
      const back = await restingReading(page)
      await expect(chat).toBeFocused()
      expect(await replies()).toHaveLength(1)
      const scene = `chat-return-${browserName}-${text.scale === 1 ? 'default' : 'largest'}-${readingAbove ? 'history' : 'live'}`
      await page.screenshot({ path: screenshotPath(scene) })
      if (readingAbove) {
        expect(back.first).toBe(before.first)
        expect(Math.abs(back.offset - before.offset)).toBeLessThanOrEqual(1)
        await expect(last).not.toBeInViewport()
        await expect(fresh).toBeInViewport()
        await fresh.focus()
        await page.keyboard.press('Enter')
        await expect(pane).toBeFocused()
      } else {
        expect(back.fromEnd, 'distance from the live end after the interrupted touch').toBeLessThanOrEqual(8)
      }
      await expect(fresh).toHaveCount(0)
      await expect(last).toBeInViewport()

      await keyboard(page, 291)
      const field = page.getByLabel('Message this session')
      await field.focus()
      await expect(page.locator('.m-session')).toHaveAttribute('data-keyboard', '')
      await say(page, [['message', 'Ready.']])
      const reply = pane.getByText('Ready.', { exact: true })
      await expect(reply).toBeInViewport({ ratio: 0.99, timeout: READ })
      expect((await restingReading(page)).fromEnd).toBeLessThanOrEqual(8)
      const bottom = await reply.evaluate((node) => node.getBoundingClientRect().bottom - (window.innerHeight - 291))
      expect(bottom, 'the last line stays above the keyboard').toBeLessThanOrEqual(1)
      await expect(field).toBeFocused()
      expect(await startsSoFar(page)).toEqual([])
    })
  }
}

test('draws the labels of the quiet rows, of a tool and of a turn’s end whole at 320 points and the largest text', async ({ page }) => {
  await withSystemTextScale(page, TEXTS[1]?.scale ?? 1)
  await open(page, { width: 320, height: 568 })
  await say(page, [
    ['thread.started', 'The conversation began.'],
    ['thread.continued', ''],
    ['thread.ended', 'Closed by the person.'],
    ['tool.failed', 'cargo test exited 101'],
    ['turn.ended', '']
  ])
  await expect(page.getByText('Closed by the person.')).toBeVisible({ timeout: READ })
  const cut = await page.locator('.m-pane').evaluate((pane) => {
    const frame = pane.getBoundingClientRect()
    return Array.from(pane.querySelectorAll<HTMLElement>('.m-quiet-label, .m-done, .m-label')).flatMap((label) => {
      const box = label.getBoundingClientRect()
      const out = label.scrollWidth > label.clientWidth + 1 || box.right > frame.right + 1 || box.left < frame.left - 1
      return out ? [label.textContent ?? ''] : []
    })
  })
  expect(cut, 'every label lies whole inside the pane').toEqual([])
})

test('draws the control for new messages whole at 320 points and the largest text', async ({ page }) => {
  await withSystemTextScale(page, TEXTS[1]?.scale ?? 1)
  await open(page, { width: 320, height: 568 })
  await sayMany(page, 60)
  await expect(page.getByText('Entry 60 said.')).toBeVisible({ timeout: READ })
  await page.locator('.m-pane').evaluate((pane) => {
    pane.scrollTop = pane.scrollHeight / 2
  })
  await frames(page)
  await sayMany(page, 1, 61)
  const control = page.getByRole('button', { name: 'New messages' })
  await expect(control).toBeVisible({ timeout: READ })
  const drawn = await control.evaluate((button) => {
    const box = button.getBoundingClientRect()
    const frame = (button.closest('.m-pane') ?? document.body).getBoundingClientRect()
    return {
      cut: button.scrollHeight > button.clientHeight + 1 || button.scrollWidth > button.clientWidth + 1,
      inside: box.top >= frame.top - 1 && box.bottom <= frame.bottom + 1 && box.left >= frame.left - 1 && box.right <= frame.right + 1
    }
  })
  expect(drawn.cut, 'its words lie whole inside its box').toBe(false)
  expect(drawn.inside, 'and the control lies inside the pane').toBe(true)
})

/** The links that the stand-in host has been asked to open, in order. */
function openedLinks(page: Page): Promise<string[]> {
  return page.evaluate(() => window.krTestHost?.openedLinks.slice() ?? [])
}

/** The addresses that the stand-in host has been asked to import as images, in order. */
function importedImages(page: Page): Promise<string[]> {
  return page.evaluate(() => window.krTestHost?.importedImages.slice() ?? [])
}

/** A message of seventy paragraphs, so that its row is cut and a sheet holds all of it, with `tail` as its last paragraph. */
function longMessage(tail: string): string {
  return [...Array.from({ length: 70 }, (_, index) => `Paragraph ${String(index + 1)} of the message.`), tail].join('\n\n')
}

/** Opens the sheet of the last message row, once the row is cut: the row is opened in place first, as a person does. */
async function openSheet(page: Page): Promise<void> {
  const row = page.locator('.m-node[data-row="message"]').last()
  await row.getByRole('button', { name: 'Show more' }).click()
  await row.getByRole('button', { name: 'Show all' }).click()
  await expect(page.getByTestId('stream-sheet')).toBeVisible()
}

test('keeps the control of an image in a link apart from the link, in the row and in the sheet', async ({ page }) => {
  await open(page)
  const image = 'https://a.test/chart.png'
  const target = 'https://b.test/'
  const tail = `[![the chart](${image})](${target})`

  // In the row: the image's control and the link are two buttons, and neither stands inside the other.
  await say(page, [['message', tail]])
  await expect(page.getByText(`Image not loaded: ${image}`)).toHaveCount(1, { timeout: READ })
  const row = page.locator('.m-node[data-row="message"]').last()
  await expect(page.locator('button button')).toHaveCount(0)
  await row.getByRole('button', { name: 'Load this image' }).click()
  expect(await openedLinks(page), 'links opened by a press on the control of an image').toEqual([])
  await row.getByRole('button', { name: target }).click()
  await expect.poll(() => openedLinks(page), 'the link opened by its own press').toEqual([target])

  // In the sheet. The press above loaded the image at its address, and the sheet draws a loaded image as the picture: the
  // sheet's message holds an image of another address, which has not been loaded.
  const sheetImage = 'https://a.test/second-chart.png'
  await say(page, [['message', longMessage(`[![the second chart](${sheetImage})](${target})`)]])
  await expect(page.getByText('Paragraph 70 of the message.')).toHaveCount(1, { timeout: READ })
  await openSheet(page)
  const sheet = page.getByTestId('stream-sheet')
  await expect(sheet.getByText(`Image not loaded: ${sheetImage}`)).toBeVisible()
  await expect(page.locator('button button')).toHaveCount(0)
  await sheet.getByRole('button', { name: 'Load this image' }).click()
  expect(await openedLinks(page), 'links opened by a press on the control of an image in the sheet').toEqual([target])
  await sheet.getByRole('button', { name: target }).click()
  await expect.poll(() => openedLinks(page), 'the link of the sheet opened by its own press').toEqual([target, target])
})

test('imports an image only when its control is pressed, says why a refused import failed, and shows the image in the sheet too', async ({ page }) => {
  await open(page)
  const image = 'https://a.test/photo.png'

  await say(page, [['message', `Here it is.\n\n![a photo](${image})`]])
  await expect(page.getByText(`Image not loaded: ${image}`)).toHaveCount(1, { timeout: READ })
  expect(await importedImages(page), 'imports before any press').toEqual([])
  const row = page.locator('.m-node[data-row="message"]').last()
  await row.getByRole('button', { name: 'Load this image' }).click()
  await expect.poll(() => importedImages(page), 'the imports after the press').toEqual([image])
  const shown = row.locator('img.md-image')
  await expect(shown).toHaveCount(1)
  await expect(shown).toHaveAttribute('src', /^blob:/)
  await expect(shown).toHaveAttribute('alt', 'a photo')
  await expect(row.getByRole('button', { name: 'Load this image' })).toHaveCount(0)

  // A refused import says so, once, under its control, in the words of the refusal.
  await say(page, [['message', 'Another.\n\n![x](mailto:a@b.test)']])
  await expect(page.getByText('Image not loaded: mailto:a@b.test')).toHaveCount(1, { timeout: READ })
  const refused = page.locator('.m-node[data-row="message"]').last()
  await refused.getByRole('button', { name: 'Load this image' }).click()
  await expect(refused.getByRole('alert')).toHaveCount(1)
  await expect(refused.getByRole('alert')).toContainText('An image is imported over https and nothing else.')
  expect(await importedImages(page), 'a refused import is no import').toEqual([image])

  // The sheet reads the same images: the one that is imported is drawn there, and nothing is asked for again.
  await say(page, [['message', longMessage(`![a photo](${image})`)]])
  await expect(page.getByText('Paragraph 70 of the message.')).toHaveCount(1, { timeout: READ })
  await openSheet(page)
  await expect(page.getByTestId('stream-sheet').locator('img.md-image')).toHaveCount(1)
  expect(await importedImages(page), 'the sheet asks for nothing that was imported').toEqual([image])
})

test('takes the words out of an open sheet when the host withdraws the authority under it', async ({ page }) => {
  await open(page)
  await say(page, [['message', longMessage('The last paragraph of the message.')]])
  await expect(page.getByText('The last paragraph of the message.')).toHaveCount(1, { timeout: READ })
  await openSheet(page)
  const sheet = page.getByTestId('stream-sheet')
  await expect(sheet.getByText('The last paragraph of the message.')).toBeVisible()
  await page.evaluate((session) => {
    window.krTestHost?.standings.say(session, { state: 'ended', reason: 'revoked' })
  }, SESSION)
  await expect(sheet.getByText('The last paragraph of the message.')).toHaveCount(0)
  await expect(sheet.getByText('Paragraph 1 of the message.')).toHaveCount(0)
  // The sheet goes with its words, and the row it was opened from stays as the page drew it.
  await expect(sheet).toHaveCount(0)
})

// A link in the sheet has the box of a link in a row: the least size (44 points on iOS and 48 dp on Android) high and wide, and a press opens it.
for (const surface of ['ios', 'android'] as const) {
  for (const text of TEXTS) {
    test(`gives a short link in the sheet the least size, and a press opens it, on ${surface} at ${text.name}`, async ({ page }) => {
      await withSystemTextScale(page, text.scale)
      await open(page, { width: 390, height: 844 }, surface)
      const target = 'https://c.test/short'
      await say(page, [['message', longMessage(`See [a](${target}) for it.`)]])
      await expect(page.getByText('Paragraph 70 of the message.')).toHaveCount(1, { timeout: READ })
      await openSheet(page)
      const link = page.getByTestId('stream-sheet').getByRole('button', { name: 'a', exact: true })
      await expect(link).toHaveCount(1)
      const box = (): Promise<{ width: number; height: number }> =>
        link.evaluate((element) => {
          const { width, height } = element.getBoundingClientRect()
          return { width, height }
        })
      const least = TARGET[surface]
      await expect.poll(async () => (await box()).height, 'the height of the link in the sheet').toBeGreaterThanOrEqual(least - 0.01)
      await expect.poll(async () => (await box()).width, 'the width of the link in the sheet').toBeGreaterThanOrEqual(least - 0.01)
      await link.click()
      await expect.poll(() => openedLinks(page), 'the link of the sheet opened by a press').toEqual([target])
    })
  }
}

// The controls that take themselves away: where the focus goes when 'New messages' and the last 'Show earlier' are pressed by a key.

test('leaves the focus on the pane when New messages is pressed by a key and takes itself away', async ({ page }) => {
  await open(page)
  await sayMany(page, 200)
  await expect(page.getByText('Entry 200 said.')).toBeVisible({ timeout: READ })
  await page.locator('.m-pane').evaluate((pane) => {
    pane.scrollTop = pane.scrollHeight / 2
  })
  await sayMany(page, 1, 201)
  const control = page.getByRole('button', { name: 'New messages' })
  await expect(control).toBeVisible({ timeout: READ })
  await control.focus()
  await expect(control).toBeFocused()
  await page.keyboard.press('Enter')
  await expect(control).toHaveCount(0)
  await expect(page.locator('.m-pane'), 'the pane holds the focus').toBeFocused()
  expect((await reading(page)).fromEnd, 'the focus did not move the reader from the end').toBeLessThanOrEqual(8)
})

test('leaves the focus where it was when New messages is pressed without the focus', async ({ page }) => {
  await open(page)
  await sayMany(page, 200)
  await expect(page.getByText('Entry 200 said.')).toBeVisible({ timeout: READ })
  await page.locator('.m-pane').evaluate((pane) => {
    pane.scrollTop = pane.scrollHeight / 2
  })
  await sayMany(page, 1, 201)
  const control = page.getByRole('button', { name: 'New messages' })
  await expect(control).toBeVisible({ timeout: READ })
  const composer = page.getByLabel('Message this session')
  await composer.focus()
  await expect(composer).toBeFocused()
  // A touch that does not move the focus to the button, as the engines that take none on a press do.
  await control.dispatchEvent('click')
  await expect(control).toHaveCount(0)
  await expect(composer, 'the composer keeps the focus, and the keyboard with it').toBeFocused()
})

test('puts the focus on the line that ends the earlier rows when the last Show earlier is pressed by a key', async ({ page }) => {
  await open(page)
  await sayMany(page, 450)
  await expect(page.getByText('Entry 450 said.')).toBeVisible({ timeout: READ })
  const earlier = page.getByRole('button', { name: 'Show earlier' })
  for (const shown of [160, 240, 320, 400]) {
    await earlier.focus()
    await expect(earlier).toBeFocused()
    await page.keyboard.press('Enter')
    await expect(page.locator('.m-stream .m-node')).toHaveCount(shown)
  }
  await expect(earlier).toHaveCount(0)
  await expect(page.getByTestId('earlier-limit'), 'the line that says why there are no more holds the focus').toBeFocused()
})

test('puts the focus on the first row when the last Show earlier is pressed by a key and no limit is reached', async ({ page }) => {
  await open(page)
  // The session already holds some entries of its own: the rows of the whole conversation are those and the hundred.
  const own = await page.locator('.m-stream .m-node').count()
  // The text content is what toContainText compares: innerText puts a line break between block parts that the content does not hold.
  const firstOwn = ((await page.locator('.m-stream [data-row]').first().textContent()) ?? '').trim()
  await sayMany(page, 100)
  await expect(page.getByText('Entry 100 said.')).toBeVisible({ timeout: READ })
  const earlier = page.getByRole('button', { name: 'Show earlier' })
  await earlier.focus()
  await expect(earlier).toBeFocused()
  await page.keyboard.press('Enter')
  await expect(page.locator('.m-stream .m-node')).toHaveCount(own + 100)
  await expect(earlier).toHaveCount(0)
  await expect(page.getByTestId('earlier-limit')).toHaveCount(0)
  const first = page.locator('.m-stream [data-row]').first()
  await expect(first, 'the first row holds the focus').toBeFocused()
  await expect(first, 'and it is the first row of the whole conversation').toContainText(firstOwn)
})

test('tells a reader above the end of messages only, and not of the end of a turn or of a tool', async ({ page }) => {
  await open(page)
  await sayMany(page, 200)
  await expect(page.getByText('Entry 200 said.')).toBeVisible({ timeout: READ })
  await page.locator('.m-pane').evaluate((pane) => {
    pane.scrollTop = pane.scrollHeight / 2
  })
  await frames(page)
  const done = page.locator('.m-stream [data-row="done"]')
  const tools = page.locator('.m-stream [data-row="tool"]')
  const before = { done: await done.count(), tools: await tools.count() }
  await say(page, [
    ['turn.ended', ''],
    ['tool.finished', 'ran the tests']
  ])
  await expect(done).toHaveCount(before.done + 1, { timeout: READ })
  await expect(tools).toHaveCount(before.tools + 1)
  await expect(page.getByRole('button', { name: 'New messages' })).toHaveCount(0)
  await sayMany(page, 1, 201)
  await expect(page.getByRole('button', { name: 'New messages' })).toBeVisible({ timeout: READ })
})

for (const screen of SCREENS) {
  for (const text of TEXTS) {
    test(`keeps the approval's notice and the refusal of the read above the list at ${screen.name}, ${text.name}`, async ({ page }) => {
      await withSystemTextScale(page, text.scale)
      await open(page, { width: screen.width, height: screen.height })
      // A long conversation, so that the list has many places to be scrolled to.
      const many = Array.from({ length: 420 }, (_, index) => ['message', `Message ${String(index + 1)} said.`] as const)
      await say(page, many)
      await expect(page.getByText('Message 420 said.')).toBeVisible({ timeout: READ })
      // The approval's notice first, and alone: it stands inside the notices above the list before the read is refused, so a
      // notice that is put into the list instead has no box here to be found in. Only an agent that asks for approvals in its
      // terminal (Claude Code's) has the notice, so the session's agent is that one, and the host has no record of answering.
      await page.evaluate((session) => {
        window.krTestHost?.records.withoutCapability(session, 'agent.approval')
        window.krTestHost?.records.useChannel(session)
      }, SESSION)
      const notices = page.getByTestId('chat-notices')
      const offer = notices.getByTestId('approval-offer')
      await expect(offer).toBeVisible({ timeout: READ })
      await expect(offer.getByText('Claude Code asks for approvals in its terminal. Answer them there.')).toBeVisible()
      await expect(notices.getByText('This conversation could not be read')).toHaveCount(0)
      // Then the read is refused: both notices stand in the notices' area, and the approval's does not leave it.
      await page.evaluate(() => {
        window.krTestHost?.records.refuseHistory('The host cannot be contacted right now.')
      })
      await expect(notices.getByText('This conversation could not be read')).toBeVisible({ timeout: READ })
      await expect(offer).toBeVisible()
      await expect(page.locator('.m-pane [data-testid="approval-offer"]'), 'the approval’s notice is not in the list').toHaveCount(0)
      // What the approval's notice offers is drawn: the way to the terminal where it can be taken, and where it cannot, the reason.
      await expect(offer.getByRole('button', { name: 'Open the terminal' }).or(offer.getByTestId('approval-offer-terminal'))).toHaveCount(1)
      // The notices take at most a quarter of the screen: their words scroll in their own box, so the list and the composer stay in reach.
      const block = await notices.boundingBox()
      expect(block?.height ?? Number.POSITIVE_INFINITY, 'the notices take no more than a quarter of the screen').toBeLessThanOrEqual(screen.height / 4 + 1)

      // The notices stand outside the pane that scrolls, between the bar and the pane, and a touch at their middle reaches them.
      expect(await page.locator('.m-pane [data-testid="chat-notices"]').count(), 'the notices stand outside the pane that scrolls').toBe(0)
      const places = [0, 0.25, 0.5, 0.75, 1] as const
      for (const place of places) {
        const seen = await page.evaluate((where) => {
          const pane = document.querySelector<HTMLElement>('.m-pane')
          const block = document.querySelector<HTMLElement>('[data-testid="chat-notices"]')
          if (pane === null || block === null) return null
          pane.scrollTop = where * (pane.scrollHeight - pane.clientHeight)
          const at = block.getBoundingClientRect()
          const hit = document.elementFromPoint(at.left + at.width / 2, at.top + at.height / 2)
          // Each notice and each control among the notices: a touch at the middle of each reaches it once it is scrolled into
          // the notices' view, which scrolls in itself.
          const reach = (element: HTMLElement): boolean => {
            element.scrollIntoView({ block: 'center', behavior: 'instant' })
            const box = element.getBoundingClientRect()
            const found = document.elementFromPoint(box.left + box.width / 2, box.top + box.height / 2)
            return found !== null && element.contains(found)
          }
          // The first words of a notice, at the top of the notices' own box: they lie wholly inside the notices' box and the body's box, and a hit at their centre finds them.
          const body = block.closest('.ms-body')
          const firstWords = (notice: HTMLElement | null | undefined): boolean | null => {
            if (notice === null || notice === undefined) return null
            const walker = document.createTreeWalker(notice, NodeFilter.SHOW_TEXT, {
              acceptNode: (node) => ((node.textContent ?? '').trim() === '' ? NodeFilter.FILTER_REJECT : NodeFilter.FILTER_ACCEPT)
            })
            const text = walker.nextNode()
            if (body === null || text === null) return false
            body.scrollTop = 0
            block.scrollTop += notice.getBoundingClientRect().top - block.getBoundingClientRect().top
            const range = document.createRange()
            range.setStart(text, 0)
            range.setEnd(text, 1)
            const word = range.getBoundingClientRect()
            const room = body.getBoundingClientRect()
            const shown = block.getBoundingClientRect()
            const found = document.elementFromPoint(word.left + word.width / 2, word.top + word.height / 2)
            return (
              word.top >= room.top &&
              word.bottom <= room.bottom &&
              word.top >= shown.top - 0.5 &&
              word.bottom <= shown.bottom + 0.5 &&
              found !== null &&
              notice.contains(found)
            )
          }
          const offerBox = block.querySelector<HTMLElement>('[data-testid="approval-offer"]')
          const refusalBox = [...block.children].find((child): child is HTMLElement => child instanceof HTMLElement && child !== offerBox)
          const controls = [...block.querySelectorAll<HTMLElement>('button, a[href], [role="button"]')]
          return {
            above: at.bottom <= pane.getBoundingClientRect().top + 1,
            reached: hit !== null && block.contains(hit),
            offerWords: firstWords(offerBox),
            refusalWords: firstWords(refusalBox),
            offerReached: offerBox === null ? null : reach(offerBox),
            refusalReached: refusalBox === undefined ? null : reach(refusalBox),
            controlsMissed: controls.filter((control) => !reach(control)).map((control) => control.textContent?.trim() ?? '')
          }
        }, place)
        expect(seen, `the notices exist at the scroll place ${String(place)}`).not.toBeNull()
        expect(seen?.offerWords, `the first words of the approval’s notice lie inside the body and a hit at their centre finds them at the scroll place ${String(place)}`).toBe(true)
        expect(seen?.refusalWords, `the first words of the refusal lie inside the body and a hit at their centre finds them at the scroll place ${String(place)}`).toBe(true)
        expect(seen?.above, `the notices lie above the list at the scroll place ${String(place)}`).toBe(true)
        expect(seen?.reached, `the notices are in view at the scroll place ${String(place)}`).toBe(true)
        expect(seen?.offerReached, `a touch at the middle of the approval’s notice reaches it at the scroll place ${String(place)}`).toBe(true)
        expect(seen?.refusalReached, `a touch at the middle of the refusal reaches it at the scroll place ${String(place)}`).toBe(true)
        expect(seen?.controlsMissed, `a touch at the middle of each control of the notices reaches it at the scroll place ${String(place)}`).toEqual([])
      }
    })
  }
}

test.describe('the window and the place of the conversation', () => {
  test('draws at most 400 rows from the row a reader above the end holds, however many arrive, and the control reaches the newest', async ({ page }) => {
    await open(page)
    await sayMany(page, 450)
    await expect(page.getByText('Entry 450 said.')).toBeVisible({ timeout: READ })
    await page.locator('.m-pane').evaluate((pane) => {
      pane.scrollTop = pane.scrollHeight / 2
    })
    await frames(page)
    const held = await reading(page)
    const nodes = page.locator('.m-stream .m-node')
    await expect(nodes).toHaveCount(80)
    let total = 450
    for (let round = 0; round < 5; round += 1) {
      await sayMany(page, 100, total + 1)
      total += 100
      // The window grows with the arrivals until it holds 400 rows, and no further.
      await expect.poll(() => nodes.count(), { timeout: READ, message: `round ${String(round + 1)}: the rows drawn` }).toBe(Math.min(80 + 100 * (round + 1), 400))
      expect(await nodes.count(), `round ${String(round + 1)}: no more than 400 rows are drawn`).toBeLessThanOrEqual(400)
      const now = await offsetOf(page, held.first)
      expect(now, `round ${String(round + 1)}: the row that was first is drawn (${JSON.stringify(held)})`).not.toBeNull()
      expect(Math.abs((now ?? Number.POSITIVE_INFINITY) - held.offset), `round ${String(round + 1)}: it lies where it did, within one pixel (${JSON.stringify(held)})`).toBeLessThanOrEqual(1)
    }
    const control = page.getByRole('button', { name: 'New messages' })
    await expect(control).toBeVisible()
    // The bottom of a window that stands at its cap is not the end of the log: a scroll to it moves no row and the control stays.
    const placeOf = async (): Promise<number> => ((await offsetOf(page, held.first)) ?? Number.NaN) + (await reading(page)).top
    const placed = await placeOf()
    await page.locator('.m-pane').evaluate((box) => {
      box.scrollTop = box.scrollHeight
    })
    await frames(page)
    await frames(page)
    await expect(control, 'the control stays at the bottom of the window').toBeVisible()
    await expect(nodes, 'the window stays pinned at its cap').toHaveCount(400)
    expect(Math.abs((await placeOf()) - placed), 'the rows lie where they did on the page, within one pixel').toBeLessThanOrEqual(1)
    await control.click()
    await expect(page.getByText(`Entry ${String(total)} said.`)).toBeVisible({ timeout: READ })
    await expect(control).toHaveCount(0)
    expect((await reading(page)).fromEnd, 'the control took the reader to the newest row').toBeLessThanOrEqual(8)
  })

  test('does not follow the end while a finger that dragged to it is still down, and follows when it lifts', async ({ page }) => {
    await open(page)
    await sayMany(page, 120)
    await expect(page.getByText('Entry 120 said.')).toBeVisible({ timeout: READ })
    const pane = page.locator('.m-pane')
    // The reader is above the end, with a finger down, and drags to the end.
    await pane.evaluate((box) => {
      box.scrollTop = box.scrollHeight / 2
    })
    await frames(page)
    const touch = { pointerType: 'touch', pointerId: 9, isPrimary: true, button: 0 }
    await pane.dispatchEvent('pointerdown', touch)
    await pane.evaluate((box) => {
      box.scrollTop = box.scrollHeight
    })
    await frames(page)
    const held = await reading(page)
    expect(held.fromEnd, 'the finger is at the end').toBeLessThanOrEqual(8)
    // Rows arrive under the finger: the row the reader holds does not move.
    await sayMany(page, 6, 121)
    const control = page.getByRole('button', { name: 'New messages' })
    await expect(control, 'the stream does not follow while the finger is down').toBeVisible({ timeout: READ })
    const during = await reading(page)
    expect(during.first, 'the same row is first in view').toBe(held.first)
    expect(Math.abs(during.offset - held.offset), `and lies where it did, within one pixel (${JSON.stringify([held, during])})`).toBeLessThanOrEqual(1)
    // The finger goes on to the new end and is still down: nothing follows yet.
    await pane.evaluate((box) => {
      box.scrollTop = box.scrollHeight
    })
    await frames(page)
    await expect(control, 'the stream does not follow at the end while the finger is down').toBeVisible()
    // At its release the rule for the end decides: the reader is at the end, so the stream follows.
    await pane.dispatchEvent('pointerup', touch)
    await expect(control).toHaveCount(0)
    await sayMany(page, 1, 127)
    await expect(page.getByText('Entry 127 said.')).toBeVisible({ timeout: READ })
    expect((await reading(page)).fromEnd, 'the stream follows after the release').toBeLessThanOrEqual(8)
    await expect(control).toHaveCount(0)
  })
})
