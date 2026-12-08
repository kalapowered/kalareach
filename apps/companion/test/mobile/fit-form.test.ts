/**
 * The decision of the block's form at its threshold: the block and what stands above it, against the room.
 */

import { describe, expect, it } from 'vitest'

import { formFor } from '../../src/mobile/needs-you/fit'
import { TOLERANCE } from '../../src/mobile/needs-you/room'

describe('the form of the block that commits at the threshold of the room', () => {
  it('fits where block and first line come to the room, and one tolerance over it, and scrolls one pixel beyond', () => {
    const block = 120
    const above = 380
    const room = block + above
    expect(formFor(block, above, room), 'block and first line equal the room').toBe('fits')
    expect(formFor(block, above + TOLERANCE, room), 'one tolerance over the room').toBe('fits')
    expect(formFor(block, above + TOLERANCE + 1, room), 'one pixel beyond the tolerance').toBe('scrolls')
  })
})
