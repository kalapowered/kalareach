/**
 * The attention inbox: what the phone opens on.
 *
 * Every host, every session, one list. The kinds are told apart three ways at once, because one way
 * is never enough: a word, a tone, and the sentence underneath. A host that cannot be reached is
 * drawn as exactly that, is never counted among the failures, and says in so many words that its
 * sessions may still be running. A host that answers and refuses is another thing: it is in contact,
 * it said no, and its row says which request of the visit it refused (who it is, the session, the
 * connection or the inbox) and gives the host's words and what the person can do about them.
 *
 * The host in use is read with the page's own reads; every other host this phone is paired with is
 * visited by native code (`useOtherHosts`), and its rows are named by the host they are from. What
 * a host was last read to hold stays while contact with it is out, said to be from that read. A row
 * of another host is answered or opened by taking that host into use first.
 *
 * What waits for the person comes first, as cards with one control, Review. Nothing is answered in
 * the list, which is read again while it is shown: a card that moved under the thumb could put the
 * wrong request under it. Review opens one sheet that holds one request, with the decisions its
 * decoder offered, and each control commits on a completed action, so a pocket press decides
 * nothing. "All" adds every other kind, each in its own words and its own order.
 */

import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from 'react'

import type { AttentionReadResult } from '@kalareach/protocol'

import { Badge, Banner, Button, Sheet } from '../../components/ui'
import { readOnCadence } from '../../app/cadence'
import { useApp } from '../../app/state'
import {
  failureCode,
  failureMessage,
  holdsFor,
  keyOfState,
  READ_SUPERSEDED,
  sameKey,
  watch,
  type HostError,
  type ReadKey,
  type RefusedRequest,
  type Watch
} from '../../host/port'
import {
  addCounts,
  ATTENTION_READ_CADENCE_MS,
  contactWords,
  count,
  describeElapsed,
  emptyMessage,
  inboxNotes,
  KIND_LABEL,
  order,
  orderAcrossHosts,
  readWholeInbox,
  refusalTitle,
  refusalWords,
  type AttentionCounts,
  type HostedRow,
  type HostTag
} from '../../model/attention'
import { applicationName } from '../../model/describe'
import { Confirmations, useConfirmations } from '../../pairing/Confirmations'
import { useWaitingInvitations } from '../model/held'
import { KeptAnswers, type SendLocks } from '../../views/Questions'
import { ask } from '../model/call'
import { useOtherHosts } from '../model/hosts-inbox'
import { useKeepPlace } from '../model/keep-place'
import {
  AgentWaitingCard,
  NeedsYouCard,
  NeedsYouLine,
  NothingWaits,
  WorkingList,
  type CardFacts,
  type WorkingSession
} from '../needs-you/cards'
import { FollowedAnswers } from '../needs-you/follow'
import { computerKey, THIS_COMPUTER, useLockBook } from '../needs-you/locks'
import { AnswerSheet } from '../needs-you/sheet'
import { minimumTarget, type Surface } from '../platform'
import { Offers } from './Offers'

/** A host's own words, ended so the sentence after them reads as a second sentence. */
function sentence(text: string): string {
  const trimmed = text.trim()
  if (trimmed.length === 0) return ''
  return /[.!?]$/.test(trimmed) ? trimmed : `${trimmed}.`
}

/** The two views of the place: what waits for the person, and everything the host holds. */
type View = 'needs' | 'all'

const VIEWS: readonly { readonly id: View; readonly label: string }[] = [
  { id: 'needs', label: 'Needs you' },
  { id: 'all', label: 'All' }
]

/** At this many approvals and questions, or more, each is one line. */
const COMPACT_FROM = 3

/** The largest page of the inbox one read asks for. */
const PAGE_ITEMS = '200'

/** A host that does not answer, as the inbox draws it. */
interface Contact {
  readonly host: HostTag
  /** Since when contact has been lost, by this device's clock, when it is known. */
  readonly sinceMs: number | null
  /** When the loss reaches its next level, by this device's clock. */
  readonly escalatesAtMs: number | null
  /** When the rows listed for this host were read, while any are. */
  readonly rowsReadAtMs: number | null
}

/** A host that answered and refused a request of the visit, as the inbox draws it. */
interface Refusal {
  readonly host: HostTag
  /** What the visit asked when the host refused. */
  readonly request: RefusedRequest | null
  /** What the host refused with. */
  readonly refusal: HostError | null
}

/** No session numbers: a row then says "A session". */
const NO_NUMBERS: ReadonlyMap<string, string> = new Map()

/** No session is known to be busy. */
const NO_WORKING: readonly WorkingSession[] = []

/** No counts. */
const NOTHING: AttentionCounts = {
  pending_decision: 0,
  agent_waiting: 0,
  failed_action: 0,
  unknown_result: 0,
  results_not_read: 0,
  awaiting_review: 0,
  disconnected: 0,
  automation_notice: 0,
  notice: 0,
  actionable: 0
}

/**
 * How many things need the person: every actionable item the inbox holds, plus the invitations and
 * the owed confirmations that stand above the list. The chip 'Needs you' and the bar's badge both
 * show this one number.
 */
export function useNeedsYouCount(actionable: number): number {
  const invitations = useWaitingInvitations()
  const owed = useConfirmations()?.requests.length ?? 0
  return actionable + invitations + owed
}

/** The inbox screen. */
export function Inbox({
  surface,
  onOpenSession,
  onOpenTerminal,
  onOpenSessions,
  onCounts
}: {
  readonly surface: Surface
  readonly onOpenSession: (sessionId: string) => void
  /** Opens a session on its terminal; given, an approval that cannot be answered here offers it. */
  readonly onOpenTerminal?: (sessionId: string) => void
  /** Takes the person to the list of sessions; given, the quiet state offers it. */
  readonly onOpenSessions?: () => void
  readonly onCounts?: (actionable: number) => void
}): ReactNode {
  const { port, say } = useApp()
  // What the host in use said, under the key the owner said it holds under: a read is stored only
  // while that is the key of the connection's latest state, and shown while the host and its epoch
  // still hold.
  const [inbox, setInbox] = useState<{
    readonly key: ReadKey
    readonly result: AttentionReadResult
    readonly atMs: number
  } | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [chosen, setChosen] = useState<View>('needs')
  const [open, setOpen] = useState<HostedRow | null>(null)
  // The answers kept on this device are sent from a sheet, never from the place itself.
  const [keptOpen, setKeptOpen] = useState(false)
  // The answers on their way, held by the window: leaving this place or closing a sheet frees none.
  const book = useLockBook()
  // A kept answer names its session and no computer, so its send is locked under that session.
  const sends = useMemo<SendLocks>(
    () => ({
      has: (sessionId, id) => book.has('kept', sessionId, id),
      lock: (sessionId, id) => {
        book.lock('kept', sessionId, sessionId, id)
      },
      unlock: (sessionId, id) => {
        book.unlock('kept', sessionId, id)
      },
      taken: (sessionId, id) => {
        book.keptSent(sessionId, id)
      }
    }),
    [book]
  )
  // Each session's display number, by its identifier, as the host in use listed them, and the
  // sessions an agent is busy in, under a key of their own: a failed or differently keyed read of
  // them leaves the inbox as it is.
  const [numbers, setNumbers] = useState<{
    readonly key: ReadKey
    readonly named: ReadonlyMap<string, string>
    /** The sessions whose summary says that an agent is busy. */
    readonly working: readonly WorkingSession[]
  } | null>(null)
  const [nowMs, setNowMs] = useState(() => Date.now())
  const others = useOtherHosts()
  const { again: seeOthersAgain } = others
  const target = minimumTarget(surface)
  // What the person is reading stays where it is when something arrives above it.
  const content = useRef<HTMLDivElement | null>(null)
  useKeepPlace(content)

  // Every read of the inbox, on opening, on the cadence, when the connection changes and after an
  // answer, goes through one cadence under one watch: one read at a time, only the newest read's
  // answer shown, and none once the screen closes.
  const reads = useRef<Watch | null>(null)
  const again = useRef<() => void>(() => undefined)

  // One read of the inbox and of the numbers. What it read is kept only under the key of the
  // connection's latest state at the moment it completes: the answer's own key is the owner's, and the
  // page gives no read an authority of its own. A dropped read (superseded, or under another key) says
  // so, and the next read waits for the cadence, a connection change or one more attempt.
  const readOnce = useCallback(
    (current: () => boolean): Promise<boolean> => {
      const inboxRead = ask(() =>
        readWholeInbox((after) =>
          port.attentionRead({
            session_id: null,
            include_acknowledged: false,
            max_items: PAGE_ITEMS,
            after
          })
        )
      ).then(
        (answer) => {
          if (!current()) return false
          const now = port.connectionLatest()
          if (now === null || !sameKey(answer.key, keyOfState(now))) return true
          setInbox({ key: answer.key, result: answer.value, atMs: Date.now() })
          setError(null)
          return false
        },
        (failure: unknown) => {
          if (!current()) return false
          if (failureCode(failure) === READ_SUPERSEDED) return true
          // A host that cannot be read is a host out of contact, which is a state the inbox has.
          // It is never a claim that anything on it failed.
          setError(failureMessage(failure))
          return false
        }
      )
      // The numbers are only for the words. A read of them that fails, or is dropped, clears the numbers
      // that were kept, so the rows say "A session" and never a number from an earlier read; a drop
      // is a drop like the inbox's.
      const numbersRead = ask(() => port.sessionNumbers()).then(
        (answer) => {
          if (!current()) return false
          const now = port.connectionLatest()
          if (now === null || !sameKey(answer.key, keyOfState(now))) {
            setNumbers(null)
            return true
          }
          const working: WorkingSession[] = []
          for (const session of answer.value.sessions) {
            // "Working" is told only where the host's own summary says an agent is busy.
            if (session.application_state === 'agent_busy' && session.state !== 'closed') {
              working.push({
                id: session.session_id,
                number: session.display_number,
                program: applicationName(session)
              })
            }
          }
          setNumbers({
            key: answer.key,
            named: new Map(answer.value.sessions.map((session) => [session.session_id, session.display_number])),
            working
          })
          return false
        },
        (failure: unknown) => {
          if (!current()) return false
          setNumbers(null)
          return failureCode(failure) === READ_SUPERSEDED
        }
      )
      return Promise.all([inboxRead, numbersRead]).then(
        ([inboxDropped, numbersDropped]) => inboxDropped || numbersDropped
      )
    },
    [port]
  )

  const load = useCallback(
    async (takeAskedFor: () => void): Promise<void> => {
      const current = reads.current?.read() ?? null
      if (current === null) return
      // A read that is dropped makes one new read from the connection's state as it stands then, and
      // that read is the one a change of connection asked for meanwhile; a second one that is dropped
      // waits for the cadence or for a change that comes after.
      if (await readOnce(current)) {
        takeAskedFor()
        await readOnce(current)
      }
      if (current()) setNowMs(Date.now())
    },
    [readOnce]
  )

  // The inbox is read once the connection listener is registered, so no change of connection falls
  // between the read and it, and read again on the cadence and on each change of connection.
  useEffect(() => {
    const cadence = readOnCadence(load, ATTENTION_READ_CADENCE_MS)
    const reading = watch([port.onConnection(cadence.now)], cadence.now, (failure) => {
      setError(failureMessage(failure))
    })
    reads.current = reading
    again.current = cadence.now
    return () => {
      cadence.stop()
      reading.stop()
      if (reads.current === reading) reads.current = null
      again.current = () => undefined
    }
  }, [port, load])

  // The host in use's rows are those read under the host and epoch the connection holds now. A
  // refusal moves the epoch, so a host that refused shows none.
  const latest = others.latest
  const here = inbox !== null && latest !== null && holdsFor(inbox.key, latest) ? inbox : null
  const numbered: ReadonlyMap<string, string> =
    numbers !== null && latest !== null && holdsFor(numbers.key, latest) ? numbers.named : NO_NUMBERS
  const working: readonly WorkingSession[] =
    numbers !== null && latest !== null && holdsFor(numbers.key, latest) ? numbers.working : NO_WORKING
  // Only a paired host in use has a name and a row of contact: the host on this computer has none.
  const inUseName = latest?.host?.kind === 'paired' ? latest.host.name : null
  const several = others.contacts.length > 0 || (others.hosts?.length ?? 0) > 0
  const inUse: HostTag = useMemo(
    () => ({ reference: null, name: inUseName ?? 'This host' }),
    [inUseName]
  )
  // The computer in use as the locks of answers name it, and every computer the inbox knows of: a
  // computer that is no longer among them, nor in the list of paired computers, has been removed
  // from this phone and takes its locks with it.
  const inUseComputer = computerKey(latest?.host?.kind === 'paired' ? latest.host.reference : null)
  const otherReferences = useMemo(
    () => [
      ...(others.hosts ?? []).map((visit) => visit.reference),
      ...others.contacts.map((other) => other.reference)
    ],
    [others.hosts, others.contacts]
  )
  const [paired, setPaired] = useState<readonly string[] | null>(null)
  useEffect(() => {
    let current = true
    ask(() => port.pairingView()).then(
      (view) => {
        if (current) setPaired(view.hosts.map((each) => each.reference))
      },
      () => undefined
    )
    return () => {
      current = false
    }
  }, [port, inUseComputer])
  useEffect(() => {
    // Nothing is taken away before the list of paired computers has been read.
    if (paired !== null) book.keepOnly(new Set([THIS_COMPUTER, inUseComputer, ...otherReferences, ...paired]))
  }, [book, paired, inUseComputer, otherReferences])

  // Every host's rows, with the numbers its sessions go by and the host they are from.
  const hosted = useMemo<readonly HostedRow[]>(() => {
    const rows: HostedRow[] = []
    if (here !== null) {
      for (const row of order(here.result, here.atMs)) rows.push({ row, host: inUse, numbers: numbered })
    }
    for (const visit of others.hosts ?? []) {
      if (visit.result === null) continue
      const named = new Map(visit.sessions.map((each) => [each.session_id, each.display_number]))
      const host: HostTag = { reference: visit.reference, name: visit.name }
      for (const row of order(visit.result, visit.read_at_ms ?? nowMs)) {
        rows.push({ row, host, numbers: named })
      }
    }
    return orderAcrossHosts(rows)
  }, [here, inUse, numbered, others.hosts, nowMs])

  // The hosts that do not answer, and the hosts that answered and refused, both from the connection's
  // state: the host in use by its own contact, the others by the state's other hosts.
  const contacts = useMemo<readonly Contact[]>(() => {
    const lost: Contact[] = []
    if (latest !== null && inUseName !== null && latest.contact.state === 'out_of_contact') {
      lost.push({
        host: inUse,
        sinceMs: latest.contact.since_ms,
        escalatesAtMs: latest.contact.escalates_at_ms,
        rowsReadAtMs: here?.atMs ?? null
      })
    }
    for (const other of others.contacts) {
      if (other.contact.state !== 'out_of_contact') continue
      lost.push({
        host: { reference: other.reference, name: other.name },
        sinceMs: other.contact.since_ms,
        escalatesAtMs: other.contact.escalates_at_ms,
        rowsReadAtMs:
          others.hosts?.find((visit) => visit.reference === other.reference)?.read_at_ms ?? null
      })
    }
    return lost
  }, [latest, inUseName, inUse, here, others.hosts, others.contacts])

  // The level a loss has reached moves at the instant its state says, by one timer for each row. A
  // state that arrives after its instant has its timer run at once, so the clock is never behind it.
  useEffect(() => {
    const timers = contacts.flatMap((each) => {
      if (each.escalatesAtMs === null) return []
      const wait = Math.max(0, each.escalatesAtMs - Date.now())
      return [
        setTimeout(() => {
          setNowMs(Date.now())
        }, wait)
      ]
    })
    return () => {
      for (const timer of timers) clearTimeout(timer)
    }
  }, [contacts])

  // A host that answered and refused is in contact, so it is not among the hosts out of contact, and
  // nothing of what it held before is listed.
  const refusals = useMemo<readonly Refusal[]>(() => {
    const refused: Refusal[] = []
    if (latest !== null && inUseName !== null && latest.contact.state === 'refused') {
      refused.push({ host: inUse, request: latest.contact.request, refusal: latest.contact.refusal })
    }
    for (const other of others.contacts) {
      if (other.contact.state !== 'refused') continue
      refused.push({
        host: { reference: other.reference, name: other.name },
        request: other.contact.request,
        refusal: other.contact.refusal
      })
    }
    return refused
  }, [latest, inUseName, inUse, others.contacts])

  const counts = useMemo(() => {
    let total = here === null ? NOTHING : count(here.result)
    for (const visit of others.hosts ?? []) {
      if (visit.result !== null) total = addCounts(total, count(visit.result))
    }
    return { ...total, disconnected: total.disconnected + contacts.length }
  }, [here, others.hosts, contacts])

  useEffect(() => {
    if (onCounts) onCounts(counts.actionable)
  }, [counts, onCounts])
  const needsYou = useNeedsYouCount(counts.actionable)

  const notes = useMemo(() => (here ? inboxNotes(here.result) : []), [here])
  // What waits for the person comes first in both views, in the order the inbox keeps; every other
  // kind is in "All", each in its own words.
  const waiting = hosted.filter(
    (each) => each.row.kind === 'pending_decision' || each.row.kind === 'agent_waiting'
  )
  // A failed action needs the person too, so the chip 'Needs you' lists it, in the card that 'All'
  // draws for it.
  const rest = hosted.filter(
    (each) => !waiting.includes(each) && (chosen === 'all' || each.row.kind === 'failed_action')
  )
  // An agent's card is never a line: its one control is the way to its terminal. Only what is
  // decided here is counted toward the one-line form.
  const decisions = waiting.filter((each) => each.row.kind === 'pending_decision').length
  // What the computer in use was last read to say of its sessions is not "working" now when it is out
  // of contact, and a session that has something waiting is told by its card, not as working too.
  const inUseOutOfContact = latest !== null && latest.contact.state === 'out_of_contact'
  const waitingSessions = new Set(
    waiting.filter((each) => each.host.reference === null).map((each) => each.row.item.session_id)
  )
  const workingNow = working.filter((each) => !waitingSessions.has(each.id))
  // A host that does not answer is told in both views: "Nothing needs you" beside a host that
  // cannot be reached would claim more than this phone knows.
  const showContacts = contacts.length > 0
  // A refusal is no kind of item, and it hides what the host holds from every view, so it is told
  // in every view.
  const showRefusals = refusals.length > 0
  // "Nothing needs you" is a claim about every computer this phone is paired with: it waits until the
  // inbox of each is held, and it is not made under the banner of a read that failed.
  const everyInboxHeld = others.contacts.every(
    (other) => others.hosts?.some((visit) => visit.reference === other.reference) ?? false
  )
  const whereOf = (entry: HostedRow): string => {
    const sessionId = entry.row.item.session_id
    const named = several ? `${entry.host.name} · ` : ''
    if (sessionId === null) return several ? entry.host.name : 'This host'
    const number = entry.numbers.get(sessionId)
    return `${named}${number === undefined ? 'A session' : `Session ${number}`}`
  }
  // What a card, a line and the sheet say of one waiting item.
  const factsOf = (entry: HostedRow): CardFacts => {
    const sessionId = entry.row.item.session_id
    const number = sessionId === null ? undefined : entry.numbers.get(sessionId)
    return {
      entry,
      session: number === undefined ? 'A session' : `Session ${number}`,
      where: whereOf(entry),
      computer: entry.host.name,
      computerKey: entry.host.reference ?? inUseComputer,
      waitingMs: Math.max(0, nowMs - Number(entry.row.item.first_seen_ms))
    }
  }
  const closeSheet = useCallback(() => {
    setOpen(null)
  }, [])
  // When the card that opened the sheet has left the list, the focus goes to a stable place of it: the
  // first card that waits, or the heading of the place.
  const focusWhenGone = useCallback((): HTMLElement | null => {
    const root = content.current
    return (
      root?.querySelector<HTMLElement>('[data-testid="needs-you-list"] [data-review]') ??
      root?.querySelector<HTMLElement>('.m-filter[aria-pressed="true"]') ??
      null
    )
  }, [])
  const answered = useCallback(() => {
    again.current()
  }, [])
  const openKept = useCallback(() => {
    setKeptOpen(true)
  }, [])
  const closeKept = useCallback(() => {
    setKeptOpen(false)
  }, [])
  // A row of another host is answered or opened where that host's worker is, so the host is taken
  // into use first. A host that cannot be taken says why, and nothing opens.
  const takeIntoUse = useCallback(
    async (entry: HostedRow): Promise<boolean> => {
      if (entry.host.reference === null) return true
      try {
        await port.hostsUse(entry.host.reference)
      } catch (failure: unknown) {
        say(failureMessage(failure), 'danger')
        return false
      }
      seeOthersAgain()
      return true
    },
    [port, say, seeOthersAgain]
  )
  const choose = useCallback(
    (entry: HostedRow) => {
      void (async () => {
        if (!(await takeIntoUse(entry))) return
        if (entry.row.actionable) setOpen(entry)
        else if (entry.row.item.session_id) onOpenSession(entry.row.item.session_id)
      })()
    },
    [takeIntoUse, onOpenSession]
  )
  const openTerminalOf = useCallback(
    (entry: HostedRow) => {
      void (async () => {
        if (!(await takeIntoUse(entry))) return
        const sessionId = entry.row.item.session_id
        if (sessionId && onOpenTerminal !== undefined) onOpenTerminal(sessionId)
      })()
    },
    [takeIntoUse, onOpenTerminal]
  )
  // The generic words for a host that could not be read give way to the row that says it better.
  const inUseOut =
    contacts.some((each) => each.host.reference === null) ||
    refusals.some((each) => each.host.reference === null)

  return (
    <div ref={content}>
      <Confirmations surface={surface} />
      <Offers surface={surface} />

      {error && !inUseOut ? (
        <Banner
          tone="warning"
          title="The inbox could not be read"
          detail={`${sentence(error)} Anything running on your hosts is unaffected.`}
        />
      ) : null}

      <KeptAnswers review={openKept} />

      <div className="m-filters" role="group" aria-label="Filter the inbox">
        {VIEWS.map((each) => (
          <button
            key={each.id}
            type="button"
            className="m-filter"
            style={{ minInlineSize: target, minBlockSize: target }}
            aria-pressed={chosen === each.id}
            onClick={() => {
              setChosen(each.id)
            }}
          >
            {each.label}
            {each.id === 'needs' && needsYou > 0 ? ` (${needsYou})` : ''}
          </button>
        ))}
      </div>

      {notes.length > 0 ? (
        <ul className="m-notes" data-testid="inbox-notes">
          {notes.map((note) => (
            <li key={note}>{note}</li>
          ))}
        </ul>
      ) : null}

      {waiting.length > 0 ? (
        <ul className="nu-stack" data-testid="needs-you-list">
          {waiting.map((entry) => {
            const facts = factsOf(entry)
            const review = () => {
              choose(entry)
            }
            if (entry.row.kind === 'agent_waiting') {
              const canOpen = entry.row.item.session_id !== null && onOpenTerminal !== undefined
              return (
                <li key={`${entry.host.reference ?? 'in-use'}:${entry.row.item.key}`}>
                  <AgentWaitingCard
                    facts={facts}
                    minTarget={target}
                    // Under the chip 'Needs you' every card needs the person: the pill says nothing there.
                    pill={chosen === 'all'}
                    onOpenTerminal={
                      canOpen
                        ? () => {
                            openTerminalOf(entry)
                          }
                        : undefined
                    }
                  />
                </li>
              )
            }
            return (
              <li key={`${entry.host.reference ?? 'in-use'}:${entry.row.item.key}`}>
                {decisions >= COMPACT_FROM ? (
                  <NeedsYouLine facts={facts} minTarget={target} onReview={review} />
                ) : (
                  <NeedsYouCard facts={facts} minTarget={target} onReview={review} />
                )}
              </li>
            )
          })}
        </ul>
      ) : chosen === 'needs' &&
        here !== null &&
        error === null &&
        everyInboxHeld &&
        !showContacts &&
        !showRefusals &&
        rest.length === 0 ? (
        // Beside a computer that cannot be read, that refused or that has not been read yet, and under
        // the banner of a failed read, "nothing needs you" would say more than this phone knows.
        <NothingWaits onOpenSessions={onOpenSessions} />
      ) : null}

      {chosen === 'needs' && here !== null && !inUseOutOfContact ? (
        <WorkingList sessions={workingNow} minTarget={target} onOpen={onOpenSession} />
      ) : null}

      {showContacts ? (
        <ul className="m-list" data-testid="inbox-contacts">
          {contacts.map((each) => (
            <li key={each.host.reference ?? 'in-use'}>
              <div
                className="m-row"
                data-tone="muted"
                data-kind="disconnected"
                data-level={each.escalatesAtMs !== null && nowMs >= each.escalatesAtMs ? 'urgent' : 'notable'}
                data-host={each.host.name}
                data-testid="inbox-contact"
                style={{ minBlockSize: target }}
              >
                <span className="m-row-head">
                  <span className="m-row-kind">{KIND_LABEL.disconnected}</span>
                  {each.escalatesAtMs !== null && nowMs >= each.escalatesAtMs ? (
                    // Lost contact is never a failure, so it never takes the failure's tone.
                    <Badge tone="warning">Urgent</Badge>
                  ) : null}
                  <span className="m-row-where">{each.host.name}</span>
                </span>
                <span className="m-row-title">{each.host.name} is out of contact</span>
                <span className="m-row-detail">
                  {contactWords(each.sinceMs, nowMs)}
                  {each.rowsReadAtMs === null
                    ? ''
                    : ` What is listed here from it was read ${describeElapsed(nowMs - each.rowsReadAtMs)} ago.`}
                </span>
              </div>
            </li>
          ))}
        </ul>
      ) : null}

      {showRefusals ? (
        <ul className="m-list" data-testid="inbox-refusals">
          {refusals.map((each) => (
            <li key={each.host.reference ?? 'in-use'}>
              <div
                className="m-row"
                data-tone="muted"
                data-kind="refused"
                data-host={each.host.name}
                data-refused={each.request ?? undefined}
                data-testid="inbox-refusal"
                style={{ minBlockSize: target }}
              >
                <span className="m-row-head">
                  <span className="m-row-kind">Refused</span>
                  <span className="m-row-where">{each.host.name}</span>
                </span>
                <span className="m-row-title">{refusalTitle(each.host.name, each.request)}</span>
                <span className="m-row-detail">{refusalWords(each.refusal)}</span>
              </div>
            </li>
          ))}
        </ul>
      ) : null}

      {rest.length === 0 &&
      waiting.length === 0 &&
      !showContacts &&
      !showRefusals &&
      (chosen === 'all' || here === null) ? (
        <p className="m-empty">{here !== null ? emptyMessage('all') : 'Reading the inbox…'}</p>
      ) : rest.length > 0 ? (
        <ul className="m-list">
          {rest.map((entry) => (
            <li key={`${entry.host.reference ?? 'in-use'}:${entry.row.item.key}`}>
              <button
                type="button"
                className="m-row"
                data-tone={entry.row.tone}
                data-kind={entry.row.kind}
                data-attention={entry.row.item.key}
                data-host={entry.host.name}
                style={{ minBlockSize: target }}
                aria-label={`${entry.row.announcement} ${whereOf(entry)}.`}
                onClick={() => {
                  choose(entry)
                }}
              >
                <span className="m-row-head">
                  <span className="m-row-kind">{entry.row.label}</span>
                  <span className="m-row-where">{whereOf(entry)}</span>
                </span>
                <span className="m-row-title">{entry.row.title}</span>
                <span className="m-row-detail">{entry.row.detail}</span>
              </button>
              {entry.row.kind === 'notice' && entry.row.item.session_id && onOpenTerminal !== undefined ? (
                // A notice that a program or a hook raised: the host's own words, and the way to the
                // terminal where the program is waiting, on the computer that raised it.
                <Button
                  tone="quiet"
                  onClick={() => {
                    openTerminalOf(entry)
                  }}
                >
                  Open terminal
                </Button>
              ) : null}
            </li>
          ))}
        </ul>
      ) : null}

      <FollowedAnswers computer={inUseComputer} connected={latest?.connected ?? null} />

      <AnswerSheet
        facts={open === null ? null : factsOf(open)}
        book={book}
        focusWhenGone={focusWhenGone}
        onClose={closeSheet}
        onAnswered={answered}
        onOpenSession={onOpenSession}
        onOpenTerminal={onOpenTerminal}
      />

      <Sheet open={keptOpen} title="Answers kept on this device" closeLabel="Close kept answers" onClose={closeKept}>
        <KeptAnswers sends={sends} />
      </Sheet>
    </div>
  )
}

