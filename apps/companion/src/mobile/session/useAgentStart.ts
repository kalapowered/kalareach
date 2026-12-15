/**
 * The one owner of an agent start that is pressed in the conversation and made in the terminal.
 *
 * The host takes a launch only from the link that holds the terminal's input, and that link lives only
 * while the terminal view shows. A press of a start in the palette therefore arms that one offer and shows
 * the terminal. The terminal view then reads the launch surface on its own link, and only where that read
 * says that nobody holds the input does the armed start take control; where it says that another holds
 * it, the start ends with no take and no launch, in the holder's words. Once control is held and the row
 * stands, the start makes the same launch on that link: one launch for one press, and only where the row
 * still offers the same agent with the same complete command. A verified prompt from the palette
 * limits the start to that prompt. The terminal must confirm it on its own link.
 *
 * An armed start takes the input only from a lease that it saw free: the take asks the terminal view to
 * read the lease on its own link and to take it only where that read shows no holder, quoting the epoch
 * that it read. A holder that comes in after that read makes the host refuse the take, and the start
 * ends with no launch. The interval that stays is the host's own handling of one acquire, in which the
 * host decides. The person's own switch still takes the input from whoever holds it.
 *
 * No view is kept open under the conversation, and no launch is made that needs no control. The offer is
 * armed for ten seconds; one that cannot be made in that time says the surface's reason, where it has
 * one, and makes no launch. Leaving the terminal, a change of session or of opening, the end of the view
 * or of the opening, a refused take and the person's own input disarm it; after that it makes no take and no
 * launch. While a launch of this screen is pending (the flight that the row and the palette share), no press
 * arms anything.
 *
 * One hook owns the armed offer for the palette; the flight itself is the row's (`useLaunchChips`),
 * which this hook is given, since two instances would each have a guard of their own.
 */

import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react'

import type { ShellLaunchSurfaceResult } from '@kalareach/protocol'

import type { LaunchSurfaceReading, PhoneShortcut, TerminalControl } from '../../host/port'
import type { TerminalViewing } from '../../terminal/view'
import { UNVERIFIED_WORDS, type LaunchOffer } from '../../model/launch'
import { unmadeWords } from './palette-rules'
import type { LaunchChipsState, LaunchChipsInput } from './useLaunchChips'

/** How long a start stays armed, from its press. */
export const ARMED_LIFE_MS = 10_000

/** What the controller is given by the session screen. */
export interface AgentStartInput {
  /** The session the screen shows. */
  readonly session: string
  /** The token of the opening the screen holds, or null where it holds none. */
  readonly opening: string | null
  /** The terminal attempt that the shortcut will open. */
  readonly openingKey: string
  readonly currentVisit: TerminalViewing['currentVisit']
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
  readonly unreadHost: string | null
  /** How many inputs the person has made through the terminal view. */
  readonly inputsSubmitted: number
  /** The row's state, read on the terminal view's own link. */
  readonly chips: LaunchChipsState
  /** The session-link reading shown with the start button. */
  readonly paletteReading: LaunchSurfaceReading | null
  /** Take the free lease only in the foreground that supplied the shortcut. */
  readonly takeControl: (attempt: PhoneShortcut) => void
  readonly cancelShortcut: TerminalViewing['cancelShortcut']
  readonly claim: LaunchChipsInput['claim']
  readonly olderLoss: () => boolean
  /** Shows the terminal. */
  readonly showTerminal: () => void
  /** Told once when the armed start has begun its launch: the focus goes to the program's keyboard. */
  readonly onLaunched?: () => void
  /** Says a passing message. */
  readonly say: (words: string, tone: 'danger', action?: undefined, spoken?: string) => void
}

/** What the screen is given back. */
export interface AgentStart {
  /** Newest pause the phone has reported. */
  readonly foreground: number
  /** Drop pending work immediately, even when the next render already shows recovery. */
  readonly interrupt: (foreground?: number) => void
  /** The plugin of the offer that is armed, or null. */
  readonly armed: string | null
  /** Presses a start of the palette. Whether it armed one: a press while one is armed, or while a launch is pending, arms none. */
  readonly press: (offer: LaunchOffer) => boolean
}

interface Armed {
  readonly openingKey: string
  readonly attempt: PhoneShortcut
  readonly offer: LaunchOffer
  /** The session and the opening under which it was pressed. */
  readonly session: string
  readonly opening: string | null
  /** The time after which it makes nothing, on the clock that goes on while the application is held. */
  readonly deadline: number
}

/** Owns the armed offer of one session screen. */
export function useAgentStart(input: AgentStartInput): AgentStart {
  const { session, opening, pane, over, viewEnded, control, canControl, inputsSubmitted, chips, takeControl, say } =
    input

  const [armed, setArmed] = useState<Armed | null>(null)
  // The same fact for a second press in the same event, before the state has been drawn.
  const armedNow = useRef<Armed | null>(null)
  // Whether the terminal has shown since the offer was armed, whether control has been asked for, and the
  // inputs the person had made through the view when it was first ready (a view counts its own).
  const firstVisit = useRef<symbol | null>(null)
  const took = useRef(false)
  const prompt = useRef<Extract<ShellLaunchSurfaceResult['editor'], { state: 'verified' }> | null>(null)
  const baseline = useRef<number | null>(null)
  const disarm = useCallback(() => {
    armedNow.current = null
    prompt.current = null
    setArmed(null)
  }, [])

  const [foreground, setForeground] = useState(0)
  const resumed = useRef(0)
  const { cancelShortcut } = input
  const interrupt = useCallback((foreground?: number) => {
    if (foreground !== undefined) {
      resumed.current = Math.max(resumed.current, foreground)
      setForeground(resumed.current)
      if ((armedNow.current?.attempt.expected_foreground ?? 0) >= foreground) return
    }
    // A submitted launch remains cancellable after its offer has left Chat.
    cancelShortcut(foreground === undefined ? undefined : { beforeForeground: foreground })
    if (armedNow.current !== null) disarm()
  }, [cancelShortcut, disarm])

  useLayoutEffect(() => {
    const stop = () => interrupt()
    const visibility = () => {
      if (document.visibilityState === 'hidden') stop()
    }
    document.addEventListener('visibilitychange', visibility)
    window.addEventListener('pagehide', stop)
    window.addEventListener('pause', stop, true)
    return () => {
      document.removeEventListener('visibilitychange', visibility)
      window.removeEventListener('pagehide', stop)
      window.removeEventListener('pause', stop, true)
    }
  }, [interrupt])

  const latest = useRef(input)
  useLayoutEffect(() => {
    latest.current = input
  })

  const press = useCallback((offer: LaunchOffer): boolean => {
    if (armedNow.current !== null || latest.current.chips.flying) return false
    const { session: pressedIn, opening: pressedUnder } = latest.current
    if (!latest.current.connected || !latest.current.canControl || document.visibilityState === 'hidden') return false
    const palette = latest.current.paletteReading
    const attempt = latest.current.claim(palette)
    if (!attempt || attempt.expected_foreground < resumed.current) return false
    const next: Armed = {
      offer, attempt, session: pressedIn, opening: pressedUnder,
      openingKey: latest.current.openingKey, deadline: Date.now() + ARMED_LIFE_MS
    }
    const editor = palette?.state === 'served' ? palette.surface.editor : null
    prompt.current = editor?.state === 'verified' ? editor : null
    armedNow.current = next
    firstVisit.current = null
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
    const words = now.unreadHost ?? unmadeWords(now.chips.reading, now.canControl, now.connected, holding)
    if (words !== null) say(words, 'danger')
  }, [say])

  // The bound: an offer that has not been made in time says why and makes no launch.
  useEffect(() => {
    if (armed === null) return
    const timer = window.setTimeout(
      () => {
        if (armedNow.current !== armed) return
        sayUnmade()
        cancelShortcut({ only: armed.attempt.shortcut })
        disarm()
      },
      Math.max(0, armed.deadline - Date.now())
    )
    return () => {
      window.clearTimeout(timer)
    }
  }, [armed, sayUnmade, cancelShortcut, disarm])

  // What the screen shows decides the armed offer at each drawing: it waits, it is spent, or it is made.
  useEffect(() => {
    if (armed === null || armedNow.current !== armed) return
    const verdict = ((): 'wait' | 'spent' | 'launched' | 'unmade' | 'not_at_prompt' | 'changed_since_fence' => {
      // Another session or another opening than the one it was pressed under: nothing of it is taken or made.
      if (armed.session !== session || armed.opening !== opening || armed.openingKey !== input.openingKey) return 'spent'
      if (document.visibilityState === 'hidden' || over) return 'spent'
      // A late loss can delay the original visit. It cannot carry a press across a tab change or a new link.
      if (pane === 'terminal') {
        const visit = input.currentVisit()
        if (viewEnded || visit === null || (firstVisit.current !== null && firstVisit.current !== visit)) return 'spent'
        firstVisit.current = visit
      } else if (firstVisit.current !== null) return 'spent'
      if ((!input.connected || !canControl) && input.olderLoss()) return 'wait'
      if (!input.connected) return 'unmade'
      if (!canControl) return 'spent'
      if (pane !== 'terminal') return 'wait'
      // A take can temporarily remove the fence. It cannot move the press to a new prompt.
      const reading = chips.reading
      if (reading?.state === 'not_served') return 'unmade'
      if (reading !== null) {
        if (reading.contact !== armed.attempt.expected_contact || reading.foreground !== armed.attempt.expected_foreground) {
          return 'unmade'
        }
        const { editor } = reading.surface
        if (editor.state === 'unverified') {
          if (
            reading.surface.input !== 'held_elsewhere' &&
            (editor.reason === 'not_at_prompt' || editor.reason === 'changed_since_fence')
          ) return editor.reason
          if (editor.reason !== 'no_fence' && editor.reason !== 'reader_pending') return 'unmade'
        } else {
          prompt.current ??= editor
          const kept = prompt.current
          if (
            kept.prompt_generation !== editor.prompt_generation ||
            kept.buffer_revision !== editor.buffer_revision ||
            kept.cwd_revision !== editor.cwd_revision
          ) {
            return 'changed_since_fence'
          }
        }
      }
      if (control === null) return 'wait'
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
        } else if (control.state === 'watching') {
          // The take waits for a read on the terminal view's own link, made after the press: control is taken
          // only where that read says that nobody holds the input. Another holder ends the start with no take.
          if (reading === null) return 'wait'
          if (reading.surface.input === 'held_here') return 'wait'
          if (reading.surface.input !== 'free') return 'unmade'
          took.current = true
          // The take reads the lease again on the view's link and quotes its epoch, and only where that read
          // shows no holder: a holder that came in since is refused at the host, and the take takes nothing.
          takeControl(armed.attempt)
          return 'wait'
        } else {
          return 'wait'
        }
      } else if (control.state === 'watching') {
        // Control was asked for and is not held: it was refused or it ended, and the view says why where it has a
        // reason. A take that failed on its condition is such a refusal: no launch, and the view's words stand.
        return 'spent'
      }
      if (control.state !== 'controlling' || chips.drawing.kind !== 'row' || !chips.lit) return 'wait'
      // The row's offer must be the one that was pressed: the same agent with the same complete command.
      const offer = chips.drawing.offers.find((each) => each.plugin_id === armed.offer.plugin_id)
      if (offer === undefined || JSON.stringify(offer.command) !== JSON.stringify(armed.offer.command)) return 'unmade'
      if (!chips.start(offer, armed.attempt)) return 'wait'
      latest.current.onLaunched?.()
      return 'launched'
    })()
    if (verdict === 'wait') return
    // The writer owns a submitted launch. Retire only a take abandoned by this offer.
    if (verdict !== 'launched') cancelShortcut({ only: armed.attempt.shortcut })
    if (verdict === 'unmade') sayUnmade()
    if (verdict === 'not_at_prompt' || verdict === 'changed_since_fence') {
      const notice = verdict === 'not_at_prompt' ? 'Terminal busy.' : 'Prompt changed.'
      say(notice, 'danger', undefined, `Start cancelled. ${UNVERIFIED_WORDS[verdict]}`)
    }
    // The offer is spent by what the screen shows now, which only a drawing can say.
    disarm()
  })

  return { armed: armed?.offer.plugin_id ?? null, press, interrupt, foreground }
}
