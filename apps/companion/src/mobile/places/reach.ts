/**
 * Reading a place's list again while it shows, and how old what it says may be.
 *
 * A list is read as soon as its place shows, again every few seconds while the place stays on
 * screen, and at once when the application comes to the front (the phone's own helper for a read on
 * a cadence does the last two). Each read is kept with the connection it was read under, and the
 * answer of a read made for an earlier computer is dropped. A state that an agent is working or
 * waits is a claim about now, so it is drawn only from a read that is still young. A read is as old
 * as its request: an answer describes the host as it was when it was asked, however long it took.
 *
 * A failure is kept with more than the connection's key: it belongs to the one connection that gave
 * it. A connection that replaces it, even to the same computer, drops the failure at once, and a
 * failure that arrives late from the replaced one is never shown. The rows that were read stay.
 */

import { useCallback, useEffect, useState } from 'react'

import { readOnCadence } from '../../app/cadence'
import { useApp } from '../../app/state'
import {
  failureCode,
  failureMessage,
  failureVersionFit,
  type ConnectionState,
  type VersionFit
} from '../../host/port'
import { ATTENTION_READ_CADENCE_MS } from '../../model/attention'
import { ask } from '../model/call'

/** A state is drawn only from a read at most this old, in milliseconds. */
export const FRESH_FOR_MS = 15_000

/**
 * The connection a list is read under, as one value: whether a host is reached, which computer it
 * is, and which environment. Two computers are two values, so what one listed is never taken for
 * what the other listed, not even for the moment between the pairing's change and the connection's.
 */
export function connectionKey(
  connected: boolean | null | undefined,
  environmentId: string | null | undefined,
  reference: string | null
): string {
  return connected === true ? `host:${reference ?? ''}:${environmentId ?? ''}` : String(connected)
}

/**
 * Which connection a state is of, as one value: the number of the installed connection and how many
 * times the host's withdrawal has been answered with a replacement. A new connection and a
 * replacement each move it, even where they are to the same computer. It is null before the page has
 * heard a state.
 */
export function connectionIdentity(state: Pick<ConnectionState, 'link' | 'replaced'> | null): string | null {
  return state === null ? null : `${String(state.link)}:${String(state.replaced)}`
}

/** The parts of a connection, as a surface that is bound to one holds them. */
export interface Connection {
  readonly connected: boolean | null | undefined
  readonly environmentId: string | null
  /** Which computer is in use, or null before the pairing has said. */
  readonly reference: string | null
}

/**
 * Whether `now` is still the connection that `opened` was taken under: the same host reached, in the
 * same environment, and the same computer. A computer that was not named when `opened` was taken and
 * is named now is no other computer: the connection did not change, the pairing only said which it is.
 */
export function sameConnection(opened: Connection, now: Connection): boolean {
  return (
    opened.connected === true &&
    now.connected === true &&
    opened.environmentId === now.environmentId &&
    (opened.reference === null || opened.reference === now.reference)
  )
}

/** The newest read of a list under the connection there is. */
export interface Read<T> {
  /** What the newest answer listed, or null before one has come for this connection. */
  readonly value: T | null
  /** When the request of that answer was made, by this device's clock. */
  readonly readAt: number | null
  /** Why the newest read failed, where it did. */
  readonly failure: {
    readonly message: string
    readonly refused: boolean
    /** Where the computer's version explains the failure, which side is behind. */
    readonly versionFit: VersionFit | null
  } | null
  /** Reads the list now, as the cadence would next, and goes on reading from here. */
  readonly reload: () => void
  /** The last answer predates an explicit reload. */
  readonly beforeReload: boolean
}

interface Held<T> {
  readonly turn: number
  readonly at: string
  readonly value: T
  readonly readAt: number
}

interface Problem {
  readonly at: string
  /** The connection the read was asked under, or null where the page had heard none yet. */
  readonly under: string | null
  readonly message: string
  readonly refused: boolean
  readonly versionFit: VersionFit | null
}

/**
 * Reads `read` while `enabled`, again each cadence and when the page is shown, and keeps the newest
 * answer under `key`, which names the connection the read is made on. A new key starts afresh: what
 * an earlier key read is not shown, and its late answer changes nothing. A failure is also kept under
 * the `identity` that the feed gave when the read was asked, which says which connection gave it
 * (`connectionIdentity`): it is shown only while that connection stands, the same turn the connection
 * is replaced no longer shows it.
 */
export function useRead<T>(
  key: string,
  identity: string | null,
  enabled: boolean,
  read: () => Promise<T>
): Read<T> {
  const { port } = useApp()
  const [held, setHeld] = useState<Held<T> | null>(null)
  const [problem, setProblem] = useState<Problem | null>(null)
  // Each press of `reload` starts the cadence over, which reads at once; what is held stays shown.
  const [turn, setTurn] = useState(0)
  const reload = useCallback(() => {
    setTurn((count) => count + 1)
  }, [])

  useEffect(() => {
    if (!enabled) return undefined
    let live = true
    const cadence = readOnCadence(() => {
      const askedAt = Date.now()
      // The connection is the feed's latest state at this moment, which may be newer than the state
      // the page has drawn.
      const askedUnder = connectionIdentity(port.connectionLatest())
      return ask(read).then(
        (answer) => {
          if (!live) return
          setHeld({ at: key, value: answer, readAt: askedAt, turn })
          setProblem(null)
        },
        (failure: unknown) => {
          if (!live) return
          setProblem({
            at: key,
            under: askedUnder,
            message: failureMessage(failure),
            refused: failureCode(failure) === 'PERMISSION_DENIED',
            versionFit: failureVersionFit(failure)
          })
        }
      )
    }, ATTENTION_READ_CADENCE_MS)
    cadence.now()
    return () => {
      live = false
      cadence.stop()
    }
  }, [key, enabled, read, turn, port])

  const current = held !== null && held.at === key ? held : null
  // A failure is shown only while the connection that gave it stands.
  const failure = problem !== null && problem.at === key && problem.under === identity ? problem : null
  return {
    value: current?.value ?? null,
    readAt: current?.readAt ?? null,
    failure:
      failure === null
        ? null
        : { message: failure.message, refused: failure.refused, versionFit: failure.versionFit },
    reload,
    beforeReload: current !== null && current.turn !== turn
  }
}

/**
 * Whether a read requested at `readAt` may still be taken for how things are: true until it is
 * `FRESH_FOR_MS` old, and false from then on, with no read of a later time needed to say so. The
 * age is counted at each render; the timer only makes the render that comes when the read ages out.
 */
export function useFresh(readAt: number | null): boolean {
  const [, setTurn] = useState(0)
  useEffect(() => {
    if (readAt === null) return undefined
    const left = readAt + FRESH_FOR_MS - Date.now()
    const timer = setTimeout(
      () => {
        setTurn((turn) => turn + 1)
      },
      Math.max(left, 0) + 1
    )
    return () => {
      clearTimeout(timer)
    }
  }, [readAt])
  // eslint-disable-next-line react-hooks/purity -- a read's age is the present time's, and the timer renders again
  return readAt !== null && Date.now() - readAt <= FRESH_FOR_MS
}
