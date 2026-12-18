/**
 * The lifecycle the phone actually has, wired to the recovery model.
 *
 * A phone tells a page three things through one event each: the application went to the
 * background or came back (`visibilitychange`), the page is about to be taken away
 * (`pagehide`), and the network changed underneath it (`online`, `offline`). This turns those
 * into the four resumptions the recovery model knows, and writes what must survive before the
 * platform has a chance to take the process away.
 *
 * A cold start is the case with no evidence: nothing in memory, a record on disk. It is told from
 * a resume by a marker written at the first render of a run.
 */

import { useCallback, useEffect, useLayoutEffect, useRef, useState, type RefObject } from 'react'
import { flushSync } from 'react-dom'

import { useBook } from '../app/drafts'
import { useApp } from '../app/state'
import type { Submission } from '../model/receipts'
import {
  EMPTY_DURABLE_STATE,
  onResume,
  persist,
  recoveryBanner,
  restore,
  summarise,
  type DurableState,
  type RecoveryBanner,
  type Resumption
} from './model/lifecycle'
import { deviceStore, memoryStore, PROCESSING_KEY, readRecord, writeRecord, type DurableStore } from './model/store'

/**
 * The key a run writes to say it has started.
 *
 * It says a previous run existed, and nothing more. A phone is under no obligation to tell an
 * application it is about to be taken away, so what ended the previous run is not knowable from
 * here and this never claims to know it.
 */
const RUN_MARKER = 'kr.mobile.run'

/** What the hook gives a screen. */
export interface Lifecycle {
  readonly state: DurableState
  /** What the last resumption was, for the banner and for the tests. */
  readonly resumption: Resumption
  /**
   * How many resumptions this run has declared. A suspension that follows another is the same kind
   * of resumption, so what it was cannot say that one happened; this can.
   */
  readonly resumed: number
  /**
   * The same count, read at the moment it is asked. The number above is the page's rendering of the
   * count, which trails a resumption by a render; this does not, so an answer to a question asked
   * before a resumption can tell that one has happened since.
   */
  readonly resumedNow: () => number
  /** The banner to show, or null. */
  readonly banner: RecoveryBanner | null
  readonly setSubmissions: (
    change: (submissions: readonly Submission[]) => readonly Submission[]
  ) => void
  /**
   * Changes the submissions at once and answers whether the device kept the result. A caller that is about
   * to let go of the only other copy of an action waits for this: a result the device did not keep is lost
   * with the process.
   */
  readonly keepSubmissions: (
    change: (submissions: readonly Submission[]) => readonly Submission[]
  ) => boolean
  /** Declares a resumption, which is what the platform events call and a test calls directly. */
  readonly resume: (resumption: Resumption) => void
  /** Dismisses the banner without changing anything it described. */
  readonly acknowledge: () => void
  /**
   * True when this device refused to keep the unresolved submissions.
   *
   * What it will not do is survive the application being taken away. A person deserves to know that
   * before they rely on it. The drafts say the same of themselves, through the window's book.
   */
  readonly durable: boolean
  /**
   * True when this run began after an earlier one: the marker that a run writes at its start was
   * there. It says what the marker says and no more: that the person's earlier sends are not all here.
   */
  readonly earlierRun: boolean
}

/** Holds the durable state across a suspension, a termination, a network change and a restart. */
export function useLifecycle(storage?: Storage | null): Lifecycle {
  const { drafts: book, receiptReads } = useApp()
  const { drafts } = useBook()
  // One store per run, created once. A store built during render would be a new store on every
  // render, and the records the last one held would go with it.
  const [store] = useState<DurableStore>(() =>
    storage === undefined
      ? deviceStore(typeof localStorage === 'undefined' ? null : localStorage)
      : storage === null
        ? memoryStore()
        : deviceStore(storage)
  )

  const [resumption, setResumption] = useState<Resumption>(() =>
    store.read(RUN_MARKER) === null ? 'cold_start' : 'restarted'
  )
  // Read before the effect below writes the marker for this run.
  const [earlierRun] = useState(() => store.read(RUN_MARKER) !== null)
  const [state, setState] = useState<DurableState>(() => {
    const restored = restore(store)
    return restored.submissions.length === 0 ? EMPTY_DURABLE_STATE : restored
  })
  const [resumed, setResumed] = useState(0)
  const resumptions = useRef(0)
  const resumedNow = useCallback(() => resumptions.current, [])
  const [dismissed, setDismissed] = useState(false)
  const [durable, setDurable] = useState(true)
  const [holdsDurable, setHoldsDurable] = useState(true)

  useLayoutEffect(() => {
    const saved = readRecord<unknown>(store, PROCESSING_KEY)
    if (saved.kind === 'read') receiptReads.restorePending(saved.value)
    // A read can change the hold without changing the submission's unknown outcome.
    let pending = receiptReads.pendingPrompts().length > 0
    return receiptReads.subscribe(() => {
      const next = receiptReads.pendingPrompts()
      if (!pending && next.length === 0) return
      pending = next.length > 0
      setHoldsDurable(writeRecord(store, PROCESSING_KEY, next) && store.isDurable(PROCESSING_KEY))
    })
  }, [receiptReads, store])

  // A processing record is kept for a prompt that has a row here. When its row is taken out of the
  // list, the record goes with it; a record that no row here ever named is a native marker and
  // stays. No product path takes out a row that has an action ID during a run yet.
  const named = useRef(new Set<string>())
  useEffect(() => {
    const now = new Set<string>()
    for (const each of state.submissions) if (each.actionId !== null) now.add(each.actionId)
    for (const id of named.current) {
      if (now.has(id)) continue
      named.current.delete(id)
      receiptReads.forget(id)
    }
    for (const id of now) named.current.add(id)
  }, [receiptReads, state.submissions])

  // The marker says a run has started here. A later run finding it knows there was one before,
  // which is all it can know: nothing on a phone is told that it is about to be terminated.
  useEffect(() => {
    store.write(RUN_MARKER, '1')
  }, [store])

  // Every change is written as it happens, because a phone is not obliged to tell an application
  // it is about to be terminated. These two are a second chance rather than the only one.
  useEffect(() => {
    const write = () => {
      setDurable(persist(store, state))
    }
    const hidden = () => {
      if (document.visibilityState === 'hidden') write()
    }
    window.addEventListener('pagehide', write)
    document.addEventListener('visibilitychange', hidden)
    return () => {
      window.removeEventListener('pagehide', write)
      document.removeEventListener('visibilitychange', hidden)
    }
  }, [store, state])

  const resume = useCallback(
    (next: Resumption) => {
      resumptions.current += 1
      setResumption(next)
      setResumed((count) => count + 1)
      setDismissed(false)
      setState((current) => onResume(next, current, store))
      // Whatever brought the application back took every draft's association with it.
      book.connectionLost()
    },
    [store, book]
  )

  useEffect(() => {
    const visible = () => {
      if (document.visibilityState === 'visible') resume('suspended')
    }
    const network = () => {
      resume('network_changed')
    }
    document.addEventListener('visibilitychange', visible)
    window.addEventListener('online', network)
    window.addEventListener('offline', network)
    return () => {
      document.removeEventListener('visibilitychange', visible)
      window.removeEventListener('online', network)
      window.removeEventListener('offline', network)
    }
  }, [resume])

  const setSubmissions = useCallback(
    (change: (submissions: readonly Submission[]) => readonly Submission[]) => {
      setState((current) => {
        const next = { ...current, submissions: change(current.submissions) }
        setDurable(persist(store, next))
        return next
      })
    },
    [store]
  )

  const keepSubmissions = useCallback(
    (change: (submissions: readonly Submission[]) => readonly Submission[]): boolean => {
      let kept = false
      flushSync(() => {
        setState((current) => {
          const next = { ...current, submissions: change(current.submissions) }
          kept = persist(store, next)
          setDurable(kept)
          return next
        })
      })
      return kept
    },
    [store]
  )

  const banner = dismissed ? null : recoveryBanner(resumption, summarise(state, drafts))

  return {
    state,
    resumption,
    resumed,
    resumedNow,
    banner,
    setSubmissions,
    keepSubmissions,
    resume,
    acknowledge: () => {
      setDismissed(true)
    },
    durable: durable && holdsDurable,
    earlierRun
  }
}

/**
 * Publish the keyboard inset and the visual viewport's pan. Only the iOS phone shell
 * attaches this ref. Its 100dvh height is independent of both measurements.
 */
export function useKeyboardInset(): RefObject<HTMLDivElement | null> {
  const shell = useRef<HTMLDivElement>(null)
  useEffect(() => {
    const viewport = window.visualViewport
    if (!viewport) return
    const root = document.documentElement
    const measure = () => {
      // A pinch zoom shrinks the visual viewport and moves it about inside the layout viewport as a
      // keyboard and the platform's pan do, but it is neither: the shell stays where it is, so the
      // whole of it can be reached, and nothing is taken for a keyboard.
      if (Math.abs(viewport.scale - 1) > 0.01) {
        root.style.removeProperty('--visible-height')
        root.style.setProperty('--keyboard', '0px')
        root.style.setProperty('--pan', '0px')
        return
      }
      const panned = Math.max(0, viewport.offsetTop)
      // At a partial pan WebKit can shrink innerHeight by the distance panned.
      // Neither it nor the visible height plus the pan then spans the full shell.
      const shellHeight = panned > 0 ? (shell.current?.clientHeight ?? 0) : 0
      const whole = Math.max(window.innerHeight, viewport.height + panned, shellHeight)
      const taken = Math.max(0, whole - viewport.height)
      // A webview can shrink the layout viewport as it pans. Subtracting the keyboard
      // from that smaller height would take the same space twice.
      root.style.setProperty('--visible-height', `${viewport.height}px`)
      root.style.setProperty('--keyboard', `${Math.round(taken)}px`)
      root.style.setProperty('--pan', `${Math.round(panned)}px`)
    }
    measure()
    viewport.addEventListener('resize', measure)
    viewport.addEventListener('scroll', measure)
    return () => {
      viewport.removeEventListener('resize', measure)
      viewport.removeEventListener('scroll', measure)
      root.style.removeProperty('--visible-height')
      root.style.removeProperty('--keyboard')
      root.style.removeProperty('--pan')
    }
  }, [])
  return shell
}
