/**
 * Reading where a control stands once the page has answered a key or a focus call.
 *
 * An engine can bring a focused control into view after the call that moved focus has returned:
 * WebKit on Linux did, about 15 ms after the key and 6 ms after a reading taken at once, and that
 * reading found the place the control had before the scroll. A case that reads where a control
 * stands right after a key or a focus call therefore reads it through `settle`, which takes the
 * reading again, a frame at a time, until the stop has settled, and says in words what it was
 * waiting for where it has not. What a case holds a stop to is the case's own: it gives `settle`
 * the reading, the figures that say where the control stands, and what is wrong with a reading.
 */

import { test, type Page } from '@playwright/test'

import { PRESENTATION_DEADLINE } from './bounds'

/**
 * How many readings in a row, a frame apart, must be clean and the same for a stop to have settled.
 * A control that stands right for one frame and then leaves the room, or is still moving through it,
 * has not settled. Readings that are the same show the control in its place for the frames that
 * were read and no more: a control that leaves its place after them is not seen.
 */
export const CLEAN_READINGS = 3

/** How far, in pixels, two readings of a quantity may differ and still be the same. */
const SAME_WITHIN = 0.5

/**
 * How long, from the start of `settle` (the moment the key press or the focus call has returned), a
 * stop is given to settle, and what the end of that time decides. At a reading taken at or after it,
 * a stop is a finding when that reading is not clean, or is clean and differs from the clean reading
 * before it (the control is still moving in its room). Time alone fails nothing else: a clean
 * reading that is the first, that follows a reading that was not clean, or that is the same as the
 * clean reading before it, is read on, to the third clean reading in a row, whatever the time. So a
 * stall of the runner fails no stop that is clean and the same before and after it, nor one that was
 * cut before it and stands in its room after it. It does fail a stop that is clean in one place
 * before the stall and in another after it, which cannot be told from a control that keeps moving,
 * and a stop that is still cut at its first reading after the stall. After the time has passed a
 * stop ends within `CLEAN_READINGS` more readings, unless the page does not answer a read or draw a
 * frame (`readWithin`, `frameWithin`). The late scroll came within 15 ms of the key and the slowest
 * round trip of the hosted walk took 25 ms: 250 ms is about sixteen times the lateness, for a loaded
 * runner, and a control that never reaches its room costs a quarter of a second a stop.
 */
export const ANSWER_WITHIN_MS = 250

/** What a reading says of the stop, for `settle` to compare one reading with the next. */
export interface Figures {
  /** What a finding calls the stop: the control, and where the walk has it. */
  label: string
  /**
   * Where the control stands and what bounds its room, by name, in pixels: the scroll, the lines
   * of its box, the ring, the lines of the room. Two readings are the same when the label is the
   * same and every quantity is the same within half a pixel.
   */
  at: Readonly<Record<string, number>>
}

/** What `settle` is given. */
export interface Settling<T> {
  /**
   * Where the read is taken, in words that a failure says first: the case's own name for the stop
   * (the walk, its direction and the key that moved focus; the control a focus call moved focus to).
   */
  site: string
  /** Reads the page now, or gives null where nothing holds focus. */
  read: () => Promise<T | null>
  /** The figures of a reading. */
  figures: (reading: T) => Figures
  /**
   * What is wrong with a reading: nothing where it is clean. Null where the case does not check the
   * stop, which is then read once and not waited for.
   */
  findingsOf: (reading: T) => string[] | null
  /**
   * How long the page is given to answer one read, in milliseconds. The default is the browser
   * tests' liveness limit; a case of this module's own gives a shorter one to the read that it
   * hangs on purpose, to see what a lost answer says, and never to a read that the page answers.
   */
  readWithin?: number
  /** How long one frame is given to come, in milliseconds: the same default and the same use as `readWithin`. */
  frameWithin?: number
  /**
   * How long a stop is given to settle (`ANSWER_WITHIN_MS`, unless a case of this module's own needs
   * the end of that time to come sooner or never, whatever a frame or a round trip costs).
   */
  answerWithin?: number
}

/** A stop, once `settle` is done with it. */
export interface Settled<T> {
  /** The last reading. */
  reading: T
  /**
   * What is wrong with the stop: the last reading's findings and, where the stop had not settled at
   * `ANSWER_WITHIN_MS`, how it moved, how often it was read and the time. Empty where it settled clean.
   */
  found: string[]
  /** How many readings were taken. */
  readings: number
  /**
   * Set when the stop settled after more readings than the least: what the first reading was, and
   * the milliseconds from the key's or the call's return to the reading that settled it. It is also
   * a note in the run's report, so that a green run says whether the stop had to be waited for.
   */
  late: { first: string; after: number } | null
}

/** A quantity as words: whole pixels as they are, the rest to a tenth. */
function pixels(value: number): string {
  return Number.isInteger(value) || !Number.isFinite(value) ? String(value) : value.toFixed(1)
}

/** Whether two readings of a quantity are the same: equal, or within half a pixel (an unbounded line is equal to itself). */
function sameQuantity(before: number, now: number): boolean {
  return before === now || Math.abs(before - now) <= SAME_WITHIN
}

/** Every quantity that differs between two readings, as `name A to B`, and the control where that changed. */
function movedBetween(before: Figures, now: Figures): string[] {
  const moved: string[] = []
  if (before.label !== now.label) moved.push(`the control ${before.label} to ${now.label}`)
  for (const [name, value] of Object.entries(now.at)) {
    const was = before.at[name]
    if (was !== undefined && !sameQuantity(was, value)) moved.push(`${name} ${pixels(was)} to ${pixels(value)}`)
  }
  return moved
}

/** Where a reading stood, by every quantity. */
function standing(figures: Figures): string {
  return Object.entries(figures.at)
    .map(([name, value]) => `${name} ${pixels(value)}`)
    .join(', ')
}

/** What a call into the page says of itself where it fails: where the answer was lost, and where it was refused. */
interface CallWords {
  /** The error where the call does not answer in time, whether the page draws no frame or its thread is held. */
  lost: string
  /** The start of the error where the call fails at once (the page threw, or was closed); the call's own words follow. */
  failed: string
}

/**
 * Waits for a call into the page for at most `within` ms. A call that does not answer in that time,
 * or fails, is an error in `words`, so that a page that has stopped, or a read that is refused, ends
 * the run in words that name the stop and not in the test's own time limit or a bare message.
 */
async function answeredWithin<T>(call: Promise<T>, within: number, words: CallWords): Promise<T> {
  let timer: ReturnType<typeof setTimeout> | undefined
  const lost = new Promise<never>((_, reject) => {
    timer = setTimeout(() => {
      reject(new Error(words.lost))
    }, within)
  })
  const named = call.catch((error: unknown) => {
    throw new Error(`${words.failed}: ${error instanceof Error ? error.message : String(error)}`, { cause: error })
  })
  // An answer that comes after the wait was given up is of no one: its failure is not reported twice.
  named.catch(() => undefined)
  try {
    return await Promise.race([named, lost])
  } finally {
    clearTimeout(timer)
  }
}

/** One frame of the page: what the engine applies at its next update has been applied. */
function frameOf(page: Page): Promise<void> {
  return page.evaluate(
    () =>
      new Promise<void>((resolve) => {
        requestAnimationFrame(() => {
          resolve()
        })
      })
  )
}

/**
 * Reads a stop once the page has answered the key or the focus call that moved focus to it, then
 * returns it. A stop has settled when `CLEAN_READINGS` readings in a row, a frame apart, are clean
 * (`findingsOf` finds nothing) and the same as the reading before. A stop that has not settled by
 * `ANSWER_WITHIN_MS` and is not clean, or is clean and still moving, is returned with what is wrong
 * with it in `found`: its last reading's findings, or that it is still moving, with every quantity
 * that moved since the reading before, the first reading's quantities, how often it was read and
 * how long after the key or the call. The clock starts when `settle` starts, so the caller starts
 * it as soon as the key press or the focus call has returned. Null where nothing holds focus.
 *
 * What the bounds guarantee: a stop that has not settled is ended at the first reading taken at or
 * after `ANSWER_WITHIN_MS` that is not clean or is still moving, or at the third clean reading in a
 * row, which comes at most `CLEAN_READINGS` readings later, a frame apart. Each read of the page is
 * given `readWithin` and each frame `frameWithin`; one that does not come, or fails, ends the run with
 * an error that names the site, the reading and the control last read, never in the test's own time
 * limit unless less than that bound of the limit is left. What no bound gives: a control that leaves
 * its place after the readings, or moves less than half a pixel a frame, is not seen.
 */
export async function settle<T>(page: Page, how: Settling<T>): Promise<Settled<T> | null> {
  const {
    site,
    read,
    figures,
    findingsOf,
    readWithin = PRESENTATION_DEADLINE,
    frameWithin = PRESENTATION_DEADLINE,
    answerWithin = ANSWER_WITHIN_MS
  } = how
  const began = performance.now()
  let first: { findings: string[]; figures: Figures } | null = null
  let before: Figures | null = null
  let run = 0
  let readings = 0
  for (;;) {
    const lastRead = before === null ? 'before its first reading' : `after its reading ${String(readings)}, ${before.label}`
    const reading = await answeredWithin(read(), readWithin, {
      lost: `${site}: the page gave no answer to a read in ${String(readWithin)} ms, ${lastRead}, while its focus was being read: its thread is held, or it has stopped answering`,
      failed: `${site}: a read of the page failed ${lastRead}`
    })
    if (reading === null) return null
    const findings = findingsOf(reading)
    if (findings === null) return { reading, found: [], readings: 1, late: null }
    readings += 1
    const after = performance.now() - began
    const now = figures(reading)
    first ??= { findings, figures: now }
    const moved = before === null ? [] : movedBetween(before, now)
    const clean = findings.length === 0
    // A clean reading is the same as the one before it only where that one was clean as well.
    const stillMoving = clean && run > 0 && moved.length > 0
    run = clean ? (run > 0 && moved.length === 0 ? run + 1 : 1) : 0
    const firstWords = `${first.findings.length > 0 ? first.findings.join('; ') : 'clean'}, standing at ${standing(first.figures)}`
    if (run >= CLEAN_READINGS) {
      if (readings === CLEAN_READINGS) return { reading, found: [], readings, late: null }
      const late = { first: firstWords, after }
      test.info().annotations.push({
        type: 'a control that answered the key late',
        description: `${now.label}: read ${String(readings)} times before ${String(CLEAN_READINGS)} in a row were clean and the same, the first reading ${firstWords}, settled ${after.toFixed(0)} ms after the key or the focus call returned`
      })
      return { reading, found: [], readings, late }
    }
    if (after >= answerWithin && (!clean || stillMoving)) {
      const taken = `read ${String(readings)} times in ${after.toFixed(0)} ms after the key or the focus call returned, a frame apart; the first reading ${firstWords}`
      const found = stillMoving
        ? [`${now.label}: still moving in the room, ${moved.join(', ')} (${taken})`]
        : findings.map((each) => `${each} (${taken}${moved.length > 0 ? `; moved since the reading before: ${moved.join(', ')}` : ''})`)
      return { reading, found, readings, late: null }
    }
    before = now
    await answeredWithin(frameOf(page), frameWithin, {
      lost: `${site}: the page drew no frame in ${String(frameWithin)} ms after its reading ${String(readings)}, ${now.label}, while its focus was being read: it has stopped drawing, or its thread is held`,
      failed: `${site}: a frame of the page failed after its reading ${String(readings)}, ${now.label}`
    })
  }
}
