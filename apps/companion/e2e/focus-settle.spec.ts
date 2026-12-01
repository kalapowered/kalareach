/**
 * What `settle` waits for, and what it says where a stop does not settle.
 *
 * The page here moves under the reading by its own script, and not by a timer that races it: a key
 * press arms the page, and each reading of it, which is a call of the page's own function, takes the
 * next step of a plan (scrolls the page to a place and sets the ring) before it measures the
 * control's box. So what a reading finds is the same in an engine that answers at once and in one
 * that answers late. No case counts readings against time, so a runner that is slow cannot fail one
 * where the helper is right: a case that does not need the end of the time given to a stop gives it
 * none (`NEVER`); a case that does reads on for `BOUND`, and two of them let the page's own function
 * hold its thread past it, as a stalled runner does, and ask only what is true at any frame rate. The
 * two cases whose verdict needs the second reading to come inside the bound take the first reading
 * before the helper's clock starts, so that a slow first round trip does not decide them. A
 * case that frames are taken in turn releases the page's frames itself, one at a time, so that no
 * timing decides it. A case of a lost answer gives the one call it hangs on purpose the short bound
 * (`LOST_WITHIN`) and every call that the page answers the helper's own, which the page keeps
 * waiting past (`SLOW_ANSWER`). The control stands at 2000 px from the top of a tall page, 40 px
 * high, between a bar that covers the top 100 px and a window that ends at 700 px: a scroll of 1700
 * puts it at 300 px, in its room, and a scroll of 1000 puts it far below the window's foot.
 */

import { expect, test, type Page } from '@playwright/test'

import { CLEAN_READINGS, settle, type Figures, type Settled } from './focus-settle'

const BAR = 100
const FOOT = 700

/** The time a case that has to pass the bound gives a stop, and that the page holds its thread past. */
const BOUND = 1_000

/** The time a case that must not meet the bound gives a stop: it never ends. */
const NEVER = Number.POSITIVE_INFINITY

/** The short bound that a case of a lost answer gives the one call that it hangs on purpose. */
const LOST_WITHIN = 300

/** How long the page holds a call that it does answer, in a case of a lost answer: more than `LOST_WITHIN`. */
const SLOW_ANSWER = 2 * LOST_WITHIN

/**
 * How long the page's own function holds its thread at the reading that settles a late stop: the
 * settle time then differs, by more than a frame or a round trip can account for, from the time of the
 * first clean reading, two readings before.
 */
const HELD_AT_SETTLING = 400

/** What the page's own function gives back for one reading. */
interface Reading {
  label: string
  /** How many frames the case had released when the reading was taken (0 where the page draws its own). */
  released: number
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
  // A case that takes frames in turn puts this in the place of the page's frames: a frame comes when
  // the case releases it, one at a time, and a reading says how many were released before it.
  const frames = { waiting: [], released: 0 }
  window.takeFramesInTurn = () => {
    window.requestAnimationFrame = (call) => frames.waiting.push(call)
  }
  window.framesWaiting = () => frames.waiting.length
  window.releaseFrame = () => {
    frames.released += 1
    for (const call of frames.waiting.splice(0)) call(performance.now())
  }
  // A plan gives the step of the n-th reading since the key: where the page is scrolled to, the ring,
  // the control's name, and how long the function holds the thread before it measures.
  const plans = {
    // Cut at the first two readings, then in its room and still, with the thread held at the reading that settles it.
    late: (n) => ({ scroll: n <= 2 ? 1000 : 1700, ring: 2, hold: n === ${String(2 + CLEAN_READINGS)} ? ${String(HELD_AT_SETTLING)} : 0 }),
    // In its room at the first two readings, then in another place in it and still.
    movedInTheRoom: (n) => ({ scroll: n <= 2 ? 1700 : 1650, ring: 2 }),
    // In its room and still.
    still: () => ({ scroll: 1700, ring: 2 }),
    // Cut at the first two readings, then in its room and still.
    cutThenStill: (n) => ({ scroll: n <= 2 ? 1000 : 1700, ring: 2 }),
    // Cut at the first two readings and a little further on at the second, then in its room and still.
    cutAndMoving: (n) => ({ scroll: n === 1 ? 1000 : n === 2 ? 1010 : 1700, ring: 2 }),
    // In its room and still, with the thread held at every reading for longer than the short bound.
    slow: () => ({ scroll: 1700, ring: 2, hold: ${String(SLOW_ANSWER)} }),
    // In its room and still, and the control of the first two readings is another than the one after.
    relabelled: (n) => ({ scroll: 1700, ring: 2, label: n <= 2 ? 'the first control' : 'the second control' }),
    // Cut, and a little further on at every reading, and back at the start after twenty: it stays cut however long it is read.
    cut: (n) => ({ scroll: 1000 + 10 * (n % 20), ring: 2 }),
    // Cut, and in the same place at every reading: nothing moves.
    cutStill: () => ({ scroll: 1000, ring: 2 }),
    // In its room and moving at every reading: its scroll, its box and its ring.
    wobble: (n) => (n % 2 === 1 ? { scroll: 1650, ring: 2 } : { scroll: 1750, ring: 3 }),
    // In its room and still, with the thread held at the first reading for longer than the bound.
    stalledInTheRoom: (n) => ({ scroll: 1700, ring: 2, hold: n === 1 ? ${String(BOUND + 100)} : 0 }),
    // Cut at the first reading, then in its room and still, with the thread held at the second.
    stalledAfterCut: (n) => ({ scroll: n === 1 ? 1000 : 1700, ring: 2, hold: n === 2 ? ${String(BOUND + 100)} : 0 })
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
    return {
      label: step.label ?? 'the control',
      released: frames.released,
      scroll: window.scrollY,
      top: box.top - step.ring,
      bottom: box.bottom + step.ring,
      ring: step.ring,
      pane: -Infinity
    }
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

/** What `settle` compares: the control and where it stands. The frames released before a reading are not among them. */
function figures(reading: Reading): Figures {
  const { scroll, top, bottom, ring, pane } = reading
  return { label: reading.label, at: { scroll, top, bottom, ring, pane } }
}

/** The room: the control's box with its ring lies below the bar and above the window's foot. */
function findingsOf(reading: Reading): string[] {
  const found: string[] = []
  if (reading.top < BAR - 0.5) found.push(`its ring starts ${(BAR - reading.top).toFixed(1)} above the bar`)
  if (reading.bottom > FOOT + 0.5) found.push(`its ring ends ${(reading.bottom - FOOT).toFixed(1)} below the window's foot`)
  return found
}

const SITE = 'the case'

/**
 * Takes the first reading now, before the helper's clock starts, and gives the read that hands the
 * helper that reading at its first call and reads the page at every call after: the plan counts the
 * readings as it does for any read, and a first round trip, however slow, is not part of the time the
 * helper is given.
 */
async function readFirstBefore(page: Page): Promise<() => Promise<Reading | null>> {
  const first = await measure(page)
  let taken = 0
  return () => {
    taken += 1
    return taken === 1 ? Promise.resolve(first) : measure(page)
  }
}

/** Settles the stop that the key reached, with the bounds the case gives (the helper's own where it gives none). */
async function settled(
  page: Page,
  bounds: { answerWithin?: number; readWithin?: number; frameWithin?: number } = {},
  read: () => Promise<Reading | null> = () => measure(page)
): Promise<Settled<Reading>> {
  const answered = await settle(page, { site: SITE, read, figures, findingsOf, ...bounds })
  if (answered === null) throw new Error('nothing held focus')
  return answered
}

/** Releases one frame of the page each time the helper waits for one, until `run` is done. */
async function releasingFrames(page: Page, run: Promise<unknown>): Promise<void> {
  let done = false
  const finished = run.then(
    () => {
      done = true
    },
    () => {
      done = true
    }
  )
  while (!done) {
    const waiting = await page.evaluate(() => (window as unknown as { framesWaiting: () => number }).framesWaiting())
    if (waiting > 0) {
      await page.evaluate(() => {
        ;(window as unknown as { releaseFrame: () => void }).releaseFrame()
      })
    } else {
      await Promise.race([finished, new Promise((resolve) => setTimeout(resolve, 5))])
    }
  }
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
    const answered = await settled(page, { answerWithin: NEVER })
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
    const answered = await settled(page, { answerWithin: NEVER })
    expect(answered.found).toEqual([])
    expect(answered.reading.scroll, 'the place the control settled in').toBe(1650)
    expect(answered.readings, 'two readings in one place, then the readings that settle it in the other').toBe(2 + CLEAN_READINGS)
    expect(answered.late?.first, 'a stop clean at its first reading is late too').toMatch(/^clean, standing at scroll 1700,/)
    expect(lateNotes(), 'the notes of the run').toHaveLength(1)
  })

  test('does not settle a stop on readings of two controls, however still the page is', async ({ page }) => {
    await pressedOn(page, 'relabelled')
    const answered = await settled(page, { answerWithin: NEVER })
    expect(answered.found).toEqual([])
    expect(answered.reading.label, 'the control that the stop settled on').toBe('the second control')
    expect(answered.readings, 'two readings of the first control, then the readings that settle the second').toBe(2 + CLEAN_READINGS)
    expect(lateNotes(), 'the notes of the run').toEqual([expect.stringMatching(/^the second control: read /)])
  })

  test('settles a stop that is clean and still on its first three readings, and notes nothing', async ({ page }) => {
    await pressedOn(page, 'still')
    const answered = await settled(page, { answerWithin: NEVER })
    expect(answered.found).toEqual([])
    expect(answered.readings).toBe(CLEAN_READINGS)
    expect(answered.late).toBeNull()
    expect(lateNotes()).toEqual([])
  })

  // The case releases a frame only when the helper waits for one, so a reading taken without a frame
  // between it and the one before shows in the frames released at each reading.
  for (const { plan, stop, readings } of [
    { plan: 'still', stop: 'is clean and still', readings: CLEAN_READINGS },
    { plan: 'cutThenStill', stop: 'is cut at its first readings', readings: 2 + CLEAN_READINGS },
    { plan: 'cutAndMoving', stop: 'is cut and moving at its first readings', readings: 2 + CLEAN_READINGS }
  ]) {
    test(`takes each reading of a stop that ${stop} in a frame of its own`, async ({ page }) => {
      await pressedOn(page, plan)
      await page.evaluate(() => {
        ;(window as unknown as { takeFramesInTurn: () => void }).takeFramesInTurn()
      })
      const released: number[] = []
      const run = settled(page, { answerWithin: NEVER }, async () => {
        const reading = await measure(page)
        if (reading !== null) released.push(reading.released)
        return reading
      })
      await releasingFrames(page, run)
      const answered = await run
      expect(answered.readings).toBe(readings)
      expect(released, 'the frames released when each reading was taken: one more than at the reading before').toEqual(
        Array.from({ length: readings }, (_, at) => at)
      )
    })
  }

  test('ends a stop that is still cut at the bound, with the first reading, how it moved and how long it was read', async ({
    page
  }) => {
    await pressedOn(page, 'cut')
    const answered = await settled(page, { answerWithin: BOUND }, await readFirstBefore(page))
    expect(answered.found, 'one finding: the control stands below the window').toHaveLength(1)
    const [found] = answered.found
    expect(found, 'what is wrong with the last reading').toMatch(/^its ring ends .* below the window's foot \(/)
    expect(found, 'the first reading, with its scroll').toMatch(/the first reading .*, standing at scroll 1010, /)
    expect(found, 'every quantity that moved since the reading before').toMatch(
      /moved since the reading before: scroll \d+ to \d+, top -?[\d.]+ to -?[\d.]+, bottom -?[\d.]+ to -?[\d.]+\)$/
    )
    expect(Number(/in (\d+) ms after the key/.exec(found)?.[1]), 'the time it was read for').toBeGreaterThanOrEqual(BOUND)
    expect(answered.late).toBeNull()
  })

  test('ends a stop that stays cut in one place at the bound, though no reading differs from the one before', async ({ page }) => {
    await pressedOn(page, 'cutStill')
    const answered = await settled(page, { answerWithin: BOUND })
    expect(answered.found, 'one finding: the control stands below the window').toHaveLength(1)
    const [found] = answered.found
    expect(found, 'what is wrong with the last reading').toMatch(/^its ring ends .* below the window's foot \(read \d+ times in \d+ ms/)
    expect(found, 'nothing moved').not.toContain('moved since the reading before')
    expect(Number(/in (\d+) ms after the key/.exec(found)?.[1]), 'the time it was read for').toBeGreaterThanOrEqual(BOUND)
    expect(answered.late).toBeNull()
  })

  test('ends a stop that keeps moving in its room as still moving, and names every quantity that moved', async ({ page }) => {
    await pressedOn(page, 'wobble')
    const answered = await settled(page, { answerWithin: BOUND })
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
    const answered = await settled(page, { answerWithin: BOUND })
    expect(answered.found, 'a stop that stood still in its room before and after the stall').toEqual([])
    expect(answered.readings).toBe(CLEAN_READINGS)
  })

  test('fails no stop that was cut before a stall and stands in its room after it', async ({ page }) => {
    await pressedOn(page, 'stalledAfterCut')
    const answered = await settled(page, { answerWithin: BOUND }, await readFirstBefore(page))
    expect(answered.found, 'a stop that was cut, then stood in its room after the page was held past the bound').toEqual([])
    expect(answered.readings, 'the cut reading and the readings that settle it').toBe(1 + CLEAN_READINGS)
    expect(answered.late).not.toBeNull()
  })

  test('says that no frame came where the page draws none, within the time it is given', async ({ page }) => {
    test.setTimeout(10_000)
    // Every read is held past the short bound, which only the frame is given: the helper waits for the read.
    await pressedOn(page, 'slow')
    await page.evaluate(() => {
      window.requestAnimationFrame = () => 0
    })
    await expect(settled(page, { answerWithin: NEVER, frameWithin: LOST_WITHIN })).rejects.toThrow(
      new RegExp(`^the case: the page drew no frame in ${String(LOST_WITHIN)} ms after its reading 1, the control, while its focus was being read`)
    )
  })

  test('says which stop it was reading where the page gives no answer to its first read', async ({ page }) => {
    test.setTimeout(10_000)
    await pressedOn(page, 'still')
    await expect(
      settled(page, { readWithin: LOST_WITHIN }, () => new Promise<Reading | null>(() => undefined))
    ).rejects.toThrow(
      new RegExp(`^the case: the page gave no answer to a read in ${String(LOST_WITHIN)} ms, before its first reading, while its focus was being read`)
    )
  })

  test('says which stop and which control it was reading where the page gives no answer to a later read', async ({ page }) => {
    test.setTimeout(10_000)
    await pressedOn(page, 'still')
    // The first reading is taken before the helper starts, so that no call that the page answers has the short bound.
    const first = await measure(page)
    // The frame comes later than the short bound, which only the read is given: the helper waits for the frame.
    await page.evaluate((late) => {
      window.requestAnimationFrame = (call) =>
        window.setTimeout(() => {
          call(0)
        }, late)
    }, SLOW_ANSWER)
    let taken = 0
    await expect(
      settled(page, { answerWithin: NEVER, readWithin: LOST_WITHIN }, () => {
        taken += 1
        return taken === 1 ? Promise.resolve(first) : new Promise<Reading | null>(() => undefined)
      })
    ).rejects.toThrow(
      new RegExp(`^the case: the page gave no answer to a read in ${String(LOST_WITHIN)} ms, after its reading 1, the control, while its focus was being read`)
    )
  })

  test('says which stop a read that fails at once belongs to, with the failure in its own words and as its cause', async ({
    page
  }) => {
    await pressedOn(page, 'still')
    const failure = new Error('the page has no top bar')
    const run = settled(page, {}, () => Promise.reject(failure))
    await expect(run).rejects.toThrow(/^the case: a read of the page failed before its first reading: the page has no top bar$/)
    await expect(run, 'the failure that the read gave, kept').rejects.toMatchObject({ cause: failure })
  })

  test('says which stop and which control a frame that fails at once belongs to', async ({ page }) => {
    await pressedOn(page, 'still')
    await page.evaluate(() => {
      window.requestAnimationFrame = () => {
        throw new Error('the page refuses frames')
      }
    })
    await expect(settled(page, { answerWithin: NEVER })).rejects.toThrow(
      /^the case: a frame of the page failed after its reading 1, the control: .*the page refuses frames/
    )
  })

  test('reads a stop that the case does not check once, and gives null where nothing holds focus', async ({ page }) => {
    await pressedOn(page, 'cut')
    let taken = 0
    const unchecked = await settle(page, {
      site: SITE,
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
    expect(await settle<Reading>(page, { site: SITE, read: () => Promise.resolve(null), figures, findingsOf })).toBeNull()
  })
})
