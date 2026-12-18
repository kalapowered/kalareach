/**
 * What the row of agent controls reads and does for one session on the phone.
 *
 * The surface is read as the desktop's terminal view reads it: on the terminal view's own link, with
 * the same hook, cadence and wake, so a launch is pressed on the link that holds the session's input.
 * A press quotes the prompt of the newest reading and happens once. The row is away while it is in
 * flight, and after it until a read that started after it has landed, since an older read says
 * nothing of where the launch left the prompt.
 */

import type { ShellLaunchResult } from '@kalareach/protocol'
import { useCallback, useEffect, useMemo, useRef, useState } from 'react'

import { useApp } from '../../app/state'
import { useLaunchSurface, type LaunchSurfaceOptions } from '../../app/launch-surface'
import {
  failureCode,
  failureRetry,
  failureWords,
  type LaunchPress,
  type PhoneShortcut,
  type LaunchSurfaceReading
} from '../../host/port'
import { pressRefusal, type LaunchOffer, type LaunchOffers } from '../../model/launch'
import { leavesOutcomeUnknown } from '../../model/receipts'
import { chipsDrawing, chipsPlace, type ChipsDrawing } from './launch-chips'

/** What the row draws while the visit's look is due and has not answered or failed. */
const LOOKING: ChipsDrawing = { kind: 'absent', because: 'look' }

// Both phone rows draw from this sequence. A later press cannot reuse a cancelled number.
let lastShortcut = 0
export function newShortcut(reading: LaunchSurfaceReading | null): PhoneShortcut | null {
  if (reading?.state !== 'served' || !reading.contact || !Number.isSafeInteger(reading.foreground) ||
      document.visibilityState === 'hidden' || lastShortcut >= Number.MAX_SAFE_INTEGER) return null
  return { shortcut: ++lastShortcut, expected_foreground: reading.foreground, expected_contact: reading.contact }
}

/** The terminal view's own link: where the surface is read and a launch is pressed. */
export interface LaunchLink {
  readonly read: () => Promise<LaunchSurfaceReading>
  readonly press: (press: LaunchPress) => Promise<ShellLaunchResult>
}

/** What the row is given by the session screen. */
export interface LaunchChipsInput {
  /** The terminal view's link, or null while no view is open. */
  readonly launch: LaunchLink | null
  readonly claim: typeof newShortcut
  /** The inputs the screen has taken, as the surface's read wants them. */
  readonly inputs: LaunchSurfaceOptions['inputs']
  /** A number that changes each time the terminal view publishes a screen: it wakes the read. */
  readonly stamp: number
  /** Who holds the program's input: taking or giving it back is read at once. */
  readonly controlState: string | null
  /** The number of the newest control request that the view shows, the one the program's input names: null while there is none. */
  readonly controlNumber: number | null
  /** Whether this device holds the right that a launch needs. */
  readonly holdsRight: boolean
  /** Whether this screen lets the person type to the program now. */
  readonly typing: boolean
  /** Whether the terminal view stands: only there the row, and its place before control, are in the foot. */
  readonly terminal: boolean
  /** Whether the host is in contact. */
  readonly connected: boolean
  /**
   * The plugins whose program the host looked for and did not find, as this visit's setup look says, or, until it
   * answers, as the opening's last answer says: the row draws no control for them.
   */
  readonly notFound: readonly string[]
  /** Whether the visit's look is due and has not answered or failed: no control is drawn, so none moves when it does. */
  readonly waiting: boolean
}

/** What the row draws and does. */
export interface LaunchChipsState {
  readonly drawing: ChipsDrawing
  /** The agents of the row's place while the row is not drawn and control alone keeps it away, or null. */
  readonly place: LaunchOffers | null
  /** Whether a control can be pressed: a reading made before an input or a launch is not trusted. */
  readonly lit: boolean
  /** The reading the row was decided from, or null where none stands that a launch has not outdated. */
  readonly reading: LaunchSurfaceReading | null
  /** Whether a launch of this screen is pending: the one flight that the row and the palette share. */
  readonly flying: boolean
  readonly again: () => void
  /** Presses a launch of `offer` at the prompt the row was drawn from, once. Whether a launch began. */
  readonly start: (offer: LaunchOffer, armed?: PhoneShortcut) => boolean
}

/**
 * Reads the launch surface of a session and presses a launch on it. What goes wrong with either is
 * said in a message in passing, since the row it would be said under is not drawn then.
 */
export function useLaunchChips(input: LaunchChipsInput): LaunchChipsState {
  const { launch, claim, inputs, stamp, controlState, controlNumber, holdsRight, typing, terminal, connected, notFound, waiting } =
    input
  const { port, say } = useApp()
  const reads = useLaunchSurface(port, launch?.read ?? null, 0, { wake: stamp, inputs })
  const { reading, number, newest, again, dark, unread } = reads

  // A read that failed leaves no row, and a row that is not there says nothing. Where the person
  // could have started an agent, the reason is said once for each run of failures.
  const unreadSaid = useRef<string | null>(null)
  useEffect(() => {
    if (unread === null) {
      unreadSaid.current = null
      return
    }
    if (!holdsRight || !typing || !connected || unreadSaid.current === unread) return
    unreadSaid.current = unread
    say(unread, 'danger')
  }, [unread, holdsRight, typing, connected, say])

  // Refresh on settlement. A pending take has not changed the holder. Normal reads still follow the prompt.
  useEffect(() => {
    if (controlState !== 'taking') again()
  }, [controlState, again])

  const [inFlight, setInFlight] = useState(false)
  const pressing = useRef(false)
  // The newest read started when the last launch settled: no read numbered no higher says anything
  // of what the launch found.
  const [settledAfter, setSettledAfter] = useState<number | null>(null)
  const readSince = settledAfter === null || number > settledAfter

  // Until the visit's look has answered or failed, neither the row nor its place is drawn: the agents that the look
  // takes out would leave the others to move.
  // Kept between renders: where the look hides an agent the offers left are a new list at each call, and the row measures
  // its controls again whenever the list it is given is a new one.
  const standing = readSince ? reading : null
  const drawn = useMemo<ChipsDrawing>(
    () => (waiting ? LOOKING : chipsDrawing({ reading: standing, holdsRight, typing, inFlight, notFound })),
    [waiting, standing, holdsRight, typing, inFlight, notFound]
  )
  const place = useMemo<LaunchOffers | null>(
    () =>
      drawn.kind === 'row' || waiting
        ? null
        : chipsPlace({ reading: standing, holdsRight, inFlight, terminal, notFound }),
    [drawn, waiting, standing, holdsRight, inFlight, terminal, notFound]
  )

  const lit = connected && !dark && reading?.state === 'served' && Boolean(reading.contact)
  const start = useCallback(
    (offer: LaunchOffer, armed?: PhoneShortcut): boolean => {
      if (pressing.current || launch === null || drawn.kind !== 'row' || controlNumber === null || !lit) return false
      const attempt = armed ?? claim(reading)
      if (!attempt) return false
      pressing.current = true
      setInFlight(true)
      const finish = (): void => {
        pressing.current = false
        setInFlight(false)
        setSettledAfter(newest())
        again()
      }
      launch
        .press({
          ...attempt, expected_take: controlNumber,
          command: offer.command,
          expected_prompt_generation: drawn.promptGeneration,
          expected_buffer_revision: drawn.bufferRevision
        })
        .then(finish, (failure: unknown) => {
          // A launch the host could not confirm is never called refused, whether the host says so
          // by the code or by the retry category of its code.
          const code = failureCode(failure)
          const unknown = leavesOutcomeUnknown({
            code: code ?? 'REQUEST_FAILED',
            retry: failureRetry(failure)
          })
          const words = pressRefusal(code, failureWords(failure), unknown, drawn.shell)
          if (!unknown && (code === 'LEASE_LOST' || code === 'EDITOR_BUSY')) {
            const brief = code === 'EDITOR_BUSY' ? 'Terminal busy. Nothing was typed.' : 'Launch failed. Nothing was typed.'
            say(brief, 'danger', undefined, words)
          } else say(words, 'danger')
          finish()
        })
      return true
    },
    [launch, drawn, newest, again, say, controlNumber, lit, reading, claim]
  )

  return { drawing: drawn, place, lit, reading: standing, flying: inFlight, start, again }
}
