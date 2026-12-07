/**
 * The answers this phone sent that the host has not yet shown to have ended their request.
 *
 * An answer locks its request from the press. The lock goes when a read of the session no longer
 * lists the request, when the host says it took nothing, or, for an answer kept on this device, when
 * the kept answer is gone. An answer whose outcome the host cannot state keeps its lock: it may have
 * arrived, and a second one must not follow it.
 *
 * The locks belong to the window's port, not to a screen: the place is left and the sheets close
 * while an answer is on its way, and a request answered a moment ago must still be locked when the
 * person comes back to it.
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
 * stopped listing the request.
 */
export type LockState = 'sending' | 'unsure' | 'taken'

interface Lock {
  readonly kind: LockKind
  /** The session whose reads drop it; null for a lock that no read of a session drops. */
  readonly session: string | null
  readonly id: string
  readonly state: LockState
  /** A copy of the answer is kept on this device, and the lock goes with that copy. */
  readonly kept: boolean
}

function keyOf(kind: LockKind, id: string): string {
  return `${kind}:${id}`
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

  has(kind: LockKind, id: string): boolean {
    return this.#held.has(keyOf(kind, id))
  }

  /** How the answer to the request stands, or null while it is not locked. */
  stateOf(kind: LockKind, id: string): LockState | null {
    return this.#held.get(keyOf(kind, id))?.state ?? null
  }

  /** An answer to the request is sent now. */
  lock(kind: LockKind, session: string | null, id: string): void {
    this.#replace(new Map(this.#held).set(keyOf(kind, id), { kind, session, id, state: 'sending', kept: false }))
  }

  /** The host took nothing, or the answer is no longer held: the request can be answered again. */
  unlock(kind: LockKind, id: string): void {
    const key = keyOf(kind, id)
    if (!this.#held.has(key)) return
    const next = new Map(this.#held)
    next.delete(key)
    this.#replace(next)
  }

  /** What became of an answer that is locked: it is kept here, or taken, or the host cannot say. */
  settled(kind: LockKind, id: string, how: 'taken' | 'unsure' | 'kept'): void {
    const key = keyOf(kind, id)
    const held = this.#held.get(key)
    if (held === undefined) return
    this.#replace(
      new Map(this.#held).set(key, {
        ...held,
        state: how === 'taken' ? 'taken' : 'unsure',
        kept: how === 'kept'
      })
    )
  }

  /** A read of the requests of one kind in a session: the locks of that kind and session it no longer lists go. */
  drop(kind: LockKind, session: string, listed: readonly string[]): void {
    let next: Map<string, Lock> | null = null
    for (const [key, held] of this.#held) {
      if (held.kind !== kind || held.session !== session || listed.includes(held.id)) continue
      next ??= new Map(this.#held)
      next.delete(key)
    }
    if (next !== null) this.#replace(next)
  }

  /** The questions whose answer is kept on this device and locked. */
  keptQuestions(): readonly string[] {
    return [...this.#held.values()].filter((each) => each.kind === 'question' && each.kept).map((each) => each.id)
  }

  /** Frees the lock of a question whose answer is kept, unless a newer answer has locked it since. */
  freeKept(id: string): void {
    const held = this.#held.get(keyOf('question', id))
    if (held?.kept === true) this.unlock('question', id)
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
 * An answer kept on this device holds its question's lock while the copy is kept. The kept answers
 * are read again whenever one is kept, sent or discarded, and when the place opens, and a question
 * whose copy is no longer among them is answerable again.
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
        const still = new Set(list.answers.map((each) => each.question_id))
        for (const id of asked) if (!still.has(id)) book.freeKept(id)
      },
      () => undefined
    )
    return () => {
      current = false
    }
  }, [book, port, keptVersion])
}
