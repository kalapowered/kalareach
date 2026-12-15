/**
 * The sessions place: one row for each session, grouped by computer when more than one is paired.
 *
 * A row says the session's title, one status, its number and its folder, and under them the
 * application, the views attached and the description's line, so that every fact the list has
 * always given stays on the row. The computer in use is listed in full, from a list that is read
 * again while the place shows; a status says what an agent does now, so it is drawn only from a read
 * that is still young, and an older list says when it was read instead. Another computer gives this
 * phone its sessions by number only, so its rows say that number and nothing more, and a computer
 * that is out of contact says Offline and shows them muted: out of contact is a state of the
 * connection, and nothing here says that a session stopped. The groups come from the list of paired
 * computers, so they stand where they are before any computer has answered.
 */

import { useCallback, useMemo, useRef, useState, type ReactNode, type RefObject } from 'react'

import type { SessionListResult } from '@kalareach/protocol'

import { useApp, useWaitingHolds } from '../../app/state'
import { useChannelMessages } from '../../app/channel-messages'
import { useBook } from '../../app/drafts'
import { useHeldConnection } from '../../app/rights'
import { keptEntry } from '../../model/draft-book'
import { failureMessage, keyOfState, sameKey, type HostContact, type HostRow, type VersionFit } from '../../host/port'
import { ShownTitle } from '../../components/ShownTitle'
import { TechnicalWord } from '../../components/TechnicalWord'
import { Banner, Button } from '../../components/ui'
import {
  type Described,
  activityLine,
  applicationName,
  directoryName,
  freshnessNote,
  shownTitle,
  sourceLabel,
  useDescriptions,
  useOnScreen,
  type Described
} from '../../model/describe'
import type { SessionVisit } from '../model/back'
import { useHeld } from '../model/held'
import { useOtherHosts } from '../model/hosts-inbox'
import { useKeepPlace } from '../model/keep-place'
import { THIS_COMPUTER } from '../needs-you/locks'
import { PHONE_SHOWS } from '../hidden-features'
import { minimumTarget, type Surface } from '../platform'
import { SharedWithYou, hasShares } from '../views/SharedWithYou'
import { useNow, usePairedComputers } from './data'
import {
  computerState,
  listReadWords,
  markNote,
  refusalLine,
  sessionStatus,
  stillReaching,
  unreadWords,
  viewsAttached,
  type Status
} from './model'
import { NewSessionControl, NewSessionSheet, startFolders, type OpenStarted, type StartList } from './new-session'
import { SessionGlyph, StatusPill } from './parts'
import { FRESH_FOR_MS, connectionIdentity, useFresh, useRead } from './reach'

/** How often the words that count time ("read 40 seconds ago", "offline for 3 minutes") move on. */
const CLOCK_MS = 5_000

/** The paired computers before they are read, and when they cannot be. */
const NO_COMPUTERS: readonly HostRow[] = []

/** One session of the computer in use, as its row says it. */
interface Row {
  readonly id: string
  readonly environmentId: string
  readonly number: string
  /** The directory's own name, which a row says until the host has described its session. */
  readonly directory: string | null
  readonly cwd: string
  /** When the host made the session, which says which folder was started in last. */
  readonly createdAtMs: number
  /** The application in front in the session, or null for a shell. */
  readonly application: string | null
  readonly status: Status
  /** The views attached and the stock shell label, where known. */
  readonly meta: string
}

/** A paired computer other than the one in use, with the sessions this phone knows of by number. */
interface Other {
  readonly reference: string
  readonly name: string
  /** The pairing list's row of it, where the list holds one. */
  readonly row: HostRow | null
  readonly contact: HostContact | undefined
  readonly sessions: readonly { readonly id: string; readonly number: string }[]
  readonly emptyAt: number | null
}

function EmptySessionList({ readAt }: { readonly readAt: number }): ReactNode {
  const fresh = useFresh(readAt)
  return fresh ? <p className="pl-read-note">No sessions yet.</p> : null
}

/**
 * The one line for a computer whose failure the two releases explain, or whose answer could not be
 * read: one component for every form, so a reader hears the line with no act as it hears the others.
 * The title says all there is where no act is known. The line has no motion of its own: it arrives
 * with the state that it describes, and the rows under it move down by its height.
 */
function ComputerLine({
  words,
  fit,
  silent = false
}: {
  readonly words: { readonly title: string; readonly detail: string | null }
  /** Which release is behind, or null where the two do not explain the answer that was not read. */
  readonly fit: VersionFit | null
  /** Where the top bar's own region says the same title, so that it is said once. */
  readonly silent?: boolean
}): ReactNode {
  return (
    <div className="pl-fit" data-testid={fit === null ? 'host-unread-words' : 'version-fit-line'}>
      <Banner
        tone="warning"
        title={words.title}
        silent={silent}
        {...(words.detail === null ? {} : { detail: words.detail })}
      />
    </div>
  )
}

function rowOf(session: SessionListResult['sessions'][number]): Row {
  return {
    id: session.session_id,
    environmentId: session.environment_id,
    number: session.display_number,
    directory: directoryName(session.cwd),
    cwd: session.cwd,
    createdAtMs: Number(session.created_at_ms),
    application: applicationName(session),
    status: sessionStatus(session),
    meta: [
      session.state === 'live' ? viewsAttached(session.attachment_count) : null,
      session.shell_mode === 'native_compat' ? 'Stock shell' : null
    ]
      .filter((part) => part !== null)
      .join(' · ')
  }
}

/**
 * What an empty list says: that there are none, and how to start one. Where this phone may start a
 * session (`onStart`) the way is its own button; where it may not, the one way is a terminal on the
 * computer.
 */
function NoSessions({
  surface,
  onStart
}: {
  readonly surface: Surface
  readonly onStart: ((opener: HTMLElement) => void) | null
}): ReactNode {
  if (onStart === null) {
    return (
      <div className="m-empty">
        <p>No sessions yet.</p>
        <p>
          Type <code>kr</code> in a terminal on your computer.
        </p>
      </div>
    )
  }
  return (
    <div className="m-empty">
      <p>No sessions yet.</p>
      <div className="pl-empty-start">
        <Button
          tone="primary"
          size="large"
          style={{ minBlockSize: minimumTarget(surface) }}
          onClick={(event) => {
            onStart(event.currentTarget)
          }}
        >
          New session
        </Button>
      </div>
    </div>
  )
}

/** A change of computer retires these rows, their descriptions and pending reads together. */
function DescribedRows({ rows, listed, labelledBy, children }: {
  readonly rows: readonly Row[]
  /** Wait for the current connection to list a session before asking it for a description. */
  readonly listed: boolean
  readonly labelledBy: string | undefined
  readonly children: (row: Row, track: ReturnType<typeof useOnScreen>['track'], described: Described | undefined) => ReactNode
}): ReactNode {
  const { port } = useApp()
  const { onScreen, track } = useOnScreen()
  const descriptions = useDescriptions(
    port,
    listed ? rows.filter(row => onScreen.has(row.id)).map(row => row.id) : [],
    rows
  )
  return (
    <ul className="pl-list" aria-labelledby={labelledBy}>
      {rows.map(row => {
        const answer = descriptions.get(row.id)
        return children(row, track, answer?.session_id === row.id ? answer : undefined)
      })}
    </ul>
  )
}

/** The sessions on every computer this device can see. */
export function MobileSessions({
  currentList,
  surface,
  onOpen,
  onOpenStarted,
  onOpenVoice,
  onOpenDrafts,
  onOpenComputers,
  connected,
  environmentId
}: {
  readonly surface: Surface
  readonly currentList: RefObject<StartList | null>
  readonly onOpen: (visit: SessionVisit) => void
  /** Opens the screen of a session that this phone has just started. */
  readonly onOpenStarted: OpenStarted
  /** Opens the voice screen. Absent while no host is reached, when there is no one to talk to. */
  readonly onOpenVoice?: () => void
  /** Opens the list of kept drafts, which is shown only while there are some. */
  readonly onOpenDrafts?: () => void
  /** Opens the computers place, where a computer is chosen to be in use. */
  readonly onOpenComputers: () => void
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
  const { hosts: computers, choice } = usePairedComputers()
  const paired = computers === null || computers === 'unavailable' ? NO_COMPUTERS : computers
  const now = useNow(CLOCK_MS)
  // A pairing that holds no view of a session is refused the list of sessions outright, which for
  // it is the answer: it has no sessions of its own, and what is shared with it is listed above.
  const lacksView = rights !== null && !rights.includes('session.view')
  const content = useRef<HTMLDivElement | null>(null)
  useKeepPlace(content)

  // The computer the connection is to is the computer in use, and its list is that computer's: the
  // list is kept with the connection it was read under, read again while the place shows, and what
  // an earlier computer listed is never shown for this one.
  const latest = others.latest
  const inUseHost = latest?.host?.kind === 'paired' ? latest.host : null
  const noComputer = latest !== null && latest.host === null
  // The title says that none is in use, which needs a read of the choice that told it, a list that was
  // read, and no row in that list in use: the connection's host alone does not show it.
  const saysNoneInUse =
    noComputer &&
    choice === 'known' &&
    computers !== null &&
    computers !== 'unavailable' &&
    !computers.some((each) => each.in_use)
  // The first local report supplies the rights for the list already on screen. Keep that list
  // and its controls in place. A paired host or a new link or epoch needs its own read.
  const current = latest === null ? null : keyOfState(latest)
  const [first, setFirst] = useState(current)
  if (first === null && current !== null) setFirst(current)
  const initialLocal = first?.host?.kind === 'local' && current !== null && sameKey(first, current)
  const key = connected === true ? JSON.stringify([environmentId, initialLocal ? null : current]) : String(connected)
  const readList = useCallback(
    (): Promise<SessionListResult> => port.sessionList({ environment_id: null, include_closed: false }),
    [port]
  )
  const listed = useRead(key, connectionIdentity(latest), connected !== false, readList)
  const listedRows = useMemo<readonly Row[] | null>(
    () => (listed.value === null ? null : (listed.value.sessions ?? []).map(rowOf)),
    [listed.value]
  )
  // After an uncertain start the old rows remain useful, but an old empty list cannot rule out a new session.
  const readRows = listed.beforeReload && listedRows?.length === 0 ? null : listedRows
  // A replacement changes the link and can also change the inbox epoch. Keep the numbers and
  // folders on screen only for the same computer and environment, until its new list arrives.
  const computer =
    connected === true && current?.host && !lacksView ? JSON.stringify([environmentId, current.host]) : null
  const [known, setKnown] = useState({ computer, rows: listedRows })
  if (known.computer !== computer || (listedRows !== null && known.rows !== listedRows)) {
    setKnown({ computer, rows: listedRows })
  }
  const rows = readRows ?? (computer !== null && known.computer === computer && known.rows?.length ? known.rows : null)
  // A status is drawn only from a read that is still young.
  const fresh = useFresh(listed.readAt)
  const readAt = listed.readAt
  const failure = listed.failure
  // The latest read decides, so a refusal that came earlier does not hide a failure that came since,
  // and where the host does not serve what is shared a refusal stays the failure it always was.
  const noneOfItsOwn = failure?.refused === true && lacksView && shared.status !== 'unsupported'
  const error = noneOfItsOwn ? null : (failure?.message ?? null)
  const target = minimumTarget(surface)
  // A session is started only on a computer that is reached, and only by a device that holds the
  // right to create one: the host checks the right again when the request arrives.
  const mayStart = connected === true && rights !== null && rights.includes('session.create')
  const [sheetOpen, setSheetOpen] = useState(false)
  // The control that opened the sheet, which the focus goes back to as the sheet closes.
  const opener = useRef<HTMLElement | null>(null)
  const startControl = useRef<HTMLButtonElement>(null)
  const openStart = useCallback((from: HTMLElement) => {
    opener.current = from
    setSheetOpen(true)
  }, [])
  const closeStart = useCallback(() => {
    setSheetOpen(false)
  }, [])
  const folders = useMemo(() => startFolders(listedRows ?? []), [listedRows])

  // The other computers: every one the pairing list names, with the contact the connection holds of
  // it and the session numbers its inbox gave. A group stands from the pairing list at once, so no
  // heading arrives later and moves the rows under a finger.
  const elsewhere = useMemo<readonly Other[]>(() => {
    const found = new Map<string, Other>()
    for (const each of paired) {
      if (each.reference === inUseHost?.reference) continue
      found.set(each.reference, {
        reference: each.reference,
        name: each.name,
        row: each,
        contact: undefined,
        emptyAt: null,
        sessions: []
      })
    }
    for (const each of others.contacts) {
      const before = found.get(each.reference)
      found.set(each.reference, {
        reference: each.reference,
        name: before?.name ?? each.name,
        row: before?.row ?? null,
        contact: each.contact,
        emptyAt: null,
        sessions: before?.sessions ?? []
      })
    }
    for (const visit of others.hosts ?? []) {
      const before = found.get(visit.reference)
      found.set(visit.reference, {
        reference: visit.reference,
        name: before?.name ?? visit.name,
        row: before?.row ?? null,
        contact: before?.contact,
        emptyAt: visit.session_list_empty ? visit.read_at_ms : null,
        sessions: visit.sessions
          .map((each) => ({ id: each.session_id, number: each.display_number }))
          .sort((left, right) => Number(left.number) - Number(right.number))
      })
    }
    return [...found.values()]
  }, [paired, inUseHost?.reference, others.contacts, others.hosts])

  // A session of another computer is opened where that computer's worker is, so the computer is
  // taken into use first, as the inbox does. The row says that it is reaching the computer until
  // that ends, and a second tap waits for the first. One that cannot be taken says why, and nothing
  // opens.
  const [reaching, setReaching] = useState<{ readonly reference: string; readonly sessionId: string } | null>(
    null
  )
  const openOther = useCallback(
    (reference: string, sessionId: string) => {
      if (reaching !== null) return
      setReaching({ reference, sessionId })
      void (async () => {
        let visitComputerKey: string | undefined
        try {
          // The choice can reach us before the connection feed. Keep its reference for the close label.
          const { host } = await port.hostsUse(reference)
          if (host !== null) visitComputerKey = host.kind === 'local' ? THIS_COMPUTER : host.reference
        } catch (failed: unknown) {
          say(failureMessage(failed), 'danger')
          setReaching(null)
          return
        }
        again()
        setReaching(null)
        onOpen({ sessionId, visitComputerKey })
      })()
    },
    [port, say, again, onOpen, reaching]
  )

  const sharedHere = hasShares(shared)
  const several = elsewhere.length > 0
  const inUseName = inUseHost?.name ?? null
  const inUseRow = paired.find((each) => each.reference === inUseHost?.reference) ?? null
  const inUseContact = latest?.contact
  const inUseReaching = inUseHost !== null && stillReaching(true, connected, inUseContact)
  const inUseState =
    inUseHost === null || inUseReaching
      ? null
      : computerState({ live: true, connected, contact: inUseContact, row: inUseRow, nowMs: now })
  // A heading says a loss or a refusal, and is silent about a computer that is simply in contact.
  const inUseNote = inUseState?.kind === 'connected' ? null : inUseState
  const inUseRefusal = inUseState?.kind === 'refused' ? refusalLine(inUseContact, inUseRow) : null
  const inUseMark = inUseRow === null ? null : markNote(inUseRow, paired)
  // A difference of versions is said only where it explains a failure of the computer in use: the
  // failure of its list read, the failure of its last try (the connection's own fit, which a held
  // connection does not have) or an answer it gave that this phone could not read. The list is read
  // under the connection it belongs to and the state is the computer in use's own, so another
  // computer's failure and an earlier attempt's never say it, and a failure that carries no fit
  // keeps its own words unless a line of this computer stands.
  const listFit = noneOfItsOwn ? null : (failure?.versionFit ?? null)
  const inUseUnread = inUseContact?.state === 'unread' ? inUseContact : null
  const triedFit = connected === true ? null : (latest?.version_fit ?? null)
  const inUseFit = inUseHost === null ? null : (listFit ?? inUseUnread?.version_fit ?? triedFit)
  // Whether a line of this computer shows. The act of the older form depends on whether this device is
  // the owner, which only a row of the paired list says, so the act arrives with the list and the
  // title does not wait for it. A computer that answered and could not be read, with no fit to explain
  // it, says one line with no act.
  const inUseLineStands = inUseName !== null && (inUseFit !== null || inUseUnread !== null)
  const inUseWords =
    inUseName === null || !inUseLineStands ? null : unreadWords(inUseName, inUseFit, inUseHost?.reference ?? null, computers)
  const hasRows = rows !== null && rows.length > 0
  // The heading of the computer in use is that computer's name; where no name is known yet there is
  // none, and never a word that reads as the phone.
  const heading = several || (sharedHere && hasRows) ? inUseName : null
  const settled = rows === null && !error && !noneOfItsOwn
  const showUnreached = settled && inUseHost !== null && connected === false && !several
  const showReading = settled && !noComputer && !showUnreached && !(connected === false && several)
  // The one line for a failure that the versions explain, or for an answer that could not be read. It
  // arrives with the state and has no motion of its own; it stands at the banner's place, or under the computer's
  // heading where there are several.
  // The bar's own region says the title where the host in use answered and could not be read with no
  // connection held (`unreadAnswerOf`); the line then says nothing aloud.
  const inUseLine =
    inUseWords === null ? null : (
      <ComputerLine words={inUseWords} fit={inUseFit} silent={connected === false && inUseUnread !== null} />
    )
  const inUseLines = (
    <>
      {inUseReaching && inUseName !== null ? (
        <p className="pl-reaching" data-testid="reaching-host">
          Reaching {inUseName}…
        </p>
      ) : null}
      {inUseRefusal === null || inUseFit !== null ? null : (
        <p className="pl-fact" data-testid="host-refusal-words">
          {inUseRefusal}
        </p>
      )}
    </>
  )

  // The sheet holds the whole list inert, including rows that arrive while it is open.
  const list = (
    <div ref={content} className="pl-place">
      {mayStart ? <NewSessionControl ref={startControl} surface={surface} onPress={openStart} /> : null}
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
      {several ? null : inUseLine}
      {error && !inUseLineStands ? (
        <Banner
          tone="warning"
          title="Could not load your sessions. They load again when your computer answers."
          detail={error}
        />
      ) : null}
      <SharedWithYou view={shared} surface={surface} onOpen={onOpen} />
      {noneOfItsOwn && !sharedHere ? (
        shared.status === 'ready' ? (
          <NoSessions surface={surface} onStart={mayStart ? openStart : null} />
        ) : (
          <p className="m-empty">
            {shared.stale
              ? 'Could not load what is shared with this phone. Try again in a moment.'
              : 'Reading what is shared with this phone…'}
          </p>
        )
      ) : null}

      {/* The title says that none is in use, which only a read of the choice can show, over a list that
          was read and holds no computer in use. Until then no title stands and no sentence takes its
          place: the way to Computers stays. */}
      {noComputer ? (
        <div className="pl-offline" data-testid={saysNoneInUse ? 'no-computer-in-use' : undefined}>
          {saysNoneInUse ? <p className="pl-offline-title">No computer in use</p> : null}
          <button
            type="button"
            className="pl-link"
            data-testid="open-computers"
            style={{ minBlockSize: target }}
            onClick={onOpenComputers}
          >
            Open Computers
          </button>
        </div>
      ) : null}

      {heading !== null && (hasRows || several) ? (
        <h2 className="pl-heading" id="own-sessions-heading" data-testid="computer-heading">
          <span className="pl-heading-name">{heading}</span>
          {inUseMark === null || heading !== inUseName ? null : <span className="pl-mark">{inUseMark}</span>}
          {several && inUseNote !== null ? <StatusPill status={inUseNote} /> : null}
        </h2>
      ) : null}
      {several ? (
        <>
          {inUseLine}
          {inUseLines}
        </>
      ) : null}
      {rows && rows.length === 0 ? <NoSessions surface={surface} onStart={mayStart ? openStart : null} /> : null}
      {hasRows && !fresh && readAt !== null ? (
        <p className="pl-read-note" data-testid="list-read-at">
          {listReadWords(Math.max(now - readAt, FRESH_FOR_MS))}
        </p>
      ) : null}
      {hasRows ? (
        <DescribedRows
          key={JSON.stringify([key, latest?.inbox_epoch])}
          rows={rows}
          listed={listedRows !== null}
          labelledBy={heading === null ? undefined : 'own-sessions-heading'}
        >
          {(row, track, described) => {
            const application = fresh && !failure?.refused ? row.application : null
            const meta = listedRows === null ? '' : [application, row.meta].filter(Boolean).join(' · ')
            const number = `Session ${row.number}`
            const fallback = row.directory ?? number
            const titleIsNumber = shownTitle(fallback, described) === number
            const sessionNumber = <span data-testid="session-number">{number}</span>
            const label = sourceLabel(described)
            const activity = activityLine(described)
            const overtaken = freshnessNote(described)
            return (
              <li key={row.id}>
                <button
                  type="button"
                  className="m-row pl-row"
                  data-session={row.id}
                  data-status={fresh ? row.status.kind : 'unknown'}
                  ref={track}
                  style={{ minBlockSize: target }}
                  onClick={() => {
                    onOpen({
                      sessionId: row.id,
                      visitComputerKey: null,
                      where: {
                        title: shownTitle(row.directory ?? `Session ${row.number}`, described),
                        titleOrigin: described?.source === 'pinned' &&
                          latest?.connected && latest.host && row.environmentId === latest.environment_id
                          ? { key: keyOfState(latest), environmentId: row.environmentId, pinned: true }
                          : undefined,
                        application,
                        listedAt: readAt,
                        folder: row.directory,
                        computer: several ? inUseName : null
                      }
                    })
                  }}
                >
                  <span className="pl-tile" aria-hidden="true">
                    <SessionGlyph />
                  </span>
                  <span className="pl-body">
                    <span className="pl-line">
                      <span className="pl-title" data-testid="description-title">
                        {titleIsNumber ? sessionNumber : <ShownTitle directoryName={fallback} described={described} />}
                        {label ? (
                          <span className="pl-label" data-testid="description-source">
                            {' '}
                            {label}
                          </span>
                        ) : null}
                      </span>
                      {fresh ? <StatusPill status={row.status} /> : null}
                    </span>
                    <span className="pl-second" data-testid="session-second-line">
                      {titleIsNumber ? null : <>{sessionNumber} · </>}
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
                    {meta ? <span className="pl-meta">{meta}</span> : null}
                  </span>
                </button>
              </li>
            )
          }}
        </DescribedRows>
      ) : null}
      {showUnreached && inUseName !== null ? (
        <div className="pl-offline" data-status={inUseState?.kind ?? 'unknown'} data-testid="in-use-state">
          <p className="pl-offline-title">
            {inUseName}
            {inUseMark === null ? null : <span className="pl-mark">{inUseMark}</span>}
          </p>
          {inUseState === null ? null : <StatusPill status={inUseState} />}
          {inUseLines}
        </div>
      ) : null}
      {showReading ? <p className="m-empty">Reading the sessions…</p> : null}

      {elsewhere.map((other) => {
        const status = computerState({
          live: false,
          connected: undefined,
          contact: other.contact,
          row: other.row,
          nowMs: now
        })
        const offline = status?.kind === 'offline'
        const refusal = status?.kind === 'refused' ? refusalLine(other.contact, other.row) : null
        const same = other.row === null ? null : markNote(other.row, paired)
        // A computer whose visit could not read its answer says its own line, for its own fit and
        // owner, and nothing of the computer in use is carried to it.
        const unread = other.contact?.state === 'unread' ? other.contact : null
        const fit = unread?.version_fit ?? null
        const words = unread === null ? null : unreadWords(other.name, fit, other.reference, computers)
        const emptyAt =
          other.row?.in_use === false && other.contact?.state === 'in_contact' && !offline && refusal === null
            ? other.emptyAt
            : null
        return (
          <section key={other.reference} className="pl-group" data-computer={other.reference}>
            <h2 className="pl-heading" id={`sessions-of-${other.reference}`}>
              <span className="pl-heading-name">{other.name}</span>
              {same === null ? null : <span className="pl-mark">{same}</span>}
              {status === null || status.kind === 'connected' ? null : <StatusPill status={status} />}
            </h2>
            {refusal === null ? null : (
              <p className="pl-fact" data-testid="host-refusal-words">
                {refusal}
              </p>
            )}
            {words === null ? null : <ComputerLine words={words} fit={fit} />}
            {other.sessions.length > 0 ? (
              <ul className="pl-list" aria-labelledby={`sessions-of-${other.reference}`}>
                {other.sessions.map((session) => {
                  const here = reaching?.sessionId === session.id && reaching.reference === other.reference
                  return (
                    <li key={session.id}>
                      <button
                        type="button"
                        className="m-row pl-row"
                        data-status={offline ? 'offline' : 'unknown'}
                        data-other-session={session.id}
                        style={{ minBlockSize: target }}
                        aria-disabled={reaching !== null}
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
                          {here ? (
                            <span className="pl-reaching" data-testid="reaching-host">
                              Reaching {other.name}…
                            </span>
                          ) : null}
                        </span>
                      </button>
                    </li>
                  )
                })}
              </ul>
            ) : emptyAt !== null ? (
              <EmptySessionList readAt={emptyAt} />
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

  return (
    <>
      {list}
      <NewSessionSheet
        currentList={currentList}
        open={sheetOpen}
        surface={surface}
        computer={inUseName}
        computerMark={inUseMark}
        several={several}
        folders={folders}
        connection={{
          connected: connected ?? null,
          environmentId: environmentId ?? null,
          reference: inUseHost?.reference ?? null
        }}
        mayStart={mayStart}
        opener={opener}
        startControl={startControl}
        onClose={closeStart}
        onOpenComputers={onOpenComputers}
        onStarted={onOpenStarted}
        onUnknown={listed.reload}
      />
    </>
  )
}
