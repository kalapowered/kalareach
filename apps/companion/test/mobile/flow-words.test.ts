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
    '<code>kr pair</code> in a new terminal window, outside any KalaReach session.',
    '<SetupGuideAddress />',
    'Paste code',
    'Type this value on your computer',
    'Reaching your computer',
    'Pair with this code?'
  ])('both say %s', (words) => {
    expect(squeeze(flow)).toContain(words)
    expect(squeeze(firstLaunch)).toContain(words)
  })

  // Each sentence of the setup words stands whole as a row: a part of a sentence cannot see a change
  // in the words around it.
  it.each([
    ['KalaReach runs on your computer. This phone pairs with it.'],
    ['Open a terminal on your computer'],
    ['On a Mac, open the Terminal app.'],
    ['Install KalaReach'],
    ['Go to <SetupGuideAddress /> on the computer and paste its install command into the terminal.'],
    ['Get a pairing code'],
    ['When the install ends, follow the terminal until it shows a code.'],
    ['Already installed? Run <code>kr pair</code> in a new terminal window, outside any KalaReach session.']
  ])('the first launch says %s', (sentence) => {
    expect(squeeze(firstLaunch)).toContain(sentence)
  })

  it.each([
    ['On that computer, run <code>kr pair</code> in a new terminal window, outside any KalaReach session.'],
    ['Not installed there yet? Its setup guide is at <SetupGuideAddress />.']
  ])('the flow says %s', (sentence) => {
    expect(squeeze(flow)).toContain(sentence)
  })

  it('both ask the person to compare the value in the same sentence', () => {
    const sentence = COMPARE_VALUE.replace('another phone', 'another {device}').replace(
      'approve this phone',
      'approve {thisDevice}'
    )
    expect(squeeze(flow)).toContain(sentence)
  })
})
