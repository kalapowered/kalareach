/**
 * The sessions place: one row for each session, grouped by computer when more than one is paired.
 *
 * A row says the session's title, one status, its number and its folder, and under them the
 * application, the views attached and the description's line, so that every fact the list has
 * always given stays on the row. The computer in use is listed in full. Another computer gives this
 * phone its sessions by number only, so its rows say that number and nothing more, and a computer
 * that is out of contact says Offline and shows them muted: out of contact is a state of the
 * connection, and nothing here says that a session stopped.
 */

import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from 'react'

import type { SessionListResult } from '@kalareach/protocol'

import { useApp, useWaitingHolds } from '../../app/state'
import { useChannelMessages } from '../../app/channel-messages'
import { useBook } from '../../app/drafts'
import { useHeldConnection } from '../../app/rights'
import { keptEntry } from '../../model/draft-book'
import { failureCode, failureMessage, watch, type HostContact, type Watch } from '../../host/port'
import { ShownTitle } from '../../components/ShownTitle'
import { TechnicalWord } from '../../components/TechnicalWord'
import { Banner } from '../../components/ui'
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
import { useOtherHosts } from '../model/hosts-inbox'
import { useKeepPlace } from '../model/keep-place'
import { PHONE_SHOWS } from '../hidden-features'
import { minimumTarget, type Surface } from '../platform'
import { SharedWithYou, hasShares } from '../views/SharedWithYou'
import { useNow } from './data'
import { computerState, offlineWords, sessionStatus, viewsAttached, type Status } from './model'
import { SessionGlyph, StatusPill } from './parts'

/** One session of the computer in use, as its row says it. */
interface Row {
  readonly id: string
  readonly number: string
  /** The directory's own name, which a row says until the host has described its session. */
  readonly directory: string | null
  readonly cwd: string
  readonly status: Status
  /** The application, the views attached and the stock shell label, as far as each is known. */
  readonly meta: string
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

/** A paired computer other than the one in use, with the sessions this phone knows of by number. */
interface Other {
  readonly reference: string
  readonly name: string
  readonly contact: HostContact | undefined
  readonly sessions: readonly { readonly id: string; readonly number: string }[]
}

function rowOf(session: SessionListResult['sessions'][number]): Row {
  return {
    id: session.session_id,
    number: session.display_number,
    directory: directoryName(session.cwd),
    cwd: session.cwd,
    status: sessionStatus(session),
    // The application in the foreground comes first, as it does in the desktop's list. A stock
    // shell is labelled wherever the session is listed.
    meta: [
      applicationName(session),
      session.state === 'live' ? viewsAttached(session.attachment_count) : null,
      session.shell_mode === 'native_compat' ? 'Stock shell' : null
    ]
      .filter((part) => part !== null)
      .join(' · ')
  }
}

/** The sessions on every computer this device can see. */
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
  const { port, say } = useApp()
  const channelShelf = useChannelMessages()
  const keptEntryLine = keptEntry(useBook(), channelShelf, useWaitingHolds(channelShelf.holds))
  const shared = useHeld()
  const { rights } = useHeldConnection()
  const others = useOtherHosts()
  const { again } = others
  const now = useNow()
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
          setHeld({ at: key, rows: sessions.map(rowOf) })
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

  // The other computers, each with the contact the connection holds of it and the session numbers
  // its inbox gave. A computer that nothing has been heard of has no group.
  const elsewhere = useMemo<readonly Other[]>(() => {
    const found = new Map<string, Other>()
    for (const each of others.contacts) {
      found.set(each.reference, {
        reference: each.reference,
        name: each.name,
        contact: each.contact,
        sessions: []
      })
    }
    for (const visit of others.hosts ?? []) {
      const before = found.get(visit.reference)
      found.set(visit.reference, {
        reference: visit.reference,
        name: visit.name,
        contact: before?.contact,
        sessions: visit.sessions
          .map((each) => ({ id: each.session_id, number: each.display_number }))
          .sort((left, right) => Number(left.number) - Number(right.number))
      })
    }
    return [...found.values()]
  }, [others.contacts, others.hosts])

  // A session of another computer is opened where that computer's worker is, so the computer is
  // taken into use first, as the inbox does. One that cannot be taken says why, and nothing opens.
  const openOther = useCallback(
    (reference: string, sessionId: string) => {
      void (async () => {
        try {
          await port.hostsUse(reference)
        } catch (failure: unknown) {
          say(failureMessage(failure), 'danger')
          return
        }
        again()
        onOpen(sessionId)
      })()
    },
    [port, say, again, onOpen]
  )

  const sharedHere = hasShares(shared)
  const several = elsewhere.length > 0
  const inUseName = others.latest?.host?.kind === 'paired' ? others.latest.host.name : null
  const inUseState = computerState({
    inUse: true,
    connected,
    inContact: null,
    contact: others.latest?.contact,
    nowMs: now
  })
  const inUseOffline = inUseState?.kind === 'offline'
  const hasRows = rows !== null && rows.length > 0
  const heading = several ? (inUseName ?? 'This computer') : sharedHere && hasRows ? 'On this computer' : null

  return (
    <div ref={content} className="pl-place">
      {PHONE_SHOWS.voice && onOpenVoice !== undefined ? (
        <button
          type="button"
          className="pl-link"
          data-testid="voice-entry"
          style={{ minBlockSize: target }}
          onClick={onOpenVoice}
        >
          Talk to your host
        </button>
      ) : null}
      {error ? <Banner tone="warning" title="The sessions could not be read" detail={error} /> : null}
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

      {heading !== null && (hasRows || several) ? (
        <h2 className="pl-heading" id="own-sessions-heading" data-testid="computer-heading">
          <span className="pl-heading-name">{heading}</span>
          {several && inUseOffline && inUseState !== null ? <StatusPill status={inUseState} /> : null}
        </h2>
      ) : null}
      {rows && rows.length === 0 ? <p className="m-empty">No sessions on this computer.</p> : null}
      {hasRows ? (
        <ul className="pl-list" aria-labelledby={heading === null ? undefined : 'own-sessions-heading'}>
          {rows.map((row) => {
            const described = descriptions.get(row.id)
            const label = sourceLabel(described)
            const activity = activityLine(described)
            const overtaken = freshnessNote(described)
            return (
              <li key={row.id}>
                <button
                  type="button"
                  className="m-row pl-row"
                  data-session={row.id}
                  data-status={row.status.kind}
                  ref={track}
                  style={{ minBlockSize: target }}
                  onClick={() => {
                    onOpen(row.id)
                  }}
                >
                  <span className="pl-tile" aria-hidden="true">
                    <SessionGlyph />
                  </span>
                  <span className="pl-body">
                    <span className="pl-line">
                      <span className="pl-title" data-testid="description-title">
                        <ShownTitle directoryName={row.directory ?? `Session ${row.number}`} described={described} />
                        {label ? (
                          <span className="pl-label" data-testid="description-source">
                            {' '}
                            {label}
                          </span>
                        ) : null}
                      </span>
                      <StatusPill status={row.status} />
                    </span>
                    <span className="pl-second" data-testid="session-second-line">
                      <span data-testid="session-number">{`Session ${row.number}`}</span> ·{' '}
                      <TechnicalWord text={row.cwd} />
                    </span>
                    {activity ? (
                      <span className="pl-activity" data-testid="description-activity">
                        {activity}
                        {overtaken ? (
                          <span className="pl-note" data-testid="description-freshness">
                            {' '}
                            {overtaken}
                          </span>
                        ) : null}
                      </span>
                    ) : null}
                    {row.meta ? <span className="pl-meta">{row.meta}</span> : null}
                  </span>
                </button>
              </li>
            )
          })}
        </ul>
      ) : null}
      {!rows && !error && !noneOfItsOwn && connected === false && !several ? (
        <div className="pl-offline" data-status="offline" data-testid="sessions-offline">
          <p className="pl-offline-title">{inUseName ?? 'Your computer'}</p>
          <StatusPill status={inUseState ?? { kind: 'offline', words: 'Offline' }} />
        </div>
      ) : null}
      {!rows && !error && !noneOfItsOwn && connected !== false ? (
        <p className="m-empty">Reading the sessions…</p>
      ) : null}

      {elsewhere.map((other) => {
        const offline = other.contact?.state === 'out_of_contact'
        const status: Status | null = offline ? { kind: 'offline', words: offlineWords(other.contact, now) } : null
        return (
          <section key={other.reference} className="pl-group" data-computer={other.reference}>
            <h2 className="pl-heading" id={`sessions-of-${other.reference}`}>
              <span className="pl-heading-name">{other.name}</span>
              {status === null ? null : <StatusPill status={status} />}
            </h2>
            {other.sessions.length > 0 ? (
              <ul className="pl-list" aria-labelledby={`sessions-of-${other.reference}`}>
                {other.sessions.map((session) => (
                  <li key={session.id}>
                    <button
                      type="button"
                      className="m-row pl-row"
                      data-status={offline ? 'offline' : 'unknown'}
                      data-other-session={session.id}
                      style={{ minBlockSize: target }}
                      onClick={() => {
                        openOther(other.reference, session.id)
                      }}
                    >
                      <span className="pl-tile" aria-hidden="true">
                        <SessionGlyph />
                      </span>
                      <span className="pl-body">
                        <span className="pl-line">
                          <span className="pl-title">Session {session.number}</span>
                          {offline ? <StatusPill status={{ kind: 'offline', words: 'Offline' }} /> : null}
                        </span>
                      </span>
                    </button>
                  </li>
                ))}
              </ul>
            ) : null}
          </section>
        )
      })}

      {onOpenDrafts === undefined || keptEntryLine === null ? null : (
        <button
          type="button"
          className="pl-link"
          data-testid="kept-drafts-entry"
          style={{ minBlockSize: target }}
          onClick={onOpenDrafts}
        >
          {keptEntryLine.title}
        </button>
      )}
    </div>
  )
}
