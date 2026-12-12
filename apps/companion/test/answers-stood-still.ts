/**
 * The wait of a case that presses an answer of the needs-you sheet.
 *
 * The answers take a press only if it began after the clock of the answers ran out, `ANSWERS_SETTLE_MS`
 * after the last change of the list of causes. The first of those causes is the sheet's own arrival: the
 * sheet draws frame by frame, and its element reads `data-presentation="here"` once it has come to rest.
 * The arrival starts the clock again one render after that drawing. How long the frames take is the
 * machine's answer, so on a slow one the arrival can come after the first clock has run out, and the
 * answers then say `data-settled="true"` while the sheet still moves. A press made then is dropped, and
 * a case that waits once for `data-settled="true"` can make it.
 *
 * So this waits for the sheet to be at rest, and then for the answers to say they stand still AND for a
 * whole `ANSWERS_SETTLE_MS` to have passed since the rest was seen. The second condition closes the one
 * render in which the answers still say what the first clock said: a `true` that came from that clock is
 * gone within that render, and a `true` from the clock that the arrival started cannot come sooner than
 * a whole settle time after the arrival. When the sheet arrives before the first clock runs out, the
 * wait costs what the settle time always cost; when it arrives late, at most one settle time more.
 *
 * Call it on the real clock, before a case takes the clock in hand.
 */

import { screen, waitFor } from '@testing-library/react'
import { expect } from 'vitest'

import { ANSWERS_SETTLE_MS } from '../src/mobile/needs-you/settle'

/** Waits until the needs-you sheet is at rest and its answers take a press. */
export async function stoodStill(): Promise<void> {
  const { answers, sheet } = await waitFor(() => {
    const answers = screen.getByTestId('needs-you-sheet')
    const sheet = answers.closest('.sheet')
    expect(sheet).toHaveAttribute('data-presentation', 'here')
    return { answers, sheet }
  })
  const seen = performance.now()
  // A replacement must not inherit the time we observed on the original sheet.
  const result = await waitFor(() => {
    if (screen.queryByTestId('needs-you-sheet') !== answers) return 'answers replaced'
    if (answers.closest('.sheet') !== sheet) return 'sheet replaced'
    if (sheet?.getAttribute('data-presentation') !== 'here') return 'sheet left'
    expect(answers).toHaveAttribute('data-settled', 'true')
    expect(performance.now() - seen).toBeGreaterThanOrEqual(ANSWERS_SETTLE_MS)
    return 'settled'
  })
  expect(result, 'the same sheet stays here until its answers settle').toBe('settled')
}
