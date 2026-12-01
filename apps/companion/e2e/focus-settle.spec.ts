/**
 * What `settle` waits for, and what it says where a stop does not settle.
 *
 * The page here moves under the reading by its own script, and not by a timer that races it: a key
 * press arms the page, and each reading of it, which is a call of the page's own function, takes the
 * next step of a plan (scrolls the page to a place and sets the ring) before it measures the
 * control's box. So what a reading finds is the same in an engine that answers at once and in one
 * that answers late, whatever a frame or a round trip costs, and no case here holds a timer. A case
 * that has to pass the bound lets the page's own function hold its thread for longer than the bound,
 * as a stalled runner does. The control stands at 2000 px from the top of a tall page, 40 px high,
 * between a bar that covers the top 100 px and a window that ends at 700 px: a scroll of 1700 puts
 * it at 300 px, in its room, and a scroll of 1000 puts it far below the window's foot.
 */

import { expect, test, type Page } from '@playwright/test'

import { ANSWER_WITHIN_MS, CLEAN_READINGS, settle, type Figures, type Settled } from './focus-settle'

const BAR = 100
const FOOT = 700

/**
 * How long the page's own function holds its thread at the reading that settles a late stop: the
 * settle time then differs, by more than a frame or a round trip can account for, from the time of the
 * first clean reading, two readings before.
 */
const HELD_AT_SETTLING = 400

/** What the page's own function gives back for one reading. */
interface Reading {
  scroll: number
  top: number
  bottom: number
  ring: number
  pane: number
}

/** A control and a bar on a tall page, and the plans by which the page moves the control after a key. */
const PAGE = `<!doctype html>
<style>
  body { margin: 0; height: 6000px; }
  #bar { position: fixed; top: 0; left: 0; right: 0; height: ${String(BAR)}px; background: #ccc; }
  #control { position: absolute; top: 2000px; left: 20px; width: 200px; height: 40px; outline: 2px solid #06c; outline-offset: 0; }
</style>
<div id="bar"></div>
<button id="control">the control</button>
<script>
  const control = document.getElementById('control')
  // A plan gives the step of the n-th reading since the key: where the page is scrolled to, the ring,
  // and how long the function holds the thread before it measures.
  const plans = {
    // Cut at the first two readings, then in its room and still, with the thread held at the reading that settles it.
    late: (n) => ({ scroll: n <= 2 ? 1000 : 1700, ring: 2, hold: n === ${String(2 + CLEAN_READINGS)} ? ${String(HELD_AT_SETTLING)} : 0 }),
    // In its room at the first two readings, then in another place in it and still.
    movedInTheRoom: (n) => ({ scroll: n <= 2 ? 1700 : 1650, ring: 2 }),
    // In its room and still.
    still: () => ({ scroll: 1700, ring: 2 }),
    // Cut, and a little further on at every reading.
    cut: (n) => ({ scroll: 1000 + 10 * n, ring: 2 }),
    // In its room and moving at every reading: its scroll, its box and its ring.
    wobble: (n) => (n % 2 === 1 ? { scroll: 1650, ring: 2 } : { scroll: 1750, ring: 3 }),
    // In its room and still, with the thread held at the first reading for longer than the bound.
    stalledInTheRoom: (n) => ({ scroll: 1700, ring: 2, hold: n === 1 ? ${String(ANSWER_WITHIN_MS + 100)} : 0 }),
    // Cut at the first reading, then in its room and still, with the thread held at the second.
    stalledAfterCut: (n) => ({ scroll: n === 1 ? 1000 : 1700, ring: 2, hold: n === 2 ? ${String(ANSWER_WITHIN_MS + 100)} : 0 })
  }
  let plan = 'still'
  let readings = 0
  // The key arms the page: the readings are counted from it.
  document.addEventListener('keydown', () => {
    readings = 0
  })
  window.choose = (name) => {
    plan = name
  }
  window.measure = () => {
    if (document.activeElement !== control) return null
    readings += 1
    const step = plans[plan](readings)
    const until = performance.now() + (step.hold ?? 0)
    while (performance.now() < until) {
      // The thread is held, as a runner that stalls holds it.
    }
    window.scrollTo({ top: step.scroll, behavior: 'instant' })
    control.style.outlineWidth = String(step.ring) + 'px'
    const box = control.getBoundingClientRect()
    return { scroll: window.scrollY, top: box.top - step.ring, bottom: box.bottom + step.ring, ring: step.ring, pane: -Infinity }
  }
</script>`

/** Opens the page, takes the plan `name`, and presses a key on the control: the plan runs from there. */
async function pressedOn(page: Page, name: string): Promise<void> {
  await page.setViewportSize({ width: 600, height: FOOT })
  await page.setContent(PAGE)
  await page.evaluate((plan) => {
    ;(window as unknown as { choose: (name: string) => void }).choose(plan)
  }, name)
  await page.locator('#control').focus()
  await page.keyboard.press('Shift')
}

function measure(page: Page): Promise<Reading | null> {
  return page.evaluate(() => (window as unknown as { measure: () => Reading | null }).measure())
}

function figures(reading: Reading): Figures {
  return { label: 'the control', at: { ...reading } }
}

/** The room: the control's box with its ring lies below the bar and above the window's foot. */
function findingsOf(reading: Reading): string[] {
  const found: string[] = []
  if (reading.top < BAR - 0.5) found.push(`its ring starts ${(BAR - reading.top).toFixed(1)} above the bar`)
  if (reading.bottom > FOOT + 0.5) found.push(`its ring ends ${(reading.bottom - FOOT).toFixed(1)} below the window's foot`)
  return found
}

async function settled(page: Page, frameWithin?: number): Promise<Settled<Reading>> {
  const answered = await settle(page, { read: () => measure(page), figures, findingsOf, frameWithin })
  if (answered === null) throw new Error('nothing held focus')
  return answered
}

const lateNotes = (): string[] =>
  test
    .info()
    .annotations.filter((each) => each.type === 'a control that answered the key late')
    .map((each) => each.description ?? '')

test.describe('settling a stop', () => {
  test('reads a control that the page brings into its room after the key until it stands there, and notes how late', async ({
    page
  }) => {
    await pressedOn(page, 'late')
    const answered = await settled(page)
    expect(answered.found, 'what is wrong with the stop once it stood in its room').toEqual([])
    expect(answered.reading.scroll, 'the place the page left it in').toBe(1700)
    expect(answered.readings, 'two readings of the cut control and then the readings that settle it').toBe(2 + CLEAN_READINGS)
    expect(answered.late?.after, 'the milliseconds to the reading that settled it, not to the first clean one').toBeGreaterThanOrEqual(
      HELD_AT_SETTLING
    )
    expect(answered.late?.first, 'what the first reading was').toMatch(/ends .* below the window's foot, standing at scroll 1000,/)
    expect(lateNotes(), 'the notes of the run').toEqual([
      expect.stringMatching(
        new RegExp(`^the control: read ${String(2 + CLEAN_READINGS)} times .* settled ${answered.late?.after.toFixed(0) ?? ''} ms after the key`)
      )
    ])
  })

  test('does not settle a stop on readings that are clean and differ, and notes it late', async ({ page }) => {
    await pressedOn(page, 'movedInTheRoom')
    const answered = await settled(page)
    expect(answered.found).toEqual([])
    expect(answered.reading.scroll, 'the place the control settled in').toBe(1650)
    expect(answered.readings, 'two readings in one place, then the readings that settle it in the other').toBe(2 + CLEAN_READINGS)
    expect(answered.late?.first, 'a stop clean at its first reading is late too').toMatch(/^clean, standing at scroll 1700,/)
    expect(lateNotes(), 'the notes of the run').toHaveLength(1)
  })

  test('settles a stop that is clean and still on its first three readings, and notes nothing', async ({ page }) => {
    await pressedOn(page, 'still')
    const answered = await settled(page)
    expect(answered.found).toEqual([])
    expect(answered.readings).toBe(CLEAN_READINGS)
    expect(answered.late).toBeNull()
    expect(lateNotes()).toEqual([])
  })

  test('ends a stop that is still cut at the bound, with the first reading, how it moved and how long it was read', async ({
    page
  }) => {
    await pressedOn(page, 'cut')
    const answered = await settled(page)
    expect(answered.found, 'one finding: the control stands below the window').toHaveLength(1)
    const [found] = answered.found
    expect(found, 'what is wrong with the last reading').toMatch(/^its ring ends .* below the window's foot \(/)
    expect(found, 'the first reading, with its scroll').toMatch(/the first reading .*, standing at scroll 1010, /)
    expect(found, 'every quantity that moved since the reading before').toMatch(
      /moved since the reading before: scroll \d+ to \d+, top -?[\d.]+ to -?[\d.]+, bottom -?[\d.]+ to -?[\d.]+\)$/
    )
    expect(Number(/in (\d+) ms after the key/.exec(found)?.[1]), 'the time it was read for').toBeGreaterThanOrEqual(ANSWER_WITHIN_MS)
    expect(answered.readings, 'it was read more than it takes to settle').toBeGreaterThan(CLEAN_READINGS)
    expect(answered.late).toBeNull()
  })

  test('ends a stop that keeps moving in its room as still moving, and names every quantity that moved', async ({ page }) => {
    await pressedOn(page, 'wobble')
    const answered = await settled(page)
    expect(answered.found, 'one finding: the control is still moving').toHaveLength(1)
    const [found] = answered.found
    expect(found).toMatch(/^the control: still moving in the room, /)
    for (const quantity of ['scroll', 'top', 'bottom', 'ring']) {
      expect(found, `${quantity} moved at every reading`).toMatch(new RegExp(`${quantity} -?[\\d.]+ to -?[\\d.]+`))
    }
    expect(found, 'the first reading, with its scroll').toMatch(/the first reading clean, standing at scroll 1650, /)
    expect(lateNotes()).toEqual([])
  })

  test('fails no stop that is clean and still for the time alone, after the runner held the page past the bound', async ({
    page
  }) => {
    await pressedOn(page, 'stalledInTheRoom')
    const answered = await settled(page)
    expect(answered.found, 'a stop that stood still in its room before and after the stall').toEqual([])
    expect(answered.readings).toBe(CLEAN_READINGS)
  })

  test('fails no stop that was cut before a stall and stands in its room after it', async ({ page }) => {
    await pressedOn(page, 'stalledAfterCut')
    const answered = await settled(page)
    expect(answered.found, 'a stop that was cut, then stood in its room after the page was held past the bound').toEqual([])
    expect(answered.readings, 'the cut reading and the readings that settle it').toBe(1 + CLEAN_READINGS)
    expect(answered.late).not.toBeNull()
  })

  test('says that no frame came where the page draws none, within the time it is given', async ({ page }) => {
    test.setTimeout(10_000)
    await pressedOn(page, 'cut')
    await page.evaluate(() => {
      window.requestAnimationFrame = () => 0
    })
    await expect(settled(page, 300)).rejects.toThrow(/the page drew no frame in 300 ms while its focus was being read/)
  })

  test('reads a stop that the case does not check once, and gives null where nothing holds focus', async ({ page }) => {
    await pressedOn(page, 'cut')
    let taken = 0
    const unchecked = await settle(page, {
      read: () => {
        taken += 1
        return measure(page)
      },
      figures,
      findingsOf: () => null
    })
    expect(taken, 'a stop that is not checked is read once').toBe(1)
    expect(unchecked?.readings).toBe(1)
    expect(unchecked?.found).toEqual([])
    expect(await settle(page, { read: () => Promise.resolve(null), figures, findingsOf })).toBeNull()
  })
})
