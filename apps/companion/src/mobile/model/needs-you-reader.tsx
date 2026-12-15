/**
 * The one reader of what waits for the person.
 *
 * The shell holds it above the tab switch, so the bar's badge and the place 'Needs you' show one
 * number at every moment: in every place, in a session and with the settings open. It reads the host
 * in use and the sessions' numbers on one cadence, follows the other paired computers' inboxes
 * (`useOtherHosts`), and gives both users the same read. The place draws from it and does not read
 * the host itself, so a second cadence never starts.
 *
 * What a read holds is kept only under the key of the connection's latest state at the moment it
 * completes, and it is shown only while the host and its epoch still hold.
 */

import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode
} from 'react'

import type { AttentionReadResult } from '@kalareach/protocol'

import { readOnCadence } from '../../app/cadence'
import { useApp } from '../../app/state'
import { triggerKey } from '../../host/connection-feed'
import {
  failureCode,
  failureMessage,
  holdsFor,
  keyOfState,
  READ_SUPERSEDED,
  sameKey,
  watch,
  type ConnectionState,
  type ReadKey,
  type Watch
} from '../../host/port'
import {
  actionableItems,
  ATTENTION_READ_CADENCE_MS,
  count,
  isFinishedTurn,
  readWholeInbox
} from '../../model/attention'
import { applicationName } from '../../model/describe'
import { useConfirmations } from '../../pairing/Confirmations'
import type { WorkingSession } from '../needs-you/cards'
import { useFresh } from '../places/reach'
import { ask } from './call'
import { useWaitingInvitationKeys, useWaitingInvitations } from './held'
import { OtherHostsContext, useReadOtherHosts, type OtherHosts } from './hosts-inbox'

/** The largest page of the inbox one read asks for. */
const PAGE_ITEMS = '200'

/** No session numbers: a row then says "A session". */
const NO_NUMBERS: ReadonlyMap<string, string> = new Map()

/** No session is known to be busy. */
const NO_WORKING: readonly WorkingSession[] = []

interface ReadScope {
  readonly key: ReadKey
  readonly access: string
  readonly boundToLink: boolean
}

/** What the host in use said of its inbox, and when this device read it. */
export interface HeldInbox extends ReadScope {
  readonly result: AttentionReadResult
  readonly atMs: number
}

/** What the reader holds. */
export interface NeedsYouRead {
  /** The inbox of the host in use while it holds for the connection's latest state; null before. */
  readonly here: HeldInbox | null
  /** Each session's display number, by its identifier, as the host in use listed them. */
  readonly numbered: ReadonlyMap<string, string>
  /** The sessions of the host in use that an agent is busy in. */
  readonly working: readonly WorkingSession[]
  /** Why the host in use could not be read, or null. */
  readonly error: string | null
  /** This device's clock as of the last read. */
  readonly nowMs: number
  /** Moves the clock to now, for a deadline that passed between two reads. */
  readonly tick: () => void
  /** The other paired computers, as the connection's state and their own reads say. */
  readonly others: OtherHosts
  /** Reads the host in use again now, as after an answer. */
  readonly again: () => void
  /** Every item that a person can act on, across the host in use and the other computers. */
  readonly actionable: number
  /**
   * Identities for the speaker only. An unread reply can interrupt a comparison without
   * resolving the items. These identities never supply a card, a control or a count.
   */
  readonly waitingKeys: readonly string[] | null
}

const Reader = createContext<NeedsYouRead | null>(null)

// A wait can end and return on a later page while the cursor stays valid. Keep the last copy
// of each card in this host's read. Revisions can be opaque and a session can have several turns.
function currentAgentCards(inbox: AttentionReadResult): AttentionReadResult {
  const seen = new Set<string>()
  const stale = new Set<number>()
  for (let index = inbox.items.length - 1; index >= 0; index -= 1) {
    const item = inbox.items[index]
    if (item.rule !== 'attention.agent_waiting' && !isFinishedTurn(item)) continue
    if (seen.has(item.key)) stale.add(index)
    seen.add(item.key)
  }
  if (stale.size === 0) return inbox
  return { ...inbox, items: inbox.items.filter((_, index) => !stale.has(index)) }
}

// A normal reconnect can keep the same epoch. A different environment or set of rights cannot
// use an earlier read. Native code binds an organisation's sign-in to the installed link.
function accessOf(state: ConnectionState): string {
  return JSON.stringify([state.host, state.environment_id, state.paired, state.organisation, state.rights])
}

function stillCurrent(read: ReadScope, state: ConnectionState): boolean {
  if (!holdsFor(read.key, state) || state.contact.state === 'refused') return false
  if (read.boundToLink || state.contact.state === 'unread') {
    if (!state.connected || read.key.link !== state.link) return false
  }
  return !state.connected || read.access === accessOf(state)
}

// Keep only the last identities of a temporarily unread computer for speech. A successful
// empty answer clears them. A refusal or a forgotten computer ends the comparison.
function useAlertKeys(here: HeldInbox | null, others: OtherHosts): readonly string[] | null {
  const snapshot = useMemo(() => {
    const { latest, hosts, contacts } = others
    if (latest === null) return null
    const active = latest.host?.kind === 'paired' ? latest.host.reference : null
    const byHost = new Map<string | null, string[]>()
    // A new wait can reuse the same key. Its revision changes, even between two polls.
    const record = (host: string | null, inbox: AttentionReadResult) => {
      byHost.set(host, actionableItems(inbox).map((item) =>
        JSON.stringify([host, item.key, item.rule === 'attention.agent_waiting' ? item.revision : null])
      ))
    }
    if (here !== null) record(active, here.result)
    else if (!latest.connected || latest.contact.state !== 'unread') return null
    for (const visit of hosts ?? []) {
      if (visit.result !== null) record(visit.reference, visit.result)
    }
    // Contact can recover before the visit returns its rows.
    const missing = contacts
      .filter(({ contact }) => contact.state === 'unread' || contact.state === 'in_contact')
      .map(({ reference }) => reference)
    return { scope: triggerKey(latest), active, byHost, missing }
  }, [here, others])

  const [last, setLast] = useState<{
    snapshot: typeof snapshot
    keys: ReadonlyMap<string | null, string[]>
  }>({ snapshot: null, keys: new Map() })
  if (last.snapshot !== snapshot) {
    const keys = new Map(snapshot?.byHost)
    if (snapshot !== null && last.snapshot?.scope === snapshot.scope) {
      for (const host of [snapshot.active, ...snapshot.missing]) {
        const previous = last.keys.get(host)
        if (!keys.has(host) && previous !== undefined) keys.set(host, previous)
      }
    }
    setLast({ snapshot, keys })
  }
  return useMemo(() => {
    if (last.snapshot === null || !last.keys.has(last.snapshot.active)) return null
    return [...last.keys.values()].flat()
  }, [last])
}

/** Reads what waits, on one cadence, for as long as it is mounted. */
function useRead(): NeedsYouRead {
  const { port } = useApp()
  // What the host in use said, under the key the owner said it holds under: a read is stored only
  // while that is the key of the connection's latest state, and shown while the host and its epoch
  // still hold.
  const [inbox, setInbox] = useState<HeldInbox | null>(null)
  const [error, setError] = useState<string | null>(null)
  // Each session's display number, and the sessions an agent is busy in, under a key of their own: a
  // failed or differently keyed read of them leaves the inbox as it is.
  const [numbers, setNumbers] = useState<ReadScope & {
    readonly named: ReadonlyMap<string, string>
    /** The sessions whose summary says that an agent is busy. */
    readonly working: readonly WorkingSession[]
    readonly workingAt: number | null
  } | null>(null)
  const [nowMs, setNowMs] = useState(() => Date.now())
  const { latest, hosts: visits, contacts, again: seeOthersAgain } = useReadOtherHosts()
  const hosts = useMemo(() => {
    if (visits === null) return null
    return visits.map((visit) => {
      if (visit.result === null) return visit
      const result = currentAgentCards(visit.result)
      return result === visit.result ? visit : { ...visit, result }
    })
  }, [visits])
  const others = useMemo<OtherHosts>(
    () => ({ latest, hosts, contacts, again: seeOthersAgain }),
    [latest, hosts, contacts, seeOthersAgain]
  )

  // Every read of the inbox, on opening, on the cadence, when the connection changes and after an
  // answer, goes through one cadence under one watch: one read at a time, only the newest read's
  // answer shown, and none once the reader is gone.
  const reads = useRef<Watch | null>(null)
  const nudge = useRef<() => void>(() => undefined)

  // One read of the inbox and of the numbers. A dropped read (superseded, or under another key) says
  // so, and the next read waits for the cadence, a connection change or one more attempt.
  const readOnce = useCallback(
    (current: () => boolean): Promise<boolean> => {
      const started = port.connectionLatest()
      const scopeOf = (key: ReadKey): ReadScope | null => {
        const now = port.connectionLatest()
        if (now === null || !sameKey(key, keyOfState(now))) return null
        if (started === null || triggerKey(started) !== triggerKey(now)) return null
        return { key, access: accessOf(now), boundToLink: now.organisation || now.contact.state === 'unread' }
      }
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
          const scope = scopeOf(answer.key)
          if (scope === null) return true
          setInbox({ ...scope, result: currentAgentCards(answer.value), atMs: Date.now() })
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
      // A slow reply can outlive the state it describes. Keep its numbers independently.
      const askedAt = Date.now()
      const numbersRead = ask(() => port.sessionNumbers()).then(
        (answer) => {
          if (!current()) return false
          const scope = scopeOf(answer.key)
          if (scope === null) {
            setNumbers(null)
            return true
          }
          const busy: WorkingSession[] = []
          for (const session of answer.value.sessions) {
            // "Working" is told only where the host's own summary says an agent is busy.
            if (session.application_state === 'agent_busy' && session.state !== 'closed') {
              busy.push({
                id: session.session_id,
                number: session.display_number,
                program: applicationName(session)
              })
            }
          }
          setNumbers({
            ...scope,
            named: new Map(answer.value.sessions.map((session) => [session.session_id, session.display_number])),
            working: busy,
            workingAt: busy.length > 0 ? askedAt : null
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
    nudge.current = cadence.now
    return () => {
      cadence.stop()
      reading.stop()
      if (reads.current === reading) reads.current = null
      nudge.current = () => undefined
    }
  }, [port, load])

  const again = useCallback(() => {
    nudge.current()
  }, [])
  const tick = useCallback(() => {
    setNowMs(Date.now())
  }, [])

  // The host in use's rows are those read under the host and epoch the connection holds now. A
  // refusal moves the epoch, so a host that refused shows none.
  const here = inbox !== null && latest !== null && stillCurrent(inbox, latest) ? inbox : null

  // A session-list or numbers failure can advance the epoch after the inbox has answered.
  // Revalidate on the existing cadence, once for the displaced read. Never re-key its controls.
  const displaced =
    latest?.connected && latest.contact.state === 'unread' && inbox !== null &&
    inbox.key.link === latest.link && inbox.access === accessOf(latest) && inbox.key.epoch !== latest.inbox_epoch
      ? inbox.key
      : null
  useEffect(() => {
    if (displaced !== null) nudge.current()
  }, [displaced])

  const listed = numbers !== null && latest !== null && stillCurrent(numbers, latest) ? numbers : null
  const numbered = listed?.named ?? NO_NUMBERS
  const fresh = useFresh(listed?.workingAt ?? null)
  const working = fresh && listed !== null ? listed.working : NO_WORKING

  const actionable = useMemo(() => {
    let total = here === null ? 0 : count(here.result).actionable
    for (const visit of hosts ?? []) {
      if (visit.result !== null) total += count(visit.result).actionable
    }
    return total
  }, [here, hosts])

  const waitingKeys = useAlertKeys(here, others)

  return useMemo(
    () => ({ here, numbered, working, error, nowMs, tick, others, again, actionable, waitingKeys }),
    [here, numbered, working, error, nowMs, tick, others, again, actionable, waitingKeys]
  )
}

/**
 * Holds the one reader of what waits for everything under it: the place 'Needs you', the bar's badge
 * and the two places that list the other computers.
 */
export function NeedsYouReader({ children }: { readonly children: ReactNode }): ReactNode {
  const read = useRead()
  return (
    <Reader.Provider value={read}>
      <OtherHostsContext.Provider value={read.others}>{children}</OtherHostsContext.Provider>
    </Reader.Provider>
  )
}

/** What the reader above holds. */
export function useNeedsYouRead(): NeedsYouRead {
  const read = useContext(Reader)
  if (read === null) throw new Error('what waits is read above this screen: a NeedsYouReader is missing')
  return read
}

/**
 * How many things need the person: every actionable item the inbox holds, plus the invitations and
 * the owed confirmations that stand above the list. The chip 'Needs you' and the bar's badge both
 * show this one number. Zero needs a complete owner view. Until visits finish or after a failed
 * refresh, return null in its place.
 */
export function useNeedsYouCount(): number | null {
  const { actionable } = useNeedsYouRead()
  const invitations = useWaitingInvitations()
  const owner = useConfirmations()
  const count = actionable + invitations + (owner?.requests.length ?? 0)
  return count === 0 && owner?.hosts_known !== true ? null : count
}

/** Confirmation notices speak for themselves. The badge still counts every request. */
export function useNeedsYouKeys(): readonly string[] | null {
  const { waitingKeys } = useNeedsYouRead()
  const invitations = useWaitingInvitationKeys()
  return useMemo(
    () => waitingKeys === null ? null : [...waitingKeys, ...invitations],
    [waitingKeys, invitations]
  )
}
