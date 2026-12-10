/**
 * The rules of the terminal view that need no screen: which fact its one status line says, the room
 * the program's screen has and the floor under it, what a composition may send, and when a drag
 * closes the tray.
 */

import { describe, expect, it } from 'vitest'

import { compositionSends } from '../../src/terminal/composition'
import { dismissByDrag, dragOffset, ignoresPointer, speedOf } from '../../src/mobile/model/tray-drag'
import { statusLineOf, lostWords, type StatusFacts } from '../../src/mobile/model/terminal-status'
import { bodyRoom, endRest, keysInView, rowsThatFit, toldFits } from '../../src/mobile/model/terminal-room'

const NOTHING: StatusFacts = {
  lost: null,
  limit: null,
  cannotType: null,
  ended: null,
  presentation: null,
  unsent: null,
  waiting: null
}

describe('the status line', () => {
  it('says nothing where no fact holds, and ignores a fact with no words', () => {
    expect(statusLineOf(NOTHING)).toBeNull()
    expect(statusLineOf({ ...NOTHING, unsent: '' })).toBeNull()
  })

  it('says the first fact that holds, in the fixed order', () => {
    const all: StatusFacts = {
      lost: 'lost',
      limit: 'limit',
      cannotType: 'cannot type',
      ended: 'ended',
      presentation: 'presentation',
      unsent: 'unsent',
      waiting: 'waiting'
    }
    // Each fact in turn stops holding, in the order it is read: the next one is then the line.
    expect(statusLineOf(all)?.tier).toBe('lost')
    expect(statusLineOf({ ...all, lost: null })?.tier).toBe('limit')
    expect(statusLineOf({ ...all, lost: null, limit: null })?.tier).toBe('cannot-type')
    expect(statusLineOf({ ...all, lost: null, limit: null, cannotType: null })?.tier).toBe('ended')
    const rest = { ...all, lost: null, limit: null, cannotType: null, ended: null }
    expect(statusLineOf(rest)?.tier).toBe('unsent')
    expect(statusLineOf({ ...rest, unsent: null })?.tier).toBe('waiting')
    expect(statusLineOf({ ...rest, unsent: null, waiting: null })?.tier).toBe('presentation')
  })

  it('puts input that was not sent above the presentation and above a held message', () => {
    const both = { ...NOTHING, presentation: 'shown in a window', unsent: 'That key was not sent.' }
    expect(statusLineOf(both)?.tier).toBe('unsent')
    expect(statusLineOf({ ...both, unsent: null })?.tier).toBe('presentation')
    const held = { ...both, waiting: 'Your message is not sent yet.' }
    expect(statusLineOf(held)?.tier).toBe('unsent')
    expect(statusLineOf({ ...held, unsent: null })?.tier).toBe('waiting')
  })

  it('leaves what ends or blocks typing above the refusal', () => {
    const refused = { ...NOTHING, unsent: 'That key was not sent.' }
    expect(statusLineOf({ ...refused, lost: 'Trying to reach your computer.' })?.tier).toBe('lost')
    expect(statusLineOf({ ...refused, limit: 'No room.' })?.tier).toBe('limit')
    expect(statusLineOf({ ...refused, ended: 'Control ended.' })?.tier).toBe('ended')
  })

  it('says that the phone is trying to reach the computer since the time it first saw the loss, and no more', () => {
    const words = lostWords(0, () => '14:05')
    expect(words).toBe('Trying to reach your computer since 14:05.')
    // It claims neither that the computer has been out of contact since then nor that the loss is the computer's.
    expect(words).not.toMatch(/out of contact|has been/)
  })

  it('names no time where none was recorded', () => {
    expect(lostWords(null)).toBe('Your computer is out of contact.')
  })
})

describe('the room of the program’s screen', () => {
  it('counts the whole rows that fit once the grid’s padding is taken', () => {
    expect(rowsThatFit(100, 10, 10)).toBe(9)
    expect(rowsThatFit(5, 10, 10)).toBe(0)
    expect(rowsThatFit(100, 0, 0)).toBe(0)
  })

  it('tells the size that fits the room from one that is a row short or a row over', () => {
    expect(toldFits(9, 100, 10, 10)).toBe(true)
    expect(toldFits(8, 100, 10, 10)).toBe(false)
    expect(toldFits(10, 100, 10, 10)).toBe(false)
  })

  it('keeps the view at its floor and says how far the body scrolls for it', () => {
    expect(bodyRoom(300, 90)).toEqual({ view: 300, scroll: 0 })
    expect(bodyRoom(60, 90)).toEqual({ view: 90, scroll: 30 })
    expect(bodyRoom(-5, 90)).toEqual({ view: 90, scroll: 90 })
  })

  it('rests a scrolling body at its end and leaves one that does not scroll alone', () => {
    expect(endRest(100, 160, 0)).toBe(60)
    expect(endRest(100, 160, 60)).toBeNull()
    expect(endRest(100, 100, 0)).toBeNull()
  })

  it('counts the keys that stand whole beside the fixed controls', () => {
    // 320 points wide, 8 each side; the switch's cell 64, a gap 8, the more key 44 and its 2 of border.
    expect(keysInView(304, 64 + 8 + 44 + 2, 44)).toBe(4)
    // On Android the keys are 48 wide.
    expect(keysInView(304, 64 + 8 + 48 + 2, 48)).toBe(3)
    expect(keysInView(374, 64 + 8 + 44 + 2, 44)).toBe(5)
    expect(keysInView(100, 120, 44)).toBe(0)
  })
})

describe('what a composition may send', () => {
  const ENDED = { dropped: false, focused: true, began: 3, now: 3 }

  it('sends where it ends in the field that has the focus, under the control it began with', () => {
    expect(compositionSends(ENDED)).toBe(true)
  })

  it('sends nothing once an exit has dropped it', () => {
    expect(compositionSends({ ...ENDED, dropped: true })).toBe(false)
  })

  it('sends nothing where the field lost the focus, or control was lost or taken again', () => {
    expect(compositionSends({ ...ENDED, focused: false })).toBe(false)
    expect(compositionSends({ ...ENDED, now: null })).toBe(false)
    expect(compositionSends({ ...ENDED, now: 4 })).toBe(false)
    expect(compositionSends({ ...ENDED, began: null, now: null })).toBe(false)
  })
})

describe('the tray’s drag', () => {
  it('follows the finger down one to one and meets friction going up', () => {
    expect(dragOffset(100, 160, 200)).toBe(60)
    expect(dragOffset(100, 40, 200)).toBeLessThan(0)
    expect(dragOffset(100, 40, 200)).toBeGreaterThan(-60)
  })

  it('reads the speed of the last stretch of the drag, down positive', () => {
    expect(speedOf([])).toBe(0)
    expect(speedOf([{ y: 0, t: 0 }])).toBe(0)
    expect(speedOf([{ y: 0, t: 0 }, { y: 10, t: 50 }, { y: 30, t: 100 }])).toBeCloseTo(0.3)
    // A pause before the last moves is not part of the speed.
    expect(speedOf([{ y: 0, t: 0 }, { y: 100, t: 10 }, { y: 100, t: 400 }, { y: 101, t: 450 }])).toBeCloseTo(0.02)
  })

  it('closes the tray for a quick flick or a long drag, and never for a pull up', () => {
    expect(dismissByDrag({ offset: 20, height: 200, speed: 0.2 })).toBe(true)
    expect(dismissByDrag({ offset: 20, height: 200, speed: 0.05 })).toBe(false)
    expect(dismissByDrag({ offset: 80, height: 200, speed: 0 })).toBe(true)
    expect(dismissByDrag({ offset: -30, height: 200, speed: 0.5 })).toBe(false)
  })

  it('ignores a second finger while one drags', () => {
    expect(ignoresPointer(1, 2)).toBe(true)
    expect(ignoresPointer(1, 1)).toBe(false)
    expect(ignoresPointer(null, 2)).toBe(false)
  })
})
