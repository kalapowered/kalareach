/**
 * The answers this phone sent that the host has not yet shown to have ended their request.
 *
 * An answer locks its request from the press. The lock goes when a read of the session no longer
 * lists the request, when the host says it took nothing, or, for an answer kept on this device, when
 * the person discards the kept copy. An answer whose outcome the host cannot state keeps its lock: it
 * may have arrived, and a second one must not follow it. The host's record of the action, where it
 * gave one, says later what became of it.
 *
 * The locks belong to the window's port, not to a screen: the place is left and the sheets close
 * while an answer is on its way, and a request answered a moment ago must still be locked when the
 * person comes back to it. A request is named by its computer, its kind and its identifier, so two
 * computers that happen to number a request alike never share a lock, and a computer that is removed
 * from the phone takes its locks with it. Each press makes an attempt with a mark of its own, and
 * what an older attempt finds out never changes the lock of a newer one.
 */

import { useEffect, useSyncExternalStore } from 'react'

import { useApp } from '../../app/state'
import type { HostPort, KeptAnswerList } from '../../host/port'
import { ask } from '../model/call'

/** What a lock is for: an approval, a question, or the send of an answer kept on this device. */
export type LockKind = 'approval' | 'question' | 'kept'

/**
 * Where an answer stands. `sending`: on its way, or with the host and not done. `unsure`: the host
 * cannot say what became of it. `taken`: the host took it, and a read of the session has not yet
 * stopped listing the request. `kept`: a copy is kept on this device, and the host has not been told.
 * `refused` and `discarded` hold nothing: the request can be answered, and the state says why.
 */
export type LockState = 'sending' | 'unsure' | 'taken' | 'kept' | 'refused' | 'discarded'

/** The states that keep the decisions still. */
const LOCKING: ReadonlySet<LockState> = new Set(['sending', 'unsure', 'taken', 'kept'])

/** The key of the host on this computer, which has no reference of its own. */
export const THIS_COMPUTER = 'this-computer'

/** The key of a computer, from the reference the host list gives it; null is the host on this computer. */
export function computerKey(reference: string | null): string {
  return reference ?? THIS_COMPUTER
}

/**
 * A lock. `where` names the computer that holds the request; for the send of a kept answer, which
 * names its session and no computer, it names that session, which belongs to one computer.
 */
interface Lock {
  readonly kind: LockKind
  readonly where: string
  readonly session: string
  readonly id: string
  readonly state: LockState
  /** The action whose record the lock follows, once the host has named one. */
  readonly action: string | null
  /** The mark of the press that made the lock. */
  readonly attempt: number
}

/** An answer whose action the host holds a record of. */
export interface FollowedLock {
  readonly kind: LockKind
  readonly where: string
  readonly session: string
  readonly id: string
  readonly action: string
}

function keyOf(kind: LockKind, where: string, id: string): string {
  return `${where}|${kind}|${id}`
}

/** The lock of a kept answer that a list of kept answers is read against. */
export interface KeptAsk {
  readonly session: string
  readonly id: string
  readonly attempt: number
}

/**
 * The kept answers whose copy is gone from a list of the device's kept answers. A list that is
 * partial (some entries could not be read) says nothing of the entries it lacks, so it frees none.
 */
export function freedByKeptList(asked: readonly KeptAsk[], list: KeptAnswerList): readonly KeptAsk[] {
  if (list.unreadable > 0) return []
  const still = new Set(list.answers.map((each) => `${each.session_id}|${each.question_id}`))
  return asked.filter((each) => !still.has(`${each.session}|${each.id}`))
}

/** The locks of one window. */
export class LockBook {
  #held: ReadonlyMap<string, Lock> = new Map()
  #attempts = 0
  readonly #listeners = new Set<() => void>()

  readonly subscribe = (listener: () => void): (() => void) => {
    this.#listeners.add(listener)
    return () => {
      this.#listeners.delete(listener)
    }
  }

  readonly snapshot = (): ReadonlyMap<string, Lock> => this.#held

  #replace(next: ReadonlyMap<string, Lock>): void {
    this.#held = next
    for (const listener of this.#listeners) listener()
  }

  /** The lock, when it is of the attempt named, or of any when none is named. */
  #of(kind: LockKind, where: string, id: string, attempt?: number): Lock | undefined {
    const held = this.#held.get(keyOf(kind, where, id))
    return held !== undefined && (attempt === undefined || held.attempt === attempt) ? held : undefined
  }

  #set(held: Lock, change: Partial<Lock>): void {
    this.#replace(new Map(this.#held).set(keyOf(held.kind, held.where, held.id), { ...held, ...change }))
  }

  /** Whether the decisions of the request stand still. */
  has(kind: LockKind, where: string, id: string): boolean {
    const state = this.#held.get(keyOf(kind, where, id))?.state
    return state !== undefined && LOCKING.has(state)
  }

  /** How the answer to the request stands, or null while nothing is known of it. */
  stateOf(kind: LockKind, where: string, id: string): LockState | null {
    return this.#held.get(keyOf(kind, where, id))?.state ?? null
  }

  /** An answer to the request is sent now; the mark it returns names this press. */
  lock(kind: LockKind, where: string, session: string, id: string): number {
    this.#attempts += 1
    const attempt = this.#attempts
    this.#replace(
      new Map(this.#held).set(keyOf(kind, where, id), {
        kind,
        where,
        session,
        id,
        state: 'sending',
        action: null,
        attempt
      })
    )
    return attempt
  }

  /** The request needs no lock and no word: the host ended it, or the answer was never sent. */
  unlock(kind: LockKind, where: string, id: string, attempt?: number): void {
    if (this.#of(kind, where, id, attempt) === undefined) return
    const next = new Map(this.#held)
    next.delete(keyOf(kind, where, id))
    this.#replace(next)
  }

  /** What became of an answer that is locked: it is kept here, or taken, or the host cannot say. */
  settled(
    kind: LockKind,
    where: string,
    id: string,
    how: 'taken' | 'unsure' | 'kept',
    attempt?: number,
    action?: string
  ): void {
    const held = this.#of(kind, where, id, attempt)
    if (held !== undefined) this.#set(held, { state: how, action: action ?? held.action })
  }

  /** The host did not take the answer: the request can be answered again, and says why. */
  refused(kind: LockKind, where: string, id: string, attempt?: number): void {
    const held = this.#of(kind, where, id, attempt)
    if (held !== undefined) this.#set(held, { state: 'refused' })
  }

  /** The host holds the answer and has not finished with it: the lock follows what its record says. */
  follow(kind: LockKind, where: string, id: string, action: string, attempt?: number): void {
    const held = this.#of(kind, where, id, attempt)
    if (held?.state === 'sending') this.#set(held, { action })
  }

  /** Whether the lock still waits on this action's record. */
  follows(kind: LockKind, where: string, id: string, action: string): boolean {
    const held = this.#held.get(keyOf(kind, where, id))
    return (held?.state === 'sending' || held?.state === 'unsure') && held.action === action
  }

  /** The answers whose record can be read. */
  following(): readonly FollowedLock[] {
    const found: FollowedLock[] = []
    for (const held of this.#held.values()) {
      if ((held.state === 'sending' || held.state === 'unsure') && held.action !== null) {
        found.push({ ...held, action: held.action })
      }
    }
    return found
  }

  /** A read of the requests of one kind in a session: what it no longer lists is no longer locked. */
  drop(kind: LockKind, where: string, session: string, listed: readonly string[]): void {
    let next: Map<string, Lock> | null = null
    for (const [key, held] of this.#held) {
      if (held.kind !== kind || held.where !== where || held.session !== session || listed.includes(held.id)) {
        continue
      }
      next ??= new Map(this.#held)
      next.delete(key)
    }
    if (next !== null) this.#replace(next)
  }

  /** The computers that are paired with this phone no longer include some: their locks go. */
  keepOnly(computers: ReadonlySet<string>): void {
    let next: Map<string, Lock> | null = null
    for (const [key, held] of this.#held) {
      if (held.kind === 'kept' || computers.has(held.where)) continue
      next ??= new Map(this.#held)
      next.delete(key)
    }
    if (next !== null) this.#replace(next)
  }

  /** The questions whose answer is kept on this device, by session, question and attempt. */
  keptQuestions(): readonly KeptAsk[] {
    return [...this.#held.values()]
      .filter((each) => each.kind === 'question' && each.state === 'kept')
      .map((each) => ({ session: each.session, id: each.id, attempt: each.attempt }))
  }

  /** The kept copy of a question is gone: its request can be answered again, and says why. */
  freeKept(session: string, id: string, attempt: number): void {
    for (const held of this.#held.values()) {
      if (
        held.kind === 'question' &&
        held.state === 'kept' &&
        held.session === session &&
        held.id === id &&
        held.attempt === attempt
      ) {
        this.#set(held, { state: 'discarded' })
      }
    }
  }

  /** The kept answer of a question was sent and the host took it: the request stays locked as taken. */
  keptSent(session: string, id: string): void {
    for (const held of this.#held.values()) {
      if (held.kind === 'question' && held.state === 'kept' && held.session === session && held.id === id) {
        this.#set(held, { state: 'taken' })
      }
    }
  }

  /**
   * The send of a kept answer ended with nothing known of what became of it. Nothing says the host
   * took it, so its request stays locked as unsure, and the send stays held as unsure too, until a
   * read of the kept answers that begins after this one has checked the session.
   */
  keptUnsure(session: string, id: string): void {
    for (const held of this.#held.values()) {
      if (held.session !== session || held.id !== id) continue
      if (held.kind === 'question' && held.state === 'kept') this.#set(held, { state: 'unsure' })
      if (held.kind === 'kept' && held.state === 'sending') this.#set(held, { state: 'unsure' })
    }
  }

  /** The sends of kept answers whose outcome is unknown and that no read has freed since. */
  unsureSends(): readonly { readonly session: string; readonly id: string }[] {
    return [...this.#held.values()]
      .filter((each) => each.kind === 'kept' && each.state === 'unsure')
      .map((each) => ({ session: each.session, id: each.id }))
  }
}

const books = new WeakMap<HostPort, LockBook>()

/** The locks of the window that holds this port. */
function bookOf(port: HostPort): LockBook {
  const held = books.get(port)
  if (held !== undefined) return held
  const made = new LockBook()
  books.set(port, made)
  return made
}

/** The window's locks, drawn again whenever one changes. */
export function useLockBook(): LockBook {
  const { port } = useApp()
  const book = bookOf(port)
  useSyncExternalStore(book.subscribe, book.snapshot)
  return book
}

/**
 * An answer kept on this device holds its question's lock until the person discards the kept copy.
 * The list of kept answers is the device's, whatever computer each was given to, and names each
 * answer's session: a lock is compared with the copy of its own session and question. A list that
 * failed or is partial frees nothing, and a read frees only the lock of the attempt it was made for.
 * The list is read again whenever one is kept, sent or discarded, and when the place opens.
 */
export function useKeptAnswerLocks(book: LockBook): void {
  const { port, keptVersion } = useApp()
  useEffect(() => {
    const asked = book.keptQuestions()
    if (asked.length === 0) return undefined
    let current = true
    ask(() => port.questionKept()).then(
      (list) => {
        if (!current) return
        for (const each of freedByKeptList(asked, list)) book.freeKept(each.session, each.id, each.attempt)
      },
      () => undefined
    )
    return () => {
      current = false
    }
  }, [book, port, keptVersion])
}
