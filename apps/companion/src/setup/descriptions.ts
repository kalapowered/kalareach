/**
 * Session descriptions at setup, as the host reports them.
 *
 * Section 22 offers descriptions during host setup with the asset's size visible, a way to cancel
 * the fetch, a way to turn the feature off, and no account behind any of it. Every figure and every
 * state on the card is the host's own answer: the size is the size of the file the host would
 * fetch, the progress is bytes that have arrived, and a host that offers nothing says why in its
 * own words. The card asks the host to start or stop a fetch and to change the two settings, and
 * names nothing else: it cannot choose a model or an address to fetch from.
 */

import { useCallback, useEffect, useRef, useState } from 'react'

import type { DescriptionPause, DescriptionSetup } from '@kalareach/protocol'

import { readOnCadence } from '../app/cadence'
import { failureMessage, type HostPort, type Settled } from '../host/port'
import { readableBytes } from './host'
import { technical, type Wording } from '../model/wording'

/** How often a fetch that is running is asked about, in milliseconds. */
export const PROGRESS_EVERY_MS = 1000

/**
 * How often the card asks again while descriptions are on and their files are here, in
 * milliseconds. The host looks at its power, heat and memory every ten seconds, so a pause that
 * ends, or begins, is shown within five.
 */
export const CONDITIONS_EVERY_MS = 5000

/** What the card calls the state of descriptions on this host. */
export type DescriptionStatus =
  | 'not_offered'
  | 'downloading'
  | 'failed'
  | 'on'
  | 'paused'
  | 'ready_off'
  | 'not_downloaded'

/** The state of descriptions as one word, from what the host says. */
export function statusOf(setup: DescriptionSetup): DescriptionStatus {
  if (!setup.offered) return 'not_offered'
  if (setup.download === 'running') return 'downloading'
  if (setup.download === 'failed') return 'failed'
  if (setup.download === 'verified') {
    if (!setup.enabled) return 'ready_off'
    return setup.paused === null ? 'on' : 'paused'
  }
  return 'not_downloaded'
}

/** The words for each state. */
export const STATUS_LABEL: Readonly<Record<DescriptionStatus, string>> = {
  not_offered: 'Not offered here',
  downloading: 'Downloading',
  failed: 'Download failed',
  on: 'On',
  paused: 'On, paused',
  ready_off: 'Downloaded, off',
  not_downloaded: 'Not downloaded'
}

/**
 * Whether `setup` is the host's last read of a fetch that was running, with no answer since: the
 * fetch may still run, and nothing on the card is confirmed.
 */
export function isLastRead(state: Pick<DescriptionSetupState, 'setup' | 'failure'>): boolean {
  return state.setup !== null && state.failure !== null
}

/**
 * The words for a state. Where it is the last read, they say that it is not confirmed: the page
 * cannot tell a host that does not answer from one that refuses, so they say neither.
 */
export function statusWords(status: DescriptionStatus, lastRead: boolean): string {
  return lastRead ? `${STATUS_LABEL[status]}, not confirmed` : STATUS_LABEL[status]
}

/** What a pause says, in words: why no description is being made right now. */
export const PAUSE_WORDS: Readonly<Record<DescriptionPause, string>> = {
  memory_reserve: 'loading the model would leave too little memory',
  memory_pressure: 'the host is short of memory',
  thermal: 'the host is hot',
  battery: 'the host is on battery',
  signal_unqualified: 'the host cannot read a signal the decision needs',
  disabled: 'descriptions are off',
  no_model_here: 'this environment runs no model',
  not_downloaded: "the model's files are not on this host",
  inference_failed: 'the description process failed three times running, and is left alone for a while'
}

/** How much of the file has arrived, as a fraction, or null where the host gave no size. */
export function fetchedFraction(setup: DescriptionSetup): number | null {
  const total = Number(setup.asset_bytes)
  const fetched = Number(setup.fetched_bytes)
  if (!Number.isFinite(total) || !Number.isFinite(fetched) || total <= 0) return null
  return Math.min(1, Math.max(0, fetched / total))
}

/** The size and the sources, in one sentence, before anything is fetched; each source is a technical word. */
export function costSentence(setup: DescriptionSetup): Wording {
  const size = `${readableBytes(Number(setup.asset_bytes))} to download`
  const sources = setup.sources.flatMap((source, at): Wording => (at === 0 ? [technical(source)] : [' and ', technical(source)]))
  return sources.length > 0 ? [`${size}, from `, ...sources, '.'] : [`${size}.`]
}

/** What the card holds: the host's last answer, and what is being done about it. */
export interface DescriptionSetupState {
  /**
   * The host's last answer, or null before one has arrived or while the host is not answering. A
   * read refused while the last answer said that a fetch was running leaves that answer here, with
   * `failure` set: the fetch may still run, so the card keeps what it read and the control that
   * stops it.
   */
  readonly setup: DescriptionSetup | null
  /** Why the last read was refused, in words. */
  readonly failure: string | null
  /** Why the last write was refused, in words, until the next one is made. */
  readonly refusal: string | null
  /** Reads the setup again, as a person asks after the host did not answer. */
  readonly reload: () => void
  /** Turns descriptions on or off. */
  readonly enable: (next: boolean) => void
  /** Allows or forbids inference on battery power. */
  readonly onBattery: (next: boolean) => void
  /** Asks the host to start the fetch, or to stop the one that is running. */
  readonly download: (action: 'start' | 'cancel') => void
}

/**
 * Reads the host's description setup, writes the two settings and the fetch, and follows a fetch
 * that is running until it ends, or until the host answers that it is not running. The first read
 * begins as the screen opens, whichever step is shown. After that it follows only while `shown` is
 * true: the descriptions card and the summary of the setup show the state, and on a step that shows
 * neither no read of its own begins. A write that began earlier still starts the read that follows
 * it, after a change of step as before it.
 *
 * Every write is followed by a read, because what a person is told is the host's answer and not the
 * request that was made. A write's own answer counts as the host's word when it carries the setup as
 * it stands and says that no fetch runs: it is shown at once, every read that began before it is
 * made older, and the newest read after it, if refused, does not take it away: that is the read
 * that follows the write, or a read of the cadence that began while it was out. The next press ends
 * that cover. An answer that says the fetch still runs, or carries no setup, confirms nothing, and
 * the card stays as it was until a read answers. A read that answers after a newer one
 * began, or after the screen has gone, changes nothing. A press on any control is ignored
 * while a write is waiting for the host, because the card does not yet show what that write did. No
 * control is disabled while the host answers, so a person on the keyboard or with a screen reader
 * is not made to leave the control they pressed.
 */
export function useDescriptionSetup(port: HostPort, shown: boolean): DescriptionSetupState {
  const [setup, setSetup] = useState<DescriptionSetup | null>(null)
  const [failure, setFailure] = useState<string | null>(null)
  const [refusal, setRefusal] = useState<string | null>(null)
  const newest = useRef(0)
  const mounted = useRef(true)
  const writing = useRef(false)
  // The setup that a write's answer gave, until the newest read settles or the next write begins.
  // If that read is refused it does not take the setup away; no read after it is spared. It is the
  // read that follows the write, or a read of the cadence that began while that read was out: the
  // read that follows the write is then older, and its refusal is ignored.
  const confirmed = useRef<DescriptionSetup | null>(null)

  useEffect(() => {
    mounted.current = true
    return () => {
      mounted.current = false
    }
  }, [])

  /**
   * Reads the setup, showing the answer of the newest read only. A read that is refused while the
   * last answer said that a fetch was running keeps that answer: the fetch may still run on the
   * host, so the card goes on asking, as it does while the host answers, and a person can still ask
   * the host to stop it. Any other refused read leaves the card with nothing read, except the
   * newest read after a write whose answer the card shows: the read that follows the write, or a
   * read of the cadence that began while it was out, which is then the newest. That answer is
   * newer than anything such a read could have refused to say. The card hides one refusal in this
   * way, and shows the host's newest answer.
   */
  const read = useCallback((): Promise<void> => {
    newest.current += 1
    const mine = newest.current
    return port
      .descriptionSetup()
      .then((answer) => {
        if (!mounted.current || mine !== newest.current) return
        confirmed.current = null
        setSetup(answer)
        setFailure(null)
      })
      .catch((error: unknown) => {
        if (!mounted.current || mine !== newest.current) return
        if (confirmed.current !== null) {
          confirmed.current = null
          return
        }
        setSetup((last) => (last?.download === 'running' ? last : null))
        setFailure(failureMessage(error))
      })
  }, [port])

  // The first read, begun as the card opens.
  useEffect(() => {
    void read()
  }, [read])

  // A read a person asked for shows that it is being made: the words for a failure are the same
  // each time, and are announced again only if they went away first.
  const reload = useCallback(() => {
    setFailure(null)
    void read()
  }, [read])

  const write = useCallback(
    (ask: () => Promise<Settled<DescriptionSetup>>) => {
      if (writing.current) return
      writing.current = true
      setRefusal(null)
      // A press ends the cover of the one before it: that cover was for the read that followed the
      // earlier press, and says nothing about the read that follows this one.
      confirmed.current = null
      void ask()
        .then((settled) => {
          // The host's own word on what the write did: it carries the setup as it now stands. A
          // fetch it still reports as running is not confirmed. Every read that began before this
          // answer is made older here, in the callback that takes the answer, because one of them can
          // settle before the read that follows the write begins.
          if (!mounted.current || settled.value === null || settled.value.download === 'running') return
          newest.current += 1
          confirmed.current = settled.value
          setSetup(settled.value)
          setFailure(null)
        })
        .catch((error: unknown) => {
          if (mounted.current) setRefusal(failureMessage(error))
        })
        .finally(() => {
          // The next press is allowed once the host has answered this one; the read that shows what
          // it did is its own, and a newer read supersedes it.
          writing.current = false
          if (mounted.current) void read()
        })
    },
    [read]
  )

  const enable = useCallback(
    (next: boolean) => {
      write(() => port.descriptionConfigure({ enabled: next, on_battery: null }))
    },
    [port, write]
  )
  const onBattery = useCallback(
    (next: boolean) => {
      write(() => port.descriptionConfigure({ enabled: null, on_battery: next }))
    },
    [port, write]
  )
  const download = useCallback(
    (action: 'start' | 'cancel') => {
      write(() => port.descriptionDownload({ action }))
    },
    [port, write]
  )

  // A fetch that is running is asked about until it ends, and a host that has descriptions on is
  // asked about now and then, because what pauses it, such as the power, changes without a press.
  // Neither goes on while no step shows the state.
  const following =
    setup?.download === 'running'
      ? PROGRESS_EVERY_MS
      : setup?.download === 'verified' && setup.enabled
        ? CONDITIONS_EVERY_MS
        : null
  useEffect(() => {
    if (following === null || !shown) return undefined
    const cadence = readOnCadence(read, following)
    // The answer that began this wait is the one on the screen: the next read is one cadence on.
    const first = setTimeout(cadence.now, following)
    return () => {
      clearTimeout(first)
      cadence.stop()
    }
  }, [following, read, shown])

  return { setup, failure, refusal, reload, enable, onBattery, download }
}
