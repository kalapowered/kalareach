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
import { useCallback, useEffect, useRef, useState } from 'react'

import { useApp } from '../../app/state'
import { useLaunchSurface, type LaunchSurfaceOptions } from '../../app/launch-surface'
import {
  failureCode,
  failureRetry,
  failureWords,
  type LaunchPress,
  type LaunchSurfaceReading
} from '../../host/port'
import { pressRefusal, type LaunchOffer } from '../../model/launch'
import { leavesOutcomeUnknown } from '../../model/receipts'
import { chipsDrawing, type ChipsDrawing } from './launch-chips'

/** The terminal view's own link: where the surface is read and a launch is pressed. */
export interface LaunchLink {
  readonly read: () => Promise<LaunchSurfaceReading>
  readonly press: (press: LaunchPress) => Promise<ShellLaunchResult>
}

/** What the row is given by the session screen. */
export interface LaunchChipsInput {
  /** The terminal view's link, or null while no view is open. */
  readonly launch: LaunchLink | null
  /** The inputs the screen has taken, as the surface's read wants them. */
  readonly inputs: LaunchSurfaceOptions['inputs']
  /** A number that changes each time the terminal view publishes a screen: it wakes the read. */
  readonly stamp: number
  /** Who holds the program's input: taking or giving it back is read at once. */
  readonly controlState: string | null
  /** Whether this device holds the right that a launch needs. */
  readonly holdsRight: boolean
  /** Whether this screen lets the person type to the program now. */
  readonly typing: boolean
  /** Whether the host is in contact. */
  readonly connected: boolean
}

/** What the row draws and does. */
export interface LaunchChipsState {
  readonly drawing: ChipsDrawing
  /** Whether a control can be pressed: a reading made before an input or a launch is not trusted. */
  readonly lit: boolean
  /** The host's reason for the launch it refused, in one line, or null. */
  readonly refusal: string | null
  /** Presses a launch of `offer` at the prompt the row was drawn from, once. */
  readonly start: (offer: LaunchOffer) => void
}

/** Reads the launch surface of a session and presses a launch on it. */
export function useLaunchChips(input: LaunchChipsInput): LaunchChipsState {
  const { launch, inputs, stamp, controlState, holdsRight, typing, connected } = input
  const { port } = useApp()
  const reads = useLaunchSurface(port, launch?.read ?? null, 0, { wake: stamp, inputs })
  const { reading, number, newest, again, dark } = reads

  // Taking control or giving it back changes who holds the input, which the surface says: it is read
  // again at once rather than a cadence later.
  useEffect(() => {
    again()
  }, [controlState, again])

  const [inFlight, setInFlight] = useState(false)
  const pressing = useRef(false)
  // The newest read started when the last launch settled: no read numbered no higher says anything
  // of what the launch found.
  const [settledAfter, setSettledAfter] = useState<number | null>(null)
  const readSince = settledAfter === null || number > settledAfter
  const [refusal, setRefusal] = useState<string | null>(null)

  // The line goes with the row, and not while the row is away for a launch or for the read after it.
  const standing = chipsDrawing({ reading, holdsRight, typing, inFlight: false }).kind === 'row'
  if (!standing && refusal !== null) setRefusal(null)

  const drawn = chipsDrawing({
    reading: readSince ? reading : null,
    holdsRight,
    typing,
    inFlight
  })

  const start = useCallback(
    (offer: LaunchOffer): void => {
      if (pressing.current || launch === null || drawn.kind !== 'row') return
      pressing.current = true
      setInFlight(true)
      setRefusal(null)
      const finish = (): void => {
        pressing.current = false
        setInFlight(false)
        setSettledAfter(newest())
        again()
      }
      launch
        .press({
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
          setRefusal(pressRefusal(code, failureWords(failure), unknown, drawn.shell))
          finish()
        })
    },
    [launch, drawn, newest, again]
  )

  return { drawing: drawn, lit: connected && !dark, refusal, start }
}
