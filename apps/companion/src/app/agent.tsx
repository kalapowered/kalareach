/**
 * Keeps one session's agent read while a view of it is open.
 *
 * The session's own worker is the one source: which instance is live, what it can do now, the
 * requests it is waiting on a person for, and its semantic history. The history is an ordered log
 * with a number on every entry, and the host announces nothing when an entry is added, so the view
 * reads it again while it is shown, each time from the entry after the last one it holds. While an
 * instance runs, nothing falls between two reads, and nothing is read twice: an entry keeps its
 * identity, and a copy carrying more of its text than the one held replaces it. An instance's
 * history goes with it when it ends, so what it wrote after the last read is not read, and the
 * session's store records that instance as unfinished.
 *
 * What is read goes into the session's own store, so the conversation and the terminal, and a
 * change of view, share it, and a read that answers after the view moved on changes nothing.
 */

import { useCallback, useEffect, useMemo, useRef, useState } from 'react'

import type { AgentCapabilitiesResult, AgentSnapshotResult, AgentSubject } from '@kalareach/protocol'

import { readOnCadence } from './cadence'
import { useApp, useSession } from './state'
import {
  failureCode,
  failureMessage,
  watch,
  type HostPort,
  type SessionAgents,
  type Watch
} from '../host/port'
import { ask } from '../mobile/model/call'
import {
  agentEntry,
  capabilityRecords,
  foldWithheld,
  liveInstance,
  subjectOf
} from '../model/agent'
import { applyNodes, type ConversationItem } from '../model/conversation'
import { readTerminalCommands, type TerminalCommandsRead } from '../model/terminal-commands'

/**
 * How long after one read of the agent the next one starts while a view of it is shown.
 *
 * The host announces no new entry, so this is how soon an entry the agent wrote reaches the page.
 */
export const AGENT_READ_CADENCE_MS = 1_500

/** The most parts of the history one read follows; the next read continues from where it stopped. */
const MAX_PARTS_PER_READ = 16

/**
 * Reads what the instance's agent says of its own terminal commands. A host that does not serve the read
 * (a worker of an earlier release) or does not allow this device it lists nothing; any other failure is
 * the read's failure, as for the reads beside it.
 */
async function terminalCommandsOf(
  port: HostPort,
  subject: AgentSubject,
  token: string | undefined,
  instance: string,
  revision: string
): Promise<TerminalCommandsRead | null> {
  try {
    const document = await port.agentTerminalCommands({ subject }, token)
    const reading = readTerminalCommands(document)
    return reading?.revision === revision ? { instance, reading } : null
  } catch (failure) {
    const code = failureCode(failure)
    if (code === 'UNKNOWN_METHOD' || code === 'PERMISSION_DENIED') return null
    throw failure
  }
}

/** What a view of the agent is told beyond what the session's store holds. */
export interface SessionAgentView {
  /** Why the newest read was refused, for this session, or null. */
  readonly unread: string | null
  /** Whether a read of this visit has answered, or failed. It is false while the opening is not open. */
  readonly answered: boolean
  /** A successful read survives a failed poll. A new opening or a return requires a fresh read. */
  readonly hasSuccessfulRead: boolean
  /** Whether the last successful read confirms the turn state for this visit since the last return. */
  readonly turnConfirmed: boolean
  /** Reads again now, as after an action the view took. */
  readonly refresh: () => void
}

/** Everything one read found. */
interface Read {
  readonly agents: SessionAgents
  readonly instance: string | null
  readonly facts: AgentCapabilitiesResult | null
  /** What this read found of the instance's terminal commands, or null if unavailable. */
  readonly terminal: TerminalCommandsRead | null
  /** Where the first part started. */
  readonly start: string | null
  readonly parts: readonly AgentSnapshotResult[]
  /** Where the next read starts. */
  readonly from: string | null
}

/**
 * The opening a view reads the agent under, when it has one.
 *
 * Every read carries the token, and reading goes on only while the host says the opening is open:
 * an opening that is over, refused or being taken up again reads nothing, and starts again, from
 * where the store left off, when it is open.
 */
export interface OpeningGate {
  /** The opening's token, or null before the screen has made one. */
  readonly token: string | null
  /** Whether the host says the opening is open. */
  readonly running: boolean
}

/** Keeps `sessionId`'s agent read while the calling view is mounted and the page is shown. */
export function useSessionAgent(
  sessionId: string,
  { cadenceMs = AGENT_READ_CADENCE_MS, gate }: { cadenceMs?: number; gate?: OpeningGate & { readonly accessCheck: number } } = {}
): SessionAgentView {
  const token = gate === undefined ? undefined : (gate.token ?? undefined)
  const waiting = gate !== undefined && (gate.token === null || !gate.running)
  const { port, sessions } = useApp()
  const { update } = useSession(sessionId)
  // This view of this session: a refusal read in an earlier visit to it is not shown on a return,
  // until a read in this visit says so again.
  // The opening is part of the visit: what an earlier opening's read was refused with is not this one's.
  // Each time the opening stops being open and is open again starts another visit: what an earlier read
  // was refused with is not shown again before a read of this one has answered.
  const accessCheck = gate?.accessCheck
  const visit = useMemo(() => ({ sessionId, token, waiting, accessCheck }), [sessionId, token, waiting, accessCheck])
  const [unread, setUnread] = useState<{ readonly visit: object; readonly words: string } | null>(
    null
  )
  // The visit whose first read has ended, in an answer or in a failure.
  const [answeredVisit, setAnsweredVisit] = useState<object | null>(null)
  const [turnVisit, setTurnVisit] = useState<object | null>(null)
  const again = useRef<() => void>(() => undefined)

  useEffect(() => {
    // Output can replace Chat while the session stays open. Withdraw the stored commands
    // and invalidate any pending list before the cadence starts the next read.
    let visibilityChanges = 0
    const visibilityChanged = () => {
      visibilityChanges += 1
      setTurnVisit(null)
      update((state) =>
        state.agent.terminalCommands === null
          ? state
          : { ...state, agent: { ...state.agent, terminalCommands: null } }
      )
    }
    document.addEventListener('visibilitychange', visibilityChanged)
    const stopVisibility = () => document.removeEventListener('visibilitychange', visibilityChanged)

    // An opening that is not open reads nothing; the effect runs again when it is.
    if (waiting) return stopVisibility
    let watching: Watch | null = null

    const once = async (): Promise<Read> => {
      const agents = await port.sessionAgents(sessionId, token)
      const live = liveInstance(agents.instances.instances)
      if (live === null) {
        return {
          agents,
          instance: null,
          facts: null,
          terminal: null,
          start: null,
          parts: [],
          from: null
        }
      }
      const instance = live.application_instance_id
      const subject = subjectOf(sessionId, instance)
      const facts = await port.agentCapabilities({ subject }, token)
      const known = sessions.get(sessionId).agent
      // A hold can change the list without changing the binding revision.
      const terminal = await terminalCommandsOf(port, subject, token, instance, facts.binding.binding_revision)
      const start = known.nextNode.get(instance) ?? null
      let from = start
      const parts: AgentSnapshotResult[] = []
      for (let part = 0; part < MAX_PARTS_PER_READ; part += 1) {
        const read = await port.agentSnapshot({ subject, from_node: from }, token)
        parts.push(read)
        if (read.continuation !== null) {
          from = read.continuation.from_node
          continue
        }
        const last = read.entries.at(-1)
        if (last === undefined) break
        // A part that found entries is read on from after the last of them, so that what it
        // counted as withheld beyond them is counted apart from what it withheld before them.
        from = String(BigInt(last.node) + 1n)
      }
      return { agents, instance, facts, terminal, start, parts, from }
    }

    const fold = (found: Read) => {
      update((state) => {
        const { agents, instance, facts, terminal, start, parts, from } = found
        // An instance this view was reading that is no longer the one it reads has taken what it
        // wrote since the last read with it.
        const previous = state.agent.instance
        const unfinished =
          previous !== null && previous !== instance
            ? new Set([...state.agent.unfinished, previous])
            : state.agent.unfinished
        if (instance === null || facts === null) {
          return {
            ...state,
            loaded: true,
            agent: {
              ...state.agent,
              instances: agents.instances.instances,
              resources: agents.resources,
              instance: null,
              binding: null,
              capabilities: null,
              terminalCommands: null,
              unfinished
            }
          }
        }
        const items: ConversationItem[] = parts.flatMap((part) =>
          part.entries.map((entry) => ({ source: 'entry' as const, ...agentEntry(instance, entry) }))
        )
        const nextNode = new Map(state.agent.nextNode)
        if (from !== null) nextNode.set(instance, from)
        const withheld = new Map(state.agent.withheld)
        withheld.set(instance, foldWithheld(withheld.get(instance), start, parts))
        return {
          ...state,
          loaded: true,
          conversation: items.length > 0 ? applyNodes(state.conversation, items) : state.conversation,
          agent: {
            instances: agents.instances.instances,
            resources: agents.resources,
            instance,
            // The newest read's: the snapshot is read after the capabilities.
            binding: parts.at(-1)?.binding ?? facts.binding,
            capabilities: capabilityRecords(facts.capabilities.records),
            terminalCommands: terminal,
            nextNode,
            withheld,
            gap: state.agent.gap || parts.some((part) => part.history_gap),
            unfinished
          }
        }
      })
    }

    // One read at a time, and each answer shown only while it is the newest and the view is open.
    const cadence = readOnCadence(() => {
      const current = watching?.read() ?? null
      if (current === null) return Promise.resolve()
      const changesAtStart = visibilityChanges
      return ask(once)
        .then((found) => {
          if (!current()) return
          // A snapshot from before the return can supply history, but cannot confirm a turn
          // or the commands.
          const fresh = changesAtStart === visibilityChanges
          fold(fresh ? found : { ...found, terminal: null })
          setTurnVisit(fresh ? visit : null)
          setUnread(null)
          setAnsweredVisit(visit)
        })
        .catch((failure: unknown) => {
          if (!current()) return
          setUnread({ visit, words: failureMessage(failure) })
          setAnsweredVisit(visit)
        })
    }, cadenceMs)

    watching = watch(
      [
        port.onConnection((state) => {
          if (state.connected) cadence.now()
        })
      ],
      cadence.now,
      (failure) => {
        setUnread({ visit, words: failureMessage(failure) })
      }
    )
    again.current = cadence.now
    const started = watching
    return () => {
      stopVisibility()
      cadence.stop()
      started.stop()
      again.current = () => undefined
    }
  }, [port, sessions, sessionId, visit, update, cadenceMs, token, waiting])

  const refresh = useCallback(() => {
    again.current()
  }, [])

  // An opening that is not open reads nothing and says nothing of reading: what it read stays shown.
  return {
    unread: !waiting && unread?.visit === visit ? unread.words : null,
    answered: !waiting && answeredVisit === visit,
    hasSuccessfulRead: !waiting && turnVisit === visit,
    turnConfirmed: !waiting && turnVisit === visit && unread?.visit !== visit,
    refresh
  }
}
