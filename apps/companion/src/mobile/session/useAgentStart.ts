/**
 * The one owner of an agent start that is pressed in the conversation and made in the terminal.
 *
 * The host takes a launch only from the link that holds the terminal's input, and that link lives only
 * while the terminal view shows. A press of a start in the palette therefore arms that one offer and shows
 * the terminal. The terminal view then reads the launch surface on its own link, and only where that read
 * says that nobody holds the input does the armed start take control; where it says that another holds
 * it, the start ends with no take and no launch, in the holder's words. Once control is held and the row
 * stands, the start makes the same launch on that link: one launch for one press, and only where the row
 * still offers the same agent with the same complete command. The palette's own read (the session link's,
 * made before the press) can be old and decides only whether a start is lit; it never decides a take.
 *
 * The take itself is not conditional on the lease. The interval between the terminal view's read and the
 * host's acquire is longer than one round trip, the read carries no epoch for the take to quote, and nothing
 * tells a holder that lost its input. A holder that comes in that interval loses its input to the take, as it
 * does where the person turns the switch on. A conditional take, made on the view's link with the epoch of
 * the lease that the read saw (the host's snapshot carries it), is the way to close the interval.
 *
 * No view is kept open under the conversation, and no launch is made that needs no control. The offer is
 * armed for ten seconds; one that cannot be made in that time says the surface's reason, where it has
 * one, and makes no launch. Leaving the terminal, the end of the view or of the opening, a refused take
 * and the person's own input disarm it. While a launch of this screen is pending (the flight that the row
 * and the palette share), no press arms anything.
 *
 * One hook owns the armed offer for the palette; the flight itself is the row's (`useLaunchChips`),
 * which this hook is given, since two instances would each have a guard of their own.
 */

import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react'

import type { TerminalControl } from '../../host/port'
import type { LaunchOffer } from '../../model/launch'
import { unmadeWords } from './palette-rules'
import type { LaunchChipsState } from './useLaunchChips'

/** How long a start stays armed, from its press. */
export const ARMED_LIFE_MS = 10_000

/** What the controller is given by the session screen. */
export interface AgentStartInput {
  /** Which view the screen shows. */
  readonly pane: 'semantic' | 'terminal' | 'output'
  /** Whether the opening has ended or been refused. */
  readonly over: boolean
  /** Whether the terminal view has ended. */
  readonly viewEnded: boolean
  /** The terminal view's control, or null before the view is ready. */
  readonly control: TerminalControl | null
  /** Whether this device holds the right to type. */
  readonly canControl: boolean
  /** Whether the host is in contact. */
  readonly connected: boolean
  /** How many inputs the person has made through the terminal view. */
  readonly inputsSubmitted: number
  /** The row's state, read on the terminal view's own link. */
  readonly chips: LaunchChipsState
  /** Takes control of the terminal. */
  readonly takeControl: () => void
  /** Shows the terminal. */
  readonly showTerminal: () => void
  /** Told once when the armed start has begun its launch: the focus goes to the program's keyboard. */
  readonly onLaunched?: () => void
  /** Says a passing message. */
  readonly say: (words: string, tone: 'danger') => void
}

/** What the screen is given back. */
export interface AgentStart {
  /** The plugin of the offer that is armed, or null. */
  readonly armed: string | null
  /** Presses a start of the palette. Whether it armed one: a press while one is armed, or while a launch is pending, arms none. */
  readonly press: (offer: LaunchOffer) => boolean
}

interface Armed {
  readonly offer: LaunchOffer
  /** The time after which it makes nothing, on the clock that goes on while the application is held. */
  readonly deadline: number
}

/** Owns the armed offer of one session screen. */
export function useAgentStart(input: AgentStartInput): AgentStart {
  const { pane, over, viewEnded, control, canControl, inputsSubmitted, chips, takeControl, say } = input

  const [armed, setArmed] = useState<Armed | null>(null)
  // The same fact for a second press in the same event, before the state has been drawn.
  const armedNow = useRef<Armed | null>(null)
  // Whether the terminal has shown since the offer was armed, whether control has been asked for, and the
  // inputs the person had made through the view when it was first ready (a view counts its own).
  const seen = useRef(false)
  const took = useRef(false)
  const baseline = useRef<number | null>(null)
  const disarm = useCallback(() => {
    armedNow.current = null
    setArmed(null)
  }, [])

  const latest = useRef(input)
  useLayoutEffect(() => {
    latest.current = input
  })

  const press = useCallback((offer: LaunchOffer): boolean => {
    if (armedNow.current !== null || latest.current.chips.flying) return false
    const next: Armed = { offer, deadline: Date.now() + ARMED_LIFE_MS }
    armedNow.current = next
    seen.current = false
    took.current = false
    baseline.current = null
    setArmed(next)
    latest.current.showTerminal()
    return true
  }, [])

  // Says, in the surface's own words, that an armed offer made no launch, where the surface has words for it.
  // The instruction to take control is left out where this start's own take is pending or control is held.
  const sayUnmade = useCallback(() => {
    const now = latest.current
    const holding = took.current || now.control?.state === 'taking' || now.control?.state === 'controlling'
    const words = unmadeWords(now.chips.reading, now.canControl, now.connected, holding)
    if (words !== null) say(words, 'danger')
  }, [say])

  // The bound: an offer that has not been made in time says why and makes no launch.
  useEffect(() => {
    if (armed === null) return
    const timer = window.setTimeout(
      () => {
        if (armedNow.current === null) return
        sayUnmade()
        disarm()
      },
      Math.max(0, armed.deadline - Date.now())
    )
    return () => {
      window.clearTimeout(timer)
    }
  }, [armed, sayUnmade, disarm])

  // What the screen shows decides the armed offer at each drawing: it waits, it is spent, or it is made.
  useEffect(() => {
    if (armed === null) return
    const verdict = ((): 'wait' | 'spent' | 'unmade' => {
      if (pane === 'terminal') seen.current = true
      // Gone from the terminal, or the view or the opening ended: the person's own move, or no terminal to start in.
      if (seen.current && (pane !== 'terminal' || over || viewEnded)) return 'spent'
      if (pane !== 'terminal' || control === null) return 'wait'
      // The person's own input comes before the launch and is not to be followed by one they did not press.
      baseline.current ??= inputsSubmitted
      if (inputsSubmitted !== baseline.current) return 'spent'
      // A launch that the row made while this start waited is the person's own: this start ends with no words and
      // makes none, so one press gives at most one launch.
      if (chips.flying) return 'spent'
      if (Date.now() >= armed.deadline) return 'unmade'
      if (!took.current) {
        if (control.state === 'controlling') {
          took.current = true
        } else if (!canControl) {
          // This device may not type: the view's own status line says so, and there is nothing to start.
          return 'spent'
        } else if (control.state === 'watching') {
          // The take waits for a read on the terminal view's own link, made after the press: control is taken
          // only where that read says that nobody holds the input. Another holder ends the start with no take.
          const reading = chips.reading
          if (reading === null) return 'wait'
          if (reading.state === 'served' && reading.surface.input === 'held_here') return 'wait'
          if (reading.state !== 'served' || reading.surface.input !== 'free') return 'unmade'
          took.current = true
          takeControl()
          return 'wait'
        } else {
          return 'wait'
        }
      } else if (control.state === 'watching') {
        // Control was asked for and is not held: it was refused or it ended, and the view says why where it has a reason.
        return 'spent'
      }
      if (control.state !== 'controlling' || chips.drawing.kind !== 'row' || !chips.lit) return 'wait'
      // The row's offer must be the one that was pressed: the same agent with the same complete command.
      const offer = chips.drawing.offers.find((each) => each.plugin_id === armed.offer.plugin_id)
      if (offer === undefined || JSON.stringify(offer.command) !== JSON.stringify(armed.offer.command)) return 'unmade'
      if (!chips.start(offer)) return 'wait'
      latest.current.onLaunched?.()
      return 'spent'
    })()
    if (verdict === 'wait') return
    if (verdict === 'unmade') sayUnmade()
    // The offer is spent by what the screen shows now, which only a drawing can say.
    disarm()
  })

  return { armed: armed?.offer.plugin_id ?? null, press }
}
