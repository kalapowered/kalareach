/**
 * Hosts and sessions, as a phone lists them.
 *
 * Both are the same shape: a list of rows that lead somewhere. A host that is not in contact says
 * so and says nothing more, because that is all this device knows about it.
 */

import { useEffect, useRef, useState, type ReactNode } from 'react'

import type { EnvironmentListResult, SessionListResult } from '@kalareach/protocol'

import { useApp, useWaitingHolds } from '../../app/state'
import { useChannelMessages } from '../../app/channel-messages'
import { useBook } from '../../app/drafts'
import { useHeldConnection } from '../../app/rights'
import { keptEntry } from '../../model/draft-book'
import { failureCode, failureMessage, watch, type Watch } from '../../host/port'
import { ShownTitle } from '../../components/ShownTitle'
import { TechnicalWord } from '../../components/TechnicalWord'
import { Banner } from '../../components/ui'
import { PairingFlow } from '../../pairing/PairingFlow'
import { accountName } from '../../views/account-name'
import {
  activityLine,
  applicationName,
  directoryName,
  freshnessNote,
  sourceLabel,
  useDescriptions,
  useOnScreen
} from '../../model/describe'
import { ask } from '../model/call'
import { useHeld } from '../model/held'
import { useKeepPlace } from '../model/keep-place'
import { useNotifications } from '../model/push'
import { minimumTarget, type Surface } from '../platform'
import { SharedWithYou, hasShares } from './SharedWithYou'

interface Row {
  readonly id: string
  readonly title: string
  /**
   * The directory's own name, which a row says until the host has described its session. The root has
   * none, and the row says its title.
   */
  readonly directory?: string | null
  readonly where: string
  readonly detail: string
  readonly tone: 'muted' | 'success' | 'warning'
}

/**
 * The connection a list was read under, as one value: whether a host is reached, and which one.
 * Two hosts are two values, so what one listed is never taken for the other's.
 */
function connectionKey(connected: boolean | null | undefined, environmentId: string | null | undefined): string {
  return connected === true ? `host:${environmentId ?? ''}` : String(connected)
}

/** What a list read, and the connection it was read under. */
interface Held {
  readonly at: string
  readonly rows: readonly Row[]
}

/** Why a list could not be read, and the connection it was read under. */
interface Problem {
  readonly at: string
  readonly message: string
  /** Whether the host refused the read outright, which a pairing with no view of a session is. */
  readonly refused: boolean
}

/** The sessions on every host this device can see. */
export function MobileSessions({
  surface,
  onOpen,
  onOpenVoice,
  onOpenDrafts,
  connected,
  environmentId
}: {
  readonly surface: Surface
  readonly onOpen: (sessionId: string, grantId?: string | null) => void
  /** Opens the voice screen. Absent while no host is reached, when there is no one to talk to. */
  readonly onOpenVoice?: () => void
  /** Opens the list of kept drafts, which is shown only while there are some. */
  readonly onOpenDrafts?: () => void
  /** Whether a host is being reached now, or null before anything has said. */
  readonly connected?: boolean | null
  /** The environment the connection belongs to, which says which host is reached. */
  readonly environmentId?: string | null
}): ReactNode {
  const { port } = useApp()
  const channelShelf = useChannelMessages()
  const keptEntryLine = keptEntry(useBook(), channelShelf, useWaitingHolds(channelShelf.holds))
  const shared = useHeld()
  const { rights } = useHeldConnection()
  // A pairing that holds no view of a session is refused the list of sessions outright, which for
  // it is the answer: it has no sessions of its own, and what is shared with it is listed above.
  const lacksView = rights !== null && !rights.includes('session.view')
  const content = useRef<HTMLDivElement | null>(null)
  useKeepPlace(content)
  // What was read is kept with the connection it was read under, and shown only while that is the
  // connection there is: a list one host gave is never shown as another's.
  const [held, setHeld] = useState<Held | null>(null)
  const key = connectionKey(connected, environmentId)
  const rows = held !== null && held.at === key ? held.rows : null
  const [problem, setProblem] = useState<Problem | null>(null)
  const current = problem !== null && problem.at === key ? problem : null
  // The latest read decides, so a refusal that came earlier does not hide a failure that came since,
  // and where the host does not serve what is shared a refusal stays the failure it always was.
  const noneOfItsOwn = current?.refused === true && lacksView && shared.status !== 'unsupported'
  const error = noneOfItsOwn ? null : (current?.message ?? null)
  const target = minimumTarget(surface)
  // The host is asked about the rows a person can see, and the few either side of them.
  const { onScreen, track } = useOnScreen()
  const descriptions = useDescriptions(
    port,
    (rows ?? []).filter((row) => onScreen.has(row.id)).map((row) => row.id),
    rows
  )

  // The list is read under a watch with no listeners, one for each port, so only the newest read's
  // answer or failure is shown, and nothing once the list has gone.
  // What a host listed is not shown once that host is not the one being reached: the list is read
  // again each time the connection comes or goes, and nothing is shown while there is none.
  useEffect(() => {
    if (connected === false) return undefined
    const reads: Watch = watch([], () => {
      const current = reads.read()
      if (current === null) return
      ask(() => port.sessionList({ environment_id: null, include_closed: false }))
        .then((answer) => {
          if (!current()) return
          const sessions = (answer satisfies SessionListResult).sessions ?? []
          setHeld({
            at: key,
            rows: sessions.map((session) => ({
              id: session.session_id,
              title: `Session ${session.display_number}`,
              directory: directoryName(session.cwd),
              where: session.cwd,
              // The application in the foreground comes first, as it does in the desktop's list. A
              // stock shell is labelled wherever the session is listed.
              detail: [
                applicationName(session),
                describeSessionState(session.state, session.attachment_count),
                session.shell_mode === 'native_compat' ? 'Stock shell' : null
              ]
                .filter((part) => part !== null)
                .join(' · '),
              tone: session.state === 'live' ? 'success' : session.state === 'closed' ? 'muted' : 'warning'
            }))
          })
          setProblem(null)
        })
        .catch((failure: unknown) => {
          if (!current()) return
          setProblem({
            at: key,
            message: failureMessage(failure),
            refused: failureCode(failure) === 'PERMISSION_DENIED'
          })
        })
    })
    return reads.stop
  }, [port, connected, key])

  const sharedHere = hasShares(shared)

  return (
    <div ref={content}>
      {onOpenVoice === undefined ? null : (
        <button
          type="button"
          className="m-row"
          data-testid="voice-entry"
          style={{ minBlockSize: target }}
          onClick={onOpenVoice}
        >
          {/* One line, and nothing under it: at the largest text size the sessions below it must
              still come within reach of the screen, and the voice screen says what a call is. */}
          <span className="m-row-title">Talk to your host</span>
        </button>
      )}
      {onOpenDrafts === undefined || keptEntryLine === null ? null : (
        <button
          type="button"
          className="m-row"
          data-testid="kept-drafts-entry"
          style={{ minBlockSize: target }}
          onClick={onOpenDrafts}
        >
          <span className="m-row-title">{keptEntryLine.title}</span>
        </button>
      )}
      {error ? (
        <Banner tone="warning" title="The sessions could not be read" detail={error} />
      ) : null}
      <SharedWithYou view={shared} surface={surface} onOpen={onOpen} />
      {noneOfItsOwn && !sharedHere ? (
        <p className="m-empty">
          {shared.status === 'ready'
            ? 'Nothing is shared with this phone.'
            : shared.stale
              ? 'What is shared with this phone could not be read just now.'
              : 'Reading what is shared with this phone…'}
        </p>
      ) : null}
      {rows && rows.length === 0 ? <p className="m-empty">No sessions on this host.</p> : null}
      {rows && rows.length > 0 && sharedHere ? (
        <h2 className="sw-heading" id="own-sessions-heading">
          On this host
        </h2>
      ) : null}
      {rows && rows.length > 0 ? (
        <ul className="m-list" aria-labelledby={sharedHere ? 'own-sessions-heading' : undefined}>
          {rows.map((row) => {
            const described = descriptions.get(row.id)
            const label = sourceLabel(described)
            const activity = activityLine(described)
            const overtaken = freshnessNote(described)
            return (
              <li key={row.id}>
                <button
                  type="button"
                  className="m-row"
                  data-tone={row.tone}
                  data-session={row.id}
                  ref={track}
                  style={{ minBlockSize: target }}
                  onClick={() => {
                    onOpen(row.id)
                  }}
                >
                  <span className="m-row-title">{row.title}</span>
                  <span className="m-row-description" data-testid="description-title">
                    <ShownTitle directoryName={row.directory ?? row.title} described={described} />
                    {label ? (
                      <span className="m-row-label" data-testid="description-source">
                        {' '}
                        {label}
                      </span>
                    ) : null}
                  </span>
                  {activity ? (
                    <span className="m-row-activity" data-testid="description-activity">
                      {activity}
                      {overtaken ? (
                        <span className="m-row-note" data-testid="description-freshness">
                          {' '}
                          {overtaken}
                        </span>
                      ) : null}
                    </span>
                  ) : null}
                  <span className="m-row-where">
                    <TechnicalWord text={row.where} />
                  </span>
                  <span className="m-row-detail">{row.detail}</span>
                </button>
              </li>
            )
          })}
        </ul>
      ) : null}
      {!rows && !error && !noneOfItsOwn && connected === false ? (
        <p className="m-empty">No host is being reached.</p>
      ) : null}
      {!rows && !error && !noneOfItsOwn && connected !== false ? (
        <p className="m-empty">Reading the sessions…</p>
      ) : null}
    </div>
  )
}

/**
 * The hosts this device is paired with, and the way to pair another.
 *
 * A phone has no host of its own: it pairs with one, and its commands go to the one it uses. The
 * list under the pairing entry is what that host reports of its environments, read again whenever
 * the connection comes or goes.
 */
export function MobileHosts({
  surface,
  connected,
  environmentId
}: {
  readonly surface: Surface
  /** Whether a host is being reached now, or null before anything has said. */
  readonly connected?: boolean | null
  /** The environment the connection belongs to, which says which host is reached. */
  readonly environmentId?: string | null
}): ReactNode {
  const { port } = useApp()
  const notifications = useNotifications()
  // What was read is kept with the connection it was read under, and shown only while that is the
  // connection there is: a list one host gave is never shown as another's.
  const [held, setHeld] = useState<Held | null>(null)
  const key = connectionKey(connected, environmentId)
  const rows = held !== null && held.at === key ? held.rows : null
  const [problem, setProblem] = useState<Problem | null>(null)
  const error = problem !== null && problem.at === key ? problem.message : null
  const target = minimumTarget(surface)

  // Read as the session list is: only the newest read shows, and nothing once the list has gone.
  useEffect(() => {
    if (connected === false) return undefined
    const reads: Watch = watch([], () => {
      const current = reads.read()
      if (current === null) return
      ask(() => port.environmentList())
        .then((answer: EnvironmentListResult) => {
          if (!current()) return
          setHeld({
            at: key,
            rows: answer.environments.map((environment) => ({
              id: environment.environment_id,
              title: environment.label,
              where: `${environment.os} · ${environment.arch} · ${accountName(environment)}`,
              // What this device knows is how many sessions the host reported. It knows nothing
              // about a host it has not heard from, and says nothing about one.
              detail: `${environment.live_sessions} live ${environment.live_sessions === '1' ? 'session' : 'sessions'}`,
              tone: 'success' as const
            }))
          })
          setProblem(null)
        })
        .catch((failure: unknown) => {
          if (!current()) return
          setProblem({ at: key, message: failureMessage(failure), refused: false })
        })
    })
    return reads.stop
  }, [port, connected, key])

  return (
    <>
      <PairingFlow
        device="phone"
        focusTheField={false}
        showBuiltInService={false}
        chooseHost={async (reference) => {
          await port.hostsUse(reference)
        }}
        forgetHost={async (reference) => {
          await port.hostsForget(reference)
        }}
        notifications={notifications}
      />
      {error ? <Banner tone="warning" title="The computers could not be read" detail={error} /> : null}
      {rows ? (
        <ul className="m-list">
          {rows.map((row) => (
            <li key={row.id}>
              <div className="m-row" data-tone={row.tone} style={{ minBlockSize: target }}>
                <span className="m-row-title">{row.title}</span>
                <span className="m-row-where">{row.where}</span>
                <span className="m-row-detail">{row.detail}</span>
              </div>
            </li>
          ))}
        </ul>
      ) : null}
      {!rows && !error && connected === false ? (
        <p className="m-empty">No computer is being reached.</p>
      ) : null}
      {!rows && !error && connected !== false ? (
        <p className="m-empty">Reading the computers…</p>
      ) : null}
    </>
  )
}

/** What a session's state and attachment count say, in words. */
function describeSessionState(state: string, attachments: string): string {
  const joined = `${attachments} ${attachments === '1' ? 'view' : 'views'} attached`
  switch (state) {
    case 'live':
      return `Live · ${joined}`
    case 'creating':
      return 'Starting'
    case 'closing':
      return 'Closing'
    case 'closed':
      return 'Closed'
    default:
      return state
  }
}
