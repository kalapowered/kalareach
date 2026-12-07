/**
 * The answers this phone sent that the host has not yet shown to have ended their request.
 *
 * An answer locks its request from the press. The lock goes when a read of the session no longer
 * lists the request, when the host says it took nothing, or, for an answer kept on this device, when
 * the person discards the kept copy. An answer whose outcome the host cannot state keeps its lock: it
 * may have arrived, and a second one must not follow it.
 *
 * The locks belong to the window's port, not to a screen: the place is left and the sheets close
 * while an answer is on its way, and a request answered a moment ago must still be locked when the
 * person comes back to it. A request is named by its computer, its kind and its identifier, so two
 * computers that happen to number a request alike never share a lock, and a computer that is removed
 * from the phone takes its locks with it.
 */

import { useEffect, useSyncExternalStore } from 'react'

import { useApp } from '../../app/state'
import type { HostPort } from '../../host/port'
import { ask } from '../model/call'

/** What a lock is for: an approval, a question, or the send of an answer kept on this device. */
export type LockKind = 'approval' | 'question' | 'kept'

/**
 * Where an answer stands. `sending`: on its way, or with the host and not done. `unsure`: the host
 * cannot say what became of it. `taken`: the host took it, and a read of the session has not yet
 * stopped listing the request. `kept`: a copy is kept on this device, and the host has not been told.
 */
export type LockState = 'sending' | 'unsure' | 'taken' | 'kept'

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
  /** The action whose record the lock follows while the answer is on its way. */
  readonly action: string | null
}

/** An answer on its way whose action the host holds a record of. */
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

/** The locks of one window. */
export class LockBook {
  #held: ReadonlyMap<string, Lock> = new Map()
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

  has(kind: LockKind, where: string, id: string): boolean {
    return this.#held.has(keyOf(kind, where, id))
  }

  /** How the answer to the request stands, or null while it is not locked. */
  stateOf(kind: LockKind, where: string, id: string): LockState | null {
    return this.#held.get(keyOf(kind, where, id))?.state ?? null
  }

  /** An answer to the request is sent now. */
  lock(kind: LockKind, where: string, session: string, id: string): void {
    this.#replace(
      new Map(this.#held).set(keyOf(kind, where, id), { kind, where, session, id, state: 'sending', action: null })
    )
  }

  /** The host took nothing, or the answer is no longer held: the request can be answered again. */
  unlock(kind: LockKind, where: string, id: string): void {
    const key = keyOf(kind, where, id)
    if (!this.#held.has(key)) return
    const next = new Map(this.#held)
    next.delete(key)
    this.#replace(next)
  }

  /** What became of an answer that is locked: it is kept here, or taken, or the host cannot say. */
  settled(kind: LockKind, where: string, id: string, how: 'taken' | 'unsure' | 'kept'): void {
    const key = keyOf(kind, where, id)
    const held = this.#held.get(key)
    if (held === undefined) return
    this.#replace(new Map(this.#held).set(key, { ...held, state: how }))
  }

  /** The host has the answer and has not finished with it: the lock follows what its record says. */
  follow(kind: LockKind, where: string, id: string, action: string): void {
    const key = keyOf(kind, where, id)
    const held = this.#held.get(key)
    if (held?.state !== 'sending') return
    this.#replace(new Map(this.#held).set(key, { ...held, action }))
  }

  /** Whether the lock still follows this action's record. */
  follows(kind: LockKind, where: string, id: string, action: string): boolean {
    const held = this.#held.get(keyOf(kind, where, id))
    return held?.state === 'sending' && held.action === action
  }

  /** The answers on their way whose record can be read. */
  following(): readonly FollowedLock[] {
    const found: FollowedLock[] = []
    for (const held of this.#held.values()) {
      if (held.state === 'sending' && held.action !== null) found.push({ ...held, action: held.action })
    }
    return found
  }

  /** A read of the requests of one kind in a session: the locks of that kind and session it no longer lists go. */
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

  /** The questions whose answer is kept on this device and locked, by session and question. */
  keptQuestions(): readonly { readonly session: string; readonly id: string }[] {
    return [...this.#held.values()]
      .filter((each) => each.kind === 'question' && each.state === 'kept')
      .map((each) => ({ session: each.session, id: each.id }))
  }

  /** Frees the lock of a question whose kept copy is gone, unless a newer answer has locked it since. */
  freeKept(session: string, id: string): void {
    for (const held of this.#held.values()) {
      if (held.kind === 'question' && held.state === 'kept' && held.session === session && held.id === id) {
        this.unlock('question', held.where, id)
      }
    }
  }

  /** The kept answer of a question was sent and the host took it: the request stays locked as taken. */
  keptSent(session: string, id: string): void {
    for (const held of this.#held.values()) {
      if (held.kind === 'question' && held.state === 'kept' && held.session === session && held.id === id) {
        this.settled('question', held.where, id, 'taken')
      }
    }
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
 * answer's session: a lock is compared with the copy of its own session and question, so another
 * computer's answer to a request that carries the same identifier frees nothing and keeps nothing.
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
        const still = new Set(list.answers.map((each) => `${each.session_id}|${each.question_id}`))
        for (const each of asked) if (!still.has(`${each.session}|${each.id}`)) book.freeKept(each.session, each.id)
      },
      () => undefined
    )
    return () => {
      current = false
    }
  }, [book, port, keptVersion])
}
