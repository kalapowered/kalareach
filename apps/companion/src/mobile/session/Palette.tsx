/**
 * What the conversation of a session says where no agent runs: the palette of agent starts, or the one
 * line that says why there is none.
 *
 * Each start is the row's own control, with its words and its size (`launch-chips.ts`). A press does not
 * start anything here: it arms that offer, and the terminal makes the launch (`useAgentStart`). Like the
 * row's, a press is one act from its beginning to its release on the control that was aimed at, and a
 * palette that comes under a finger takes no press for a moment.
 */

import { useLayoutEffect, useMemo, useRef, type ReactNode } from 'react'

import { Button, CommitButton, type PressGuard } from '../../components/ui'
import type { LaunchOffer, LaunchOffers } from '../../model/launch'
import { CHIPS_NAME, chipName } from './launch-chips'
import { IN_TERMINAL_WORDS, NO_OFFER_WORDS, type PaletteState } from './palette-rules'
import { SETTLE_MS } from './settle'
import './launch-chips.css'
import './palette.css'

/** The room a control has, in points, at the least. */
const LEAST_TARGET = 44

/** What a press keeps from its beginning and meets again at its release. */
interface Kept {
  readonly plugin: string
  /** The offer's command, as the host gave it. */
  readonly command: string
}

/**
 * The guard of the palette's starts. A press begins only on a start that is lit and that has stood for the
 * settle time, and ends as a press only where that start is lit still and offers the same command.
 */
function usePaletteGuard(offers: LaunchOffers | null, lit: boolean): PressGuard {
  const settleFrom = useRef(Number.NEGATIVE_INFINITY)
  const stood = useRef(false)
  const stands = offers !== null && lit
  useLayoutEffect(() => {
    if (stands && !stood.current) settleFrom.current = performance.now()
    stood.current = stands
  }, [stands])
  const shown = useRef({ offers, lit })
  useLayoutEffect(() => {
    shown.current = { offers, lit }
  })
  return useMemo<PressGuard>(
    () => ({
      begin: (button, began) => {
        if (began < settleFrom.current + SETTLE_MS) return null
        const { offers: offered, lit: standing } = shown.current
        const plugin = button.dataset['offer']
        const offer = offered?.find((each) => each.plugin_id === plugin)
        if (!standing || plugin === undefined || offer === undefined) return null
        const kept: Kept = { plugin, command: JSON.stringify(offer.command) }
        return kept
      },
      end: (_button, kept) => {
        const was = kept as Kept
        const { offers: offered, lit: standing } = shown.current
        const offer = offered?.find((each) => each.plugin_id === was.plugin)
        return standing && offer !== undefined && JSON.stringify(offer.command) === was.command
      }
    }),
    []
  )
}

/** The palette, or the line that stands for it, or nothing. */
export function Palette({
  state,
  armed,
  target,
  onStart,
  onTerminal
}: {
  readonly state: PaletteState
  /** The plugin of the offer that is armed, or null. */
  readonly armed: string | null
  /** The size of a target on this platform, in points. */
  readonly target: number
  /** Presses a start. */
  readonly onStart: (offer: LaunchOffer) => void
  /** Shows the terminal. */
  readonly onTerminal: () => void
}): ReactNode {
  const offers = state.kind === 'starts' ? state.offers : null
  const lit = state.kind === 'starts' && state.lit && armed === null
  const guard = usePaletteGuard(offers, lit)
  const size = Math.max(LEAST_TARGET, target)
  switch (state.kind) {
    case 'none':
    case 'waiting':
      return null
    case 'in-terminal':
      return (
        <div className="m-palette" data-testid="palette" data-state="in-terminal">
          <p className="m-caption">{IN_TERMINAL_WORDS}</p>
          <Button data-testid="palette-terminal" style={{ minBlockSize: size }} onClick={onTerminal}>
            Terminal
          </Button>
        </div>
      )
    case 'no-offer':
      return (
        <div className="m-palette" data-testid="palette" data-state="no-offer">
          <p className="m-caption">{NO_OFFER_WORDS}</p>
        </div>
      )
    case 'reason':
      return (
        <div className="m-palette" data-testid="palette" data-state="reason">
          <p className="m-caption" data-testid="palette-reason">
            {state.words}
          </p>
          {state.act ? (
            <Button data-testid="palette-terminal" style={{ minBlockSize: size }} onClick={onTerminal}>
              Terminal
            </Button>
          ) : null}
        </div>
      )
    case 'starts':
      return (
        <div className="m-palette" data-testid="palette" data-state={state.lit ? 'lit' : 'unlit'}>
          <div className="launch-chips-row" role="group" aria-label={CHIPS_NAME}>
            {state.offers.map((offer) => (
              <CommitButton
                key={offer.plugin_id}
                data-offer={offer.plugin_id}
                disabled={!lit}
                aria-busy={armed === offer.plugin_id ? true : undefined}
                guard={guard}
                style={{ minBlockSize: size }}
                onCommit={() => {
                  onStart(offer)
                }}
              >
                <span>{chipName(offer)}</span>
              </CommitButton>
            ))}
          </div>
          {state.words === null ? null : (
            <p className="m-caption" data-testid="palette-reason">
              {state.words}
            </p>
          )}
          {state.act ? (
            <Button data-testid="palette-terminal" style={{ minBlockSize: size }} onClick={onTerminal}>
              Terminal
            </Button>
          ) : null}
        </div>
      )
  }
}
