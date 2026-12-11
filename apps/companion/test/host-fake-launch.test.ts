/**
 * The order in which the test host answers the readings of a launch surface to a view that takes the session's input,
 * which is the order of native code: at every take the first reading says that the view holds the input and has no
 * verified prompt, and the verified one follows.
 */

import { describe, expect, it } from 'vitest'

import { ScriptedLaunching, type LinkState } from '../src/host/fake-launch'
import type { LaunchSurfaceReading } from '../src/host/port'

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

const refuse = (code: string, message: string): never => {
  throw new Error(`${code}: ${message}`)
}

/** What a reading says of who holds the input and of the prompt, in one line. */
function said(reading: LaunchSurfaceReading): string {
  if (reading.state !== 'served') return reading.state
  const { input, editor } = reading.surface
  return `${input}, ${editor.state === 'verified' ? 'verified' : editor.reason}`
}

/** One view's own link on a host: its take, a read of it that holds the input, and one that does not. */
function view(): {
  readonly host: ScriptedLaunching
  readonly take: () => void
  readonly here: () => string
  readonly away: () => string
} {
  const host = new ScriptedLaunching(refuse)
  const link: LinkState = { unproved: false }
  return {
    host,
    take: () => {
      host.took(link)
    },
    here: () => said(host.read(SESSION, true, null, link)),
    away: () => said(host.read(SESSION, false, null, link))
  }
}

describe('the readings the test host gives a view that takes the input', () => {
  it('says at every take that the view holds the input with no fence, and the verified reading follows', () => {
    const { host, take, here, away } = view()
    expect(away()).toBe('free, no_fence')
    take()
    expect([here(), here(), here()]).toEqual(['held_here, no_fence', 'held_here, verified', 'held_here, verified'])
    // Control is given back and taken again: the exchange is the same at the second take.
    expect(away()).toBe('free, no_fence')
    take()
    expect([here(), here()]).toEqual(['held_here, no_fence', 'held_here, verified'])
    expect(host.unprovedReads).toBe(2)
  })

  it('says it again at a take that follows a give-back with no reading between them', () => {
    const { host, take, here } = view()
    take()
    expect([here(), here()]).toEqual(['held_here, no_fence', 'held_here, verified'])
    // Control is given back and taken again before the page reads: the next reading is the answer to the new take.
    take()
    expect([here(), here()]).toEqual(['held_here, no_fence', 'held_here, verified'])
    expect(host.unprovedReads).toBe(2)
  })

  it('ends the computer’s hold at the take, with no reading between, and does not name it again by itself', () => {
    const { host, take, here, away } = view()
    host.computerHolds = true
    expect([away(), away()]).toEqual(['held_elsewhere, verified', 'held_elsewhere, verified'])
    // The take and the give-back come before any reading of this phone: the computer does not hold the input any more.
    take()
    expect(away()).toBe('free, no_fence')
    take()
    expect([here(), here()]).toEqual(['held_here, no_fence', 'held_here, verified'])
    expect(away()).toBe('free, no_fence')
    host.computerHolds = true
    expect(away()).toBe('held_elsewhere, verified')
  })

  it('reads a computer whose prompt is not verified as the holder with no fence, and the take brings the fence', () => {
    const { host, take, here, away } = view()
    host.computerHolds = true
    host.computerUnverified = true
    expect(away()).toBe('held_elsewhere, no_fence')
    take()
    expect([here(), here()]).toEqual(['held_here, no_fence', 'held_here, verified'])
    expect(away()).toBe('free, no_fence')
  })

  it('keeps the view without a verified prompt for as long as a test holds the fence', () => {
    const { host, take, here } = view()
    host.fenceHeld = true
    take()
    expect([here(), here(), here()]).toEqual(['held_here, no_fence', 'held_here, no_fence', 'held_here, no_fence'])
    host.fenceHeld = false
    expect(here()).toBe('held_here, verified')
    expect(host.unprovedReads).toBe(3)
  })

  it('answers a read that no view makes as before: held elsewhere only where a test says the computer holds the input', () => {
    const host = new ScriptedLaunching(refuse)
    expect(said(host.read(SESSION, false, null))).toBe('free, no_fence')
    host.computerHolds = true
    expect(said(host.read(SESSION, false, null))).toBe('held_elsewhere, verified')
    // A read that no view makes takes no input: the computer still holds it.
    expect(said(host.read(SESSION, false, null))).toBe('held_elsewhere, verified')
  })
})
