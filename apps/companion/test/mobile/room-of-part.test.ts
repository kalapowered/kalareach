/**
 * The room in which a part of the sheet is seen. The block that commits sticks over the lower part of what
 * goes by under it, so a part outside the block, the lines of a host with its registrable domain at their
 * end among them, is seen only above the block, though the sheet's own rectangle holds what the block covers.
 * A part of the block has the whole room.
 */

import { afterEach, describe, expect, it, vi } from 'vitest'

import type { Frame } from '../../src/components/resting'
import { isWhole, roomOfPart, TOLERANCE } from '../../src/mobile/needs-you/room'

afterEach(() => {
  vi.restoreAllMocks()
})

/** The sheet's rectangle less the grip: the room before the block is taken off. */
const ROOM: Frame = { left: 0, top: 120, right: 390, bottom: 700 }

/** Where the block's top stands: it covers the sheet's lower part from here down. */
const BLOCK_TOP = 560

function rectOf(frame: Frame): DOMRect {
  return {
    ...frame,
    x: frame.left,
    y: frame.top,
    width: frame.right - frame.left,
    height: frame.bottom - frame.top,
    toJSON: () => ({})
  }
}

/** A block that holds a control, with its top at `top`, and a part beside it, as the sheet draws them. */
function sheet(top: number = BLOCK_TOP) {
  const block = document.createElement('div')
  const control = document.createElement('button')
  block.append(control)
  const host = document.createElement('p')
  vi.spyOn(block, 'getBoundingClientRect').mockReturnValue(rectOf({ left: 0, top, right: 390, bottom: ROOM.bottom }))
  return { block, control, host }
}

/** The lines of a host of three lines of 40 pixels, which end at `bottom`. */
function hostEndingAt(bottom: number): Frame {
  return { left: 24, top: bottom - 120, right: 366, bottom }
}

describe('the room of a part that the block that commits can cover', () => {
  it('ends a part outside the block at the block’s top', () => {
    const { block, host } = sheet()
    expect(roomOfPart(host, ROOM, block)).toEqual({ ...ROOM, bottom: BLOCK_TOP })
  })

  it('takes a host whose last line, with the domain, stands under the block as not whole', () => {
    const { block, host } = sheet()
    // The host ends inside the sheet's rectangle and its last line lies under the block.
    const under = hostEndingAt(BLOCK_TOP + 40)
    expect(isWhole(under, ROOM), 'the sheet’s own rectangle holds every line of it').toBe(true)
    expect(isWhole(under, roomOfPart(host, ROOM, block)), 'the block covers its last line').toBe(false)
  })

  it('takes a host that ends at the block’s top as whole, and one that ends past the tolerance as not whole', () => {
    const { block, host } = sheet()
    const room = roomOfPart(host, ROOM, block)
    expect(isWhole(hostEndingAt(BLOCK_TOP), room)).toBe(true)
    expect(isWhole(hostEndingAt(BLOCK_TOP + TOLERANCE), room)).toBe(true)
    expect(isWhole(hostEndingAt(BLOCK_TOP + TOLERANCE + 1), room)).toBe(false)
  })

  it('gives a part of the block the whole room', () => {
    const { block, control } = sheet()
    expect(roomOfPart(control, ROOM, block)).toEqual(ROOM)
    const open: Frame = { left: 24, top: 600, right: 366, bottom: 644 }
    expect(isWhole(open, roomOfPart(control, ROOM, block)), 'Open stands in the block and is whole there').toBe(true)
  })

  it('gives every part the whole room where there is no block', () => {
    const { host } = sheet()
    expect(roomOfPart(host, ROOM, null)).toEqual(ROOM)
  })

  it('keeps the room where the block lies below it, out of the sheet’s scroll', () => {
    const { block, host } = sheet(ROOM.bottom + 300)
    expect(roomOfPart(host, ROOM, block)).toEqual(ROOM)
  })
})
