/**
 * The flow that pairs another computer and the first launch say the same thing at the same step, in
 * the same words. Each is drawn by its own code, so this reads both sources and holds the shared
 * sentences equal: a later change to one fails here until the other follows.
 */

import { describe, expect, it } from 'vitest'

import { COMPARE_VALUE } from '../../src/mobile/first-run/words'
import firstLaunch from '../../src/mobile/first-run/screens.tsx?raw'
import flow from '../../src/pairing/PairingFlow.tsx?raw'

/** A source with each run of white space as one space, as a person reads it. */
const squeeze = (source: string): string => source.replace(/\s+/g, ' ')

describe('the flow that pairs another computer and the first launch', () => {
  it.each([
    '<code>kr pair</code> in a terminal',
    '<SetupGuideAddress />',
    'Paste code',
    'Type this value on your computer',
    'Reaching your computer',
    'Pair with this code?'
  ])('both say %s', (words) => {
    expect(squeeze(flow)).toContain(words)
    expect(squeeze(firstLaunch)).toContain(words)
  })

  it('both ask the person to compare the value in the same sentence', () => {
    const sentence = COMPARE_VALUE.replace('another phone', 'another {device}').replace(
      'approve this phone',
      'approve {thisDevice}'
    )
    expect(squeeze(flow)).toContain(sentence)
  })
})
