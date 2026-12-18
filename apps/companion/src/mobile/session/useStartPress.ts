/**
 * What decides whether a press on one of the row's start buttons starts an agent.
 *
 * A start is a deliberate act of one press, from its begin to its release, on the button that the person
 * aimed at. Two guards keep it so, as Send and Stop keep theirs:
 *
 * - The settle time (`SETTLE_MS`). The row's place, or the row, that comes where nothing of the row stood a
 *   moment before (a command ended, an agent quit, a keyboard went down, a launch settled, a reading drew the
 *   place) takes no press that begins within the settle time after it came: a tap that was meant for what
 *   stood there before does not start an agent, and nothing is said of it. There is one deadline for the
 *   place and the row in it, and it holds whatever the controls are at the press's begin. The deadline starts again
 *   where the agents drawn change (one is taken out or added), since the buttons that stay have moved. A button that
 *   turns from dimmed to live in its place sets no deadline and clears none: the person aimed at that
 *   button, and a take of control followed at once by a start works where the place is older than the
 *   settle time. A press at once after a take is refused where the place itself came less than that ago.
 * - The press's own values. A press commits only where the button stayed live for the whole press and, at
 *   the release, the command that the button shows, the prompt's generation and buffer revision that the
 *   launch quotes and the control's own number (the number of the request that the program's input names)
 *   are those at the press's begin. The control is compared by that number and not by its state word or a
 *   count of the changes a render shows: another request that ends in the same word, and two requests that
 *   one render combines, are other controls. A press that began live, passed a dimmed moment and met a new
 *   control, or that met another command under the same agent, commits nothing.
 *
 * The shared commit button is not changed: the row hands it this guard.
 */

import { useLayoutEffect, useMemo, useRef } from 'react'

import type { PressGuard } from '../../components/ui'
import type { LaunchOffers } from '../../model/launch'
import type { ChipsDrawing } from './launch-chips'
import { SETTLE_MS } from './settle'

/** What stands in the row's place: nothing of it, its dimmed place, or its live buttons. */
export type RowStands = 'none' | 'place' | 'row'

/** What a press keeps from its begin, and meets again at its release. */
interface Kept {
  readonly plugin: string
  /** The offer's command, as the host gave it. */
  readonly command: string
  readonly generation: string
  readonly revision: string
  /** The number of the control request that was shown, or null where there was none. */
  readonly control: number | null
  /** How many times the buttons have gone from live to not live. */
  readonly run: number
}

/** What the row shows now: read at a press's begin and at its release. */
interface Shown {
  readonly drawing: ChipsDrawing
  readonly offers: LaunchOffers | null
  readonly control: number | null
}

/**
 * The guard of the row's start buttons.
 *
 * `stands` is what stands in the row's place now, `live` whether its buttons can be pressed, and
 * `controlNumber` the number of the control request that the screen shows (the one the program's input uses).
 */
export function useStartPress({
  stands,
  live,
  controlNumber,
  drawing,
  offers
}: {
  readonly stands: RowStands
  readonly live: boolean
  readonly controlNumber: number | null
  readonly drawing: ChipsDrawing
  readonly offers: LaunchOffers | null
}): PressGuard {
  // When the place or the row last came where nothing of the row stood, or its list of agents changed, on the clock that
  // a press's begin is read on. A place that turns into the row, or the row into its place, sets nothing and clears
  // nothing.
  const settleFrom = useRef(Number.NEGATIVE_INFINITY)
  const stood = useRef<RowStands>('none')
  const listed = useRef('')
  useLayoutEffect(() => {
    const list = offers === null ? '' : offers.map((each) => each.plugin_id).join('\n')
    if (stands !== 'none' && (stood.current === 'none' || listed.current !== list)) settleFrom.current = performance.now()
    stood.current = stands
    listed.current = list
  }, [stands, offers])

  // How many times the buttons have gone from live to not live (dimmed, or gone with the row), and whether
  // they are live now.
  const run = useRef(0)
  const wasLive = useRef(false)
  useLayoutEffect(() => {
    if (!live && wasLive.current) run.current += 1
    wasLive.current = live
  }, [live])

  const shown = useRef<Shown>({ drawing, offers, control: controlNumber })
  useLayoutEffect(() => {
    shown.current = { drawing, offers, control: controlNumber }
  })

  return useMemo<PressGuard>(
    () => ({
      begin: (button, began) => {
        if (began < settleFrom.current + SETTLE_MS) return null
        const { drawing: now, offers: offered, control } = shown.current
        if (now.kind !== 'row' || !wasLive.current) return null
        const plugin = button.dataset['offer']
        const offer = offered?.find((each) => each.plugin_id === plugin)
        if (plugin === undefined || offer === undefined) return null
        const kept: Kept = {
          plugin,
          command: JSON.stringify(offer.command),
          generation: now.promptGeneration,
          revision: now.bufferRevision,
          control,
          run: run.current
        }
        return kept
      },
      end: (_button, kept) => {
        const was = kept as Kept
        const { drawing: now, offers: offered, control } = shown.current
        if (now.kind !== 'row' || !wasLive.current || was.run !== run.current) return false
        const offer = offered?.find((each) => each.plugin_id === was.plugin)
        return (
          offer !== undefined &&
          JSON.stringify(offer.command) === was.command &&
          now.promptGeneration === was.generation &&
          now.bufferRevision === was.revision &&
          control === was.control
        )
      }
    }),
    []
  )
}
