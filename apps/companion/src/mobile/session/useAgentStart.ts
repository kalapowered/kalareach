/**
 * The one owner of an agent start that is pressed in the conversation and made in the terminal.
 *
 * The host takes a launch only from the link that holds the terminal's input, and that link lives only
 * while the terminal view shows. A press of a start in the palette therefore arms that one offer, shows
 * the terminal, takes control where this phone may and does not have it, and makes the same launch on
 * the terminal view's own link when that link's read says the row is live: one launch for one press. No
 * view is kept open under the conversation, and no launch is made that needs no control. The offer is
 * armed for ten seconds, the bound that the take of a session this phone started has always had; one
 * that cannot be made in that time says the surface's reason and makes no launch. Leaving the terminal,
 * the end of the view or of the opening, a refused take and the person's own input disarm it.
 *
 * The mark of a session that this phone started (its one take of control at the opening) is spent at the
 * first press, so that opening on the conversation does not spend it. While it stands, that press may take
 * control from the holder that the surface names, which only a session this phone just started can have.
 * The mark ends too ten seconds after the first drawing and when the screen goes.
 *
 * One hook owns the armed offer and the flight for the palette and the row: the flight itself is the row's
 * (`useLaunchChips`), which this hook is given, since two instances would each have a guard of their own.
 */

import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react'

import type { TerminalControl } from '../../host/port'
import type { LaunchOffer } from '../../model/launch'
import { unmadeWords } from './palette-rules'
import type { LaunchChipsState } from './useLaunchChips'

/** How long a start stays armed, and how long the mark of a started session stays, from their beginning. */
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
  /** Whether this phone just started the session with no window of the computer's own. */
  readonly startedHere: boolean
  /** Told once when the mark is spent. */
  readonly onStartSpent?: () => void
  /** Says a passing message. */
  readonly say: (words: string, tone: 'danger') => void
}

/** What the screen is given back. */
export interface AgentStart {
  /** The plugin of the offer that is armed, or null. */
  readonly armed: string | null
  /** Whether the mark of a started session stands. */
  readonly marked: boolean
  /** Presses a start of the palette. Whether it armed one: a press while one is armed arms none. */
  readonly press: (offer: LaunchOffer) => boolean
}

interface Armed {
  readonly offer: LaunchOffer
  /** The time after which it makes nothing, on the clock that goes on while the application is held. */
  readonly deadline: number
}

/** Owns the mark and the armed offer of one session screen. */
export function useAgentStart(input: AgentStartInput): AgentStart {
  const { pane, over, viewEnded, control, canControl, inputsSubmitted, chips, takeControl, startedHere, onStartSpent, say } = input

  // The mark: spent once, by the first press, by its time, or by the screen's going.
  const mark = useRef(startedHere)
  const [marked, setMarked] = useState(startedHere)
  const spendMark = useCallback(() => {
    if (!mark.current) return
    mark.current = false
    setMarked(false)
    onStartSpent?.()
  }, [onStartSpent])
  const screenOpen = useRef(false)
  useEffect(() => {
    screenOpen.current = true
    const timer = mark.current ? window.setTimeout(spendMark, ARMED_LIFE_MS) : null
    return () => {
      screenOpen.current = false
      if (timer !== null) window.clearTimeout(timer)
      // A development rehearsal of this cleanup runs the effect again at once, and the screen stays; a
      // screen that has gone is told as soon as the commit is over.
      queueMicrotask(() => {
        if (!screenOpen.current) spendMark()
      })
    }
  }, [spendMark])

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

  const press = useCallback(
    (offer: LaunchOffer): boolean => {
      if (armedNow.current !== null) return false
      const next: Armed = { offer, deadline: Date.now() + ARMED_LIFE_MS }
      armedNow.current = next
      seen.current = false
      took.current = false
      baseline.current = null
      setArmed(next)
      spendMark()
      latest.current.showTerminal()
      return true
    },
    [spendMark]
  )

  // Says, in the surface's own words, that an armed offer made no launch.
  const sayUnmade = useCallback(() => {
    const now = latest.current
    say(unmadeWords(now.chips.reading, now.canControl, now.connected), 'danger')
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
      if (Date.now() >= armed.deadline) return 'unmade'
      if (!took.current) {
        if (control.state === 'controlling') {
          took.current = true
        } else if (!canControl) {
          // This device may not type: the view's own status line says so, and there is nothing to start.
          return 'spent'
        } else if (control.state === 'watching') {
          took.current = true
          takeControl()
          return 'wait'
        } else {
          return 'wait'
        }
      } else if (control.state === 'watching') {
        // Control was asked for and is not held: it was refused or it ended, and the view says why.
        return 'spent'
      }
      if (control.state !== 'controlling' || chips.drawing.kind !== 'row' || !chips.lit) return 'wait'
      const offer = chips.drawing.offers.find((each) => each.plugin_id === armed.offer.plugin_id)
      if (offer === undefined) return 'unmade'
      return chips.start(offer) ? 'spent' : 'wait'
    })()
    if (verdict === 'wait') return
    if (verdict === 'unmade') sayUnmade()
    // The offer is spent by what the screen shows now, which only a drawing can say.
    disarm()
  })

  return { armed: armed?.offer.plugin_id ?? null, marked, press }
}
