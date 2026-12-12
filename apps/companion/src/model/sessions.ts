/**
 * What the application holds for each session, kept apart from every other session.
 *
 * A person moves between the conversation and the terminal, and between one session and another.
 * None of that is a reason to lose a draft, a position or a pending action, and none of it is a
 * reason for one session's state to appear under another's name. Both follow from the same rule:
 * state belongs to a session identity, not to whichever view happens to be mounted.
 *
 * This is the store behind that rule. It is deliberately small: a map keyed by session, a listener
 * list, and the two reads React needs to subscribe to it.
 */

import type {
  AgentBindingState,
  AgentInstanceSummary,
  InstanceCapabilityRecord,
  PendingResource
} from '@kalareach/protocol'

import type { TerminalPlace } from '../host/port'
import type { WithheldCount } from './agent'
import { emptyConversation, type ConversationState } from './conversation'
import { emptyOutput, type OutputWindow } from './output'
import { emptyRecording, type Recording } from './recording'
import type { TerminalCommandsRead } from './terminal-commands'
import { unresolved, type Submission } from './receipts'

/**
 * What the session's own worker last said about its agent.
 *
 * Every field is null or empty until it has been read: a fact nobody has told this device is not a
 * fact it guesses.
 */
export interface AgentReading {
  /** The session's live instances, or null before the first read. */
  readonly instances: readonly AgentInstanceSummary[] | null
  /** Every request the session's broker is arbitrating. */
  readonly resources: readonly PendingResource[]
  /** The instance the composer speaks to, when one is live. */
  readonly instance: string | null
  /** That instance's binding, as its newest read reported it. */
  readonly binding: AgentBindingState | null
  /** That instance's capability records, or null before they have been read. */
  readonly capabilities: ReadonlyMap<string, InstanceCapabilityRecord> | null
  /** What that instance's agent says of its own terminal commands, or null before it was read. */
  readonly terminalCommands: TerminalCommandsRead | null
  /** Where each instance's history continues: the next entry to read. */
  readonly nextNode: ReadonlyMap<string, string>
  /** How many entries the host's filter withheld from this device, instance by instance. */
  readonly withheld: ReadonlyMap<string, WithheldCount>
  /** Whether a read found that entries it asked for were no longer retained. */
  readonly gap: boolean
  /**
   * The instances this device stopped reading because another took their place or they ended.
   *
   * An instance's history goes with it, so what it wrote after the last read of it here is not
   * shown, and the conversation says so rather than implying it saw everything.
   */
  readonly unfinished: ReadonlySet<string>
}

/** Nothing read yet. */
export function unreadAgent(): AgentReading {
  return {
    instances: null,
    resources: [],
    instance: null,
    binding: null,
    capabilities: null,
    terminalCommands: null,
    nextNode: new Map(),
    withheld: new Map(),
    gap: false,
    unfinished: new Set()
  }
}

/** Everything one session's views share. */
export interface SessionState {
  /** The document, its window and where the reader is. */
  readonly conversation: ConversationState
  /** What the session's worker last said about its agent. */
  readonly agent: AgentReading
  /** The window over the session's retained output, and where the reader is in it. */
  readonly output: OutputWindow
  /** What the raw terminal view drew while it was open, for the recording export. */
  readonly recording: Recording
  /** Where the raw terminal view's window was when the pane was left; kept with the tab. */
  readonly terminal: TerminalPlace | null
  /** What this device has sent, and what became of it. */
  readonly submissions: readonly Submission[]
  /** Images the person explicitly imported, by URL. */
  readonly images: ReadonlyMap<string, string>
  /** True once a snapshot has been folded in, so a view knows the difference from empty. */
  readonly loaded: boolean
}

/** The state of a session nothing has happened in yet. */
export function emptySessionState(): SessionState {
  return {
    conversation: emptyConversation(),
    agent: unreadAgent(),
    output: emptyOutput(),
    recording: emptyRecording(),
    terminal: null,
    submissions: [],
    images: new Map(),
    loaded: false
  }
}

const NO_SUBMISSIONS: readonly Submission[] = []

/** The sessions this window is holding state for. */
export class SessionStates {
  #states = new Map<string, SessionState>()
  #forgotten = new Map<string, number>()
  #listeners = new Set<() => void>()

  /**
   * How many times the session was forgotten. A view that began before the last time has no right
   * to write what it ends with: the tab it belonged to is gone, whatever the state still holds.
   */
  forgotten(sessionId: string): number {
    return this.#forgotten.get(sessionId) ?? 0
  }

  /** Reads one session's state, creating it the first time it is asked for. */
  get(sessionId: string): SessionState {
    const held = this.#states.get(sessionId)
    if (held) return held
    const fresh = emptySessionState()
    this.#states.set(sessionId, fresh)
    return fresh
  }

  /** What this device has sent to a session, which is nothing for one this window holds no state for; it makes no state. */
  submissionsOf(sessionId: string): readonly Submission[] {
    return this.#states.get(sessionId)?.submissions ?? NO_SUBMISSIONS
  }

  /** Takes away the row that the record `holdId` was written for, once the person removed the record. */
  dropHoldRow(sessionId: string, holdId: string): void {
    const held = this.#states.get(sessionId)
    if (held === undefined || !held.submissions.some((each) => each.holdId === holdId)) return
    this.#states.set(sessionId, { ...held, submissions: held.submissions.filter((each) => each.holdId !== holdId) })
    for (const listener of this.#listeners) listener()
  }

  /**
   * Replaces one session's state.
   *
   * The update is given the session's own state and nothing else, so an update written for one
   * session cannot reach another's.
   */
  update(sessionId: string, change: (current: SessionState) => SessionState): void {
    const current = this.get(sessionId)
    const next = change(current)
    if (next === current) return
    this.#states.set(sessionId, next)
    for (const listener of this.#listeners) listener()
  }

  /**
   * Forgets a session, for a tab the person closed.
   *
   * What has no outcome yet is not forgotten: a request still on its way to the host, a prompt it
   * has accepted, and one whose outcome nobody knows are all held, so that closing the tab and
   * opening the session again does not lift the hold on sending a prompt twice, an answer that
   * arrives after the tab is gone has the entry it belongs to, and the host's record of the action
   * is still read. What is held is held for those alone: a view that began before the tab closed
   * may not write to it afterwards (`forgotten`).
   */
  forget(sessionId: string): void {
    this.#forgotten.set(sessionId, this.forgotten(sessionId) + 1)
    const held = this.#states.get(sessionId)
    if (held === undefined) return
    const owed = unresolved(held.submissions)
    if (owed.length === 0) this.#states.delete(sessionId)
    else this.#states.set(sessionId, { ...emptySessionState(), submissions: owed })
    for (const listener of this.#listeners) listener()
  }

  /** Subscribes to every change; the returned function unsubscribes. */
  subscribe(listener: () => void): () => void {
    this.#listeners.add(listener)
    return () => {
      this.#listeners.delete(listener)
    }
  }

  /** How many sessions are held, which a test reads to see that nothing leaked. */
  get size(): number {
    return this.#states.size
  }
}

/**
 * Whether an event belongs to a session.
 *
 * The host names a stream after the session it belongs to, so a view showing one session ignores
 * another's events by asking this rather than by assuming every event is its own. An event with no
 * stream is the connection's own and belongs to no session.
 */
export function eventIsFor(streamId: string, sessionId: string): boolean {
  return streamId.length > 0 && streamId.includes(sessionId)
}
