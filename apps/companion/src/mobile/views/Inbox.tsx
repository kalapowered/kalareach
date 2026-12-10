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
 * visited by native code, and its rows are named by the host they are from. Both are read once for
 * the whole application, above the tab switch (`NeedsYouReader`), and this place draws what that
 * reader holds. What
 * a host was last read to hold stays while contact with it is out, said to be from that read. A row
 * of another host is answered or opened by taking that host into use first.
 *
 * What waits for the person comes first, as cards with one control, Review. Nothing is answered in
 * the list, which is read again while it is shown: a card that moved under the thumb could put the
 * wrong request under it. Review opens one sheet that holds one request, with the decisions its
 * decoder offered, and each control commits on a completed action, so a pocket press decides
 * nothing. Waiting and finished agent cards link to Chat and offer a separate terminal button.
 * "All" adds every other kind, each in its own words and its own order.
 */

import { useCallback, useEffect, useId, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from 'react'

import { Badge, Banner, Button, Sheet } from '../../components/ui'
import { useApp } from '../../app/state'
import { failureMessage, keyOfState, sameKey, type HostError, type RefusedRequest } from '../../host/port'
import {
  contactWords,
  describeElapsed,
  emptyMessage,
  inboxNotes,
  isFinishedTurn,
  isQuietItem,
  KIND_LABEL,
  order,
  orderAcrossHosts,
  refusalTitle,
  refusalWords,
  type HostedRow,
  type HostTag
} from '../../model/attention'
import { outcomeMessage, outcomeTone } from '../../model/receipts'
import { Confirmations, useConfirmations } from '../../pairing/Confirmations'
import { KeptAnswers, type SendLocks } from '../../views/Questions'
import type { Place, SessionVisit } from '../model/back'
import { ask } from '../model/call'
import { useKeepPlace } from '../model/keep-place'
import { useNeedsYouCount, useNeedsYouRead } from '../model/needs-you-reader'
import {
  AgentWaitingCard,
  FinishedTurnCard,
  NeedsYouCard,
  NeedsYouLine,
  NothingWaits,
  WorkingList,
  type AgentVisit,
  type CardFacts
} from '../needs-you/cards'
import { FollowedAnswers } from '../needs-you/follow'
import { computerKey, THIS_COMPUTER, useLockBook } from '../needs-you/locks'
import { AnswerSheet } from '../needs-you/sheet'
import { usePairedComputers } from '../places/data'
import { markNote, unreadWords } from '../places/model'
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

/**
 * A host that answered and whose answer this phone could not read, as the inbox draws it: neither
 * lost nor refused. Its words are one line that names the host, with the act where the two releases
 * explain it.
 */
interface Unread {
  readonly host: HostTag
  readonly words: { readonly title: string; readonly detail: string | null }
}

/** The inbox screen. */
export function Inbox({
  surface,
  place,
  onVisitAgent,
  onOpenSession,
  onOpenTerminal,
  onOpenSessions
}: {
  readonly surface: Surface
  readonly place: Place
  readonly onVisitAgent: ((visit: AgentVisit) => void) | null
  readonly onOpenSession: (visit: SessionVisit) => void
  /** Opens a session on its terminal; given, an approval that cannot be answered here offers it. */
  readonly onOpenTerminal?: (visit: SessionVisit) => void
  /** Takes the person to the list of sessions; given, the quiet state offers it. */
  readonly onOpenSessions?: () => void
}): ReactNode {
  const { port, say } = useApp()
  // What waits is read above the tab switch, on one cadence, and this place draws what it holds.
  const { here, numbered, working, error, nowMs, tick, others, again } = useNeedsYouRead()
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
  const target = minimumTarget(surface)
  // What the person is reading stays where it is when something arrives above it.
  const content = useRef<HTMLDivElement | null>(null)
  useKeepPlace(content)

  const latest = others.latest
  const seeOthersAgain = others.again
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
        // A list that could not be read is not a list without computers: nothing is taken away by it.
        if (current && view.hosts_known) setPaired(view.hosts.map((each) => each.reference))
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
        setTimeout(tick, wait)
      ]
    })
    return () => {
      for (const timer of timers) clearTimeout(timer)
    }
  }, [contacts, tick])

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

  // A host that answered and whose answer could not be read is in contact, so it is not among the
  // hosts out of contact and not among those that refused. Its row shows at once: the older form's act
  // depends on whether this device owns the host, which only a row of the list of paired computers
  // says, so the act arrives with the list and the title does not wait for it.
  const { hosts: computers } = usePairedComputers()
  const unreads = useMemo<readonly Unread[]>(() => {
    const found: Unread[] = []
    if (latest !== null && inUseName !== null && latest.host?.kind === 'paired' && latest.contact.state === 'unread') {
      const fit = latest.contact.version_fit ?? null
      found.push({ host: inUse, words: unreadWords(inUseName, fit, latest.host.reference, computers) })
    }
    for (const other of others.contacts) {
      if (other.contact.state !== 'unread') continue
      const fit = other.contact.version_fit ?? null
      found.push({
        host: { reference: other.reference, name: other.name },
        words: unreadWords(other.name, fit, other.reference, computers)
      })
    }
    return found
  }, [computers, latest, inUseName, inUse, others.contacts])

  // The chip and the bar's badge show the one number that the reader above holds.
  const needsYou = useNeedsYouCount()

  const notes = useMemo(() => (here ? inboxNotes(here.result) : []), [here])
  // What waits for the person comes first in both views, in the order the inbox keeps: the
  // decisions, the agents that wait, and then the turns that agents finished, each with the way to
  // its terminal, and the links that a program in a session asks this phone to open. Every other kind is in
  // "All", each in its own words.
  const waiting = hosted.filter(
    (each) =>
      each.row.kind === 'pending_decision' ||
      each.row.kind === 'agent_waiting' ||
      isFinishedTurn(each.row.item) ||
      isQuietItem(each.row.item)
  )
  // A failed action needs the person too, so the chip 'Needs you' lists it, in the card that 'All'
  // draws for it.
  const rest = hosted.filter(
    (each) => !waiting.includes(each) && (chosen === 'all' || each.row.kind === 'failed_action')
  )
  // Agent cards stay full size. Only decisions count toward the one-line form.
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
  // A host that could not be read may hold what needs the person, so it is told in every view too.
  const showUnreads = unreads.length > 0
  // "Nothing needs you" is a claim about every computer this phone is paired with: it waits until the
  // inbox of each is held, and it is not made under the banner of a read that failed.
  const everyInboxHeld = others.contacts.every(
    (other) => others.hosts?.some((visit) => visit.reference === other.reference) ?? false
  )
  // It is a claim about the requests that wait to be confirmed here too: it waits for a view of the
  // owner, and the owner's visit that could not read the list of hosts shows none of them.
  const confirmationsRead = useConfirmations()?.hosts_known === true
  const noticeId = useId()
  const noticeComputers = useMemo(() => {
    if (computers === null || computers === 'unavailable') return null
    return new Map(computers.map((computer) => [
      computer.reference,
      { name: computer.name.trim().toLowerCase(), mark: markNote(computer, computers) }
    ]))
  }, [computers])
  const whereOf = (entry: HostedRow) => {
    const sessionId = entry.row.item.session_id
    const number = sessionId === null ? undefined : entry.numbers.get(sessionId)
    const session = number === undefined ? 'A session' : `Session ${number}`
    if (!several) return { text: sessionId === null ? 'This host' : session }
    const suffix = sessionId === null ? '' : ` · ${session}`
    const name = entry.host.name
    const reference = entry.host.reference ?? (latest?.host?.kind === 'paired' ? latest.host.reference : null)
    if (entry.row.kind !== 'notice' || !reference || !noticeComputers) return { text: name + suffix }
    const computer = noticeComputers.get(reference)
    const normalised = name.trim().toLowerCase()
    // Either list can arrive first. The connection owns the row while its name is in doubt.
    if (computer?.name !== normalised) {
      const repeated = hosted.some((other) => other.row.kind === 'notice' &&
        other.host.reference !== entry.host.reference && other.host.name.trim().toLowerCase() === normalised)
      if (!repeated) return { text: name + suffix }
      const text = 'A computer' + suffix
      return { text, label: text }
    }
    const mark = computer.mark
    if (!mark) return { text: name + suffix }
    return {
      text: `${name} ${mark}${suffix}`,
      label: <><bdi>{name}</bdi>{' '}<bdi className="pl-mark">{mark}</bdi>{suffix}</>
    }
  }
  // What a card, a line and the sheet say of one waiting item.
  const factsOf = (entry: HostedRow): CardFacts => {
    const sessionId = entry.row.item.session_id
    const number = sessionId === null ? undefined : entry.numbers.get(sessionId)
    return {
      entry,
      session: number === undefined ? 'A session' : `Session ${number}`,
      where: whereOf(entry).text,
      computer: entry.host.name,
      computerKey: entry.host.reference ?? inUseComputer,
      waitingMs: Math.max(0, nowMs - Number(entry.row.item.first_seen_ms))
    }
  }
  const closeSheet = useCallback(() => {
    setOpen(null)
  }, [])
  const opener = useRef<HTMLButtonElement | null>(null)
  const inbox = useRef<HTMLElement | null>(null)
  const reviewed = useRef<HTMLLIElement | null>(null)
  const focusWhenGone = useCallback((): HTMLElement | null => {
    const area = inbox.current
    if (opener.current?.isConnected) return area
    // The same item can change between a card and a compact line while the sheet is open.
    const item = reviewed.current
    const first = item?.isConnected
      ? item.querySelector<HTMLElement>('[data-review]')
      : content.current?.querySelector<HTMLElement>('[data-testid="needs-you-list"] [data-review]') ??
        content.current?.querySelector<HTMLElement>('.m-filter[aria-pressed="true"]')
    if (!first || !area) return area
    const row = first.getBoundingClientRect()
    const frame = area.getBoundingClientRect()
    return row.top < frame.top || row.bottom > frame.bottom ? area : first
  }, [])
  const answered = useCallback(() => {
    again()
  }, [again])
  const openKept = useCallback(() => {
    setKeptOpen(true)
  }, [])
  const closeKept = useCallback(() => {
    setKeptOpen(false)
  }, [])
  const openCurrentSession = useCallback((sessionId: string) => {
    onOpenSession({ sessionId, visitComputerKey: null })
  }, [onOpenSession])
  // A successful choice refreshes the other computers even if the person has since left this tab.
  const selectHost = useCallback(
    async (reference: string) => {
      const selected = await port.hostsUse(reference)
      seeOthersAgain()
      return selected
    },
    [port, seeOthersAgain]
  )

  // A refresh can replace a card during a visit. A change of place, including Settings, cancels it.
  const pendingVisit = useRef<AgentVisit | null>(null)
  useLayoutEffect(() => {
    return () => {
      pendingVisit.current = null
    }
  }, [place])

  const visitAgent = onVisitAgent === null ? null : (visit: AgentVisit) => {
    if (pendingVisit.current !== null || place.settings) return
    pendingVisit.current = visit
    const { facts, pane } = visit
    const { reference } = facts.entry.host
    void (async () => {
      try {
        const selected = reference === null ? port.connectionLatest() : await selectHost(reference)
        if (pendingVisit.current !== visit || selected === null || selected.host === null) return
        if (pane === 'chat' && !selected.connected) return
        const selectedReference = selected.host.kind === 'paired' ? selected.host.reference : null
        if (computerKey(selectedReference) !== facts.computerKey) return
        const current = port.connectionLatest()
        if (current !== null && current.revision > selected.revision) {
          if (!current.connected || !sameKey(keyOfState(current), keyOfState(selected))) return
        }
        onVisitAgent(visit)
      } catch (failure: unknown) {
        if (pendingVisit.current === visit) say(failureMessage(failure), 'danger')
      } finally {
        if (pendingVisit.current === visit) pendingVisit.current = null
      }
    })()
  }

  // A row of another host is answered or opened where that host's worker is, so the host is taken
  // into use first. A host that cannot be taken says why, and nothing opens.
  const takeIntoUse = useCallback(
    async (entry: HostedRow): Promise<Pick<SessionVisit, 'visitComputerKey'> | null> => {
      if (entry.host.reference === null) return { visitComputerKey: null }
      // The connection feed may still name the computer we just left.
      let visitComputerKey: string | undefined
      try {
        const { host } = await selectHost(entry.host.reference)
        if (host !== null) visitComputerKey = host.kind === 'local' ? THIS_COMPUTER : host.reference
      } catch (failure: unknown) {
        say(failureMessage(failure), 'danger')
        return null
      }
      return { visitComputerKey }
    },
    [selectHost, say]
  )
  const choose = useCallback(
    (entry: HostedRow, button: HTMLButtonElement) => {
      const row = button.closest('li')
      const area = button.closest<HTMLElement>('.m-main')
      void (async () => {
        const visit = await takeIntoUse(entry)
        if (visit === null) return
        if (entry.row.actionable || isQuietItem(entry.row.item)) {
          opener.current = button
          reviewed.current = row
          inbox.current = area
          setOpen(entry)
        } else if (entry.row.item.session_id) onOpenSession({ sessionId: entry.row.item.session_id, ...visit })
      })()
    },
    [takeIntoUse, onOpenSession]
  )
  const openTerminalOf = useCallback(
    (entry: HostedRow) => {
      void (async () => {
        const visit = await takeIntoUse(entry)
        if (visit === null) return
        const sessionId = entry.row.item.session_id
        if (sessionId && onOpenTerminal !== undefined) onOpenTerminal({ sessionId, ...visit })
      })()
    },
    [takeIntoUse, onOpenTerminal]
  )
  // The items that a press of Dismiss has sent away and that no answer has come for: a second press
  // on the same card while the first is out asks nothing more.
  const dismissing = useRef(new Set<string>())
  // A finished turn is sent away for this person only: the host leaves what a person acknowledged out
  // of their next read, so the card goes when that read comes, and never on a failed call. A card of
  // another computer is acknowledged on that computer, so it is taken into use first.
  const dismiss = useCallback(
    (entry: HostedRow) => {
      const { key, revision } = entry.row.item
      const held = `${entry.host.reference ?? 'in-use'}:${key}`
      if (dismissing.current.has(held)) return
      dismissing.current.add(held)
      void (async () => {
        try {
          if (!(await takeIntoUse(entry))) return
          const settled = await ask(() => port.attentionAcknowledge({ items: [{ key, revision }] }))
          // An item that moved on since this phone read it is not the one the person looked at.
          const stale = settled.value?.stale.includes(key) ?? false
          if (stale) {
            say('That changed since you saw it, so it was not dismissed. It is shown as it is now.', 'pending')
          } else {
            say(outcomeMessage('Dismissed', settled), outcomeTone(settled))
          }
          again()
        } catch (failure: unknown) {
          say(failureMessage(failure), 'danger')
        } finally {
          dismissing.current.delete(held)
        }
      })()
    },
    [port, say, takeIntoUse, again]
  )
  // The generic words for a host that could not be read give way to the row that says it better.
  const inUseOut =
    contacts.some((each) => each.host.reference === null) ||
    refusals.some((each) => each.host.reference === null) ||
    unreads.some((each) => each.host.reference === null)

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
            // The chosen chip selects; it does not act, so it has the tonal look and not the strong one.
            className={chosen === each.id ? 'm-filter nu-tonal' : 'm-filter'}
            style={{ minInlineSize: target, minBlockSize: target }}
            aria-pressed={chosen === each.id}
            onClick={() => {
              setChosen(each.id)
            }}
          >
            {each.label}
            {each.id === 'needs' && needsYou !== null && needsYou > 0 ? ` (${needsYou})` : ''}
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
          {waiting.map((entry, index) => {
            const facts = factsOf(entry)
            const review = (button: HTMLButtonElement) => {
              choose(entry, button)
            }
            // The first waiting item is the next thing to do: it is always a card, and its action is
            // the one strong control of the place.
            const first = index === 0
            if (entry.row.kind === 'agent_waiting' || isFinishedTurn(entry.row.item)) {
              return (
                <li key={`${entry.host.reference ?? 'in-use'}:${entry.row.item.key}`}>
                  {entry.row.kind === 'agent_waiting' ? (
                    <AgentWaitingCard
                      facts={facts}
                      minTarget={target}
                      primary={first}
                      // Under the chip 'Needs you' every card needs the person: the pill says nothing there.
                      pill={chosen === 'all'}
                      onVisit={visitAgent}
                    />
                  ) : (
                    <FinishedTurnCard
                      facts={facts}
                      minTarget={target}
                      primary={first}
                      onVisit={visitAgent}
                      onDismiss={() => {
                        dismiss(entry)
                      }}
                    />
                  )}
                </li>
              )
            }
            return (
              <li key={JSON.stringify([entry.host.reference, facts.computerKey, entry.row.item.key, entry.row.item.session_id])}>
                {decisions >= COMPACT_FROM && !first && !isQuietItem(entry.row.item) ? (
                  <NeedsYouLine facts={facts} minTarget={target} onReview={review} />
                ) : (
                  <NeedsYouCard facts={facts} minTarget={target} primary={first} onReview={review} />
                )}
              </li>
            )
          })}
        </ul>
      ) : chosen === 'needs' &&
        here !== null &&
        error === null &&
        everyInboxHeld &&
        confirmationsRead &&
        !showContacts &&
        !showRefusals &&
        !showUnreads &&
        rest.length === 0 ? (
        // Beside a computer that cannot be read, that refused or that has not been read yet, and under
        // the banner of a failed read, "nothing needs you" would say more than this phone knows.
        <NothingWaits onOpenSessions={onOpenSessions} />
      ) : null}

      {chosen === 'needs' && here !== null && !inUseOutOfContact ? (
        <WorkingList sessions={workingNow} minTarget={target} onOpen={openCurrentSession} />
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

      {showUnreads ? (
        <ul className="m-list" data-testid="inbox-unreads">
          {unreads.map((each) => (
            <li key={each.host.reference ?? 'in-use'}>
              <div
                className="m-row"
                data-tone="muted"
                data-kind="unread"
                data-host={each.host.name}
                data-testid="inbox-unread"
                style={{ minBlockSize: target }}
              >
                <span className="m-row-title">{each.words.title}</span>
                {each.words.detail === null ? null : <span className="m-row-detail">{each.words.detail}</span>}
              </div>
            </li>
          ))}
        </ul>
      ) : null}

      {rest.length === 0 &&
      waiting.length === 0 &&
      !showContacts &&
      !showRefusals &&
      !showUnreads &&
      (chosen === 'all' || here === null) ? (
        <p className="m-empty">{here !== null ? emptyMessage('all') : 'Reading the inbox…'}</p>
      ) : rest.length > 0 ? (
        <ul className="m-list">
          {rest.map((entry, index) => {
            const where = whereOf(entry)
            const whereId = where.label ? `${noticeId}-${index}` : undefined
            return (
              <li key={`${entry.host.reference ?? 'in-use'}:${entry.row.item.key}`}>
                <button
                  type="button"
                  className="m-row"
                  data-tone={entry.row.tone}
                  data-kind={entry.row.kind}
                  data-attention={entry.row.item.key}
                  data-host={entry.host.name}
                  style={{ minBlockSize: target }}
                  aria-label={`${entry.row.announcement} ${where.text}.`}
                  onClick={(event) => {
                    choose(entry, event.currentTarget)
                  }}
                >
                  <span className="m-row-head">
                    <span className="m-row-kind">{entry.row.label}</span>
                    <span className="m-row-where" id={whereId}>{where.label ?? where.text}</span>
                  </span>
                  <span className="m-row-title">{entry.row.title}</span>
                  <span className="m-row-detail">{entry.row.detail}</span>
                </button>
                {entry.row.kind === 'notice' && entry.row.item.session_id && onOpenTerminal !== undefined ? (
                  // A notice that a program or a hook raised: the host's own words, and the way to the
                  // terminal where the program is waiting, on the computer that raised it.
                  <Button
                    tone="quiet"
                    aria-describedby={whereId}
                    onClick={() => {
                      openTerminalOf(entry)
                    }}
                  >
                    Open terminal
                  </Button>
                ) : null}
              </li>
            )
          })}
        </ul>
      ) : null}

      <FollowedAnswers computer={inUseComputer} connected={latest?.connected ?? null} />

      <AnswerSheet
        facts={open === null ? null : factsOf(open)}
        book={book}
        returnTo={opener}
        returnWithin={inbox}
        focusWhenGone={focusWhenGone}
        onClose={closeSheet}
        onAnswered={answered}
        onOpenSession={openCurrentSession}
        onOpenTerminal={
          onOpenTerminal === undefined ? undefined : (sessionId) => onOpenTerminal({ sessionId, visitComputerKey: null })
        }
      />

      <Sheet open={keptOpen} title="Answers kept on this device" closeLabel="Close kept answers" onClose={closeKept}>
        <KeptAnswers sends={sends} />
      </Sheet>
    </div>
  )
}

