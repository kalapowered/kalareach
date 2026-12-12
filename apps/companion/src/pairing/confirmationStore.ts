/**
 * This computer's owner confirmations, as the page keeps them for as long as it runs.
 *
 * Native code publishes the requests this computer's hosts ask it to confirm. Every screen reads
 * the one store: Attention draws the requests, the sidebar counts them, and a request that arrives
 * is announced once, on whichever screen the person is. What the person does with a request
 * outlives the screen it was done on: a request set aside with "Not now" stays aside until it
 * expires, and one a "Review" asked for is shown with focus once Attention draws it.
 */

import type { ConfirmationRequest, HostPort, OwnerView } from '../host/port'

/** What the store holds at one moment. */
export interface ConfirmationSnapshot {
  /** The last requests, with completeness withdrawn on a failed read, or null before the first view. */
  readonly view: OwnerView | null
  /** The requests to show: every one published, less those set aside. */
  readonly shown: readonly ConfirmationRequest[]
  /** The request a "Review" asked for, until its row has taken focus. */
  readonly focusing: ConfirmationRequest | null
}

/**
 * Announces the requests that `arrived` together, once, while `waiting` requests are shown in all,
 * with `review`, which shows the first of them in Attention and gives its row focus.
 */
export type Announce = (
  arrived: readonly ConfirmationRequest[],
  waiting: number,
  review: () => boolean
) => void

export class ConfirmationStore {
  private view: OwnerView | null = null
  private snapshot: ConfirmationSnapshot = { view: null, shown: [], focusing: null }
  /** The requests set aside, each until it expires. */
  private readonly aside = new Map<string, number>()
  /** The requests already announced, each until it expires. */
  private readonly announced = new Map<string, number>()
  // A native reference can return after a disconnect. Only the original notice can ask for focus.
  private target: ConfirmationRequest | null = null
  private focusing: ConfirmationRequest | null = null
  private expiry: ReturnType<typeof setTimeout> | undefined
  private readonly listeners = new Set<() => void>()
  /** Which watch is current: a registration that completes after its watch ended is let go. */
  private generation = 0
  private stop: (() => void) | null = null

  private readonly port: HostPort
  private readonly announce: Announce

  constructor(port: HostPort, announce: Announce) {
    this.port = port
    this.announce = announce
  }

  /** Adds a listener, and watches native code while any listener is present. */
  readonly subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener)
    if (this.listeners.size === 1) this.watch()
    return () => {
      this.listeners.delete(listener)
      if (this.listeners.size === 0) this.unwatch()
    }
  }

  /** What the store holds now. */
  readonly current = (): ConfirmationSnapshot => this.snapshot

  /** Sets `request` aside until it expires. Nothing is answered: the host keeps asking. */
  setAside(request: ConfirmationRequest): void {
    this.aside.set(request.reference, request.expires_at_ms)
    if (this.focusing?.reference === request.reference) this.clearFocus()
    this.publish()
  }

  private live(request: ConfirmationRequest): boolean {
    return request.expires_at_ms > Date.now() && this.view?.requests.some(
      (item) => item.reference === request.reference && item.expires_at_ms === request.expires_at_ms
    ) === true
  }

  private review(request: ConfirmationRequest, generation: number): boolean {
    if (generation !== this.generation || this.target !== request || !this.live(request)) return false
    this.target = null
    this.aside.delete(request.reference)
    this.clearFocus()
    this.focusing = request
    this.expiry = setTimeout(() => this.cancelFocus(), request.expires_at_ms - Date.now())
    this.publish()
    return true
  }

  private clearFocus(): void {
    clearTimeout(this.expiry)
    this.focusing = null
  }

  cancelFocus(): void {
    if (this.focusing === null) return
    this.clearFocus()
    this.publish()
  }

  /** Check again when the row mounts. The host may have withdrawn it since the press. */
  takeFocus(request: ConfirmationRequest): boolean {
    if (this.focusing !== request) return false
    const live = this.live(request)
    this.cancelFocus()
    return live
  }

  private watch(): void {
    const generation = ++this.generation
    // Only events received after the read starts supersede its result.
    let events = 0
    let began = 0
    this.port
      .onConfirmations((next) => {
        if (generation !== this.generation) return
        events += 1
        this.apply(next)
      })
      .then(async (unlisten) => {
        if (generation !== this.generation) {
          unlisten()
          return
        }
        this.stop = unlisten
        began = events
        const current = await this.port.ownerConfirmations()
        if (generation === this.generation && events === began) this.apply(current)
      })
      .catch(() => {
        // A failed registration or read leaves the requests in place but cannot prove absence.
        if (generation !== this.generation || events !== began || !this.view?.hosts_known) return
        this.view = { ...this.view, hosts_known: false }
        this.publish()
      })
  }

  private unwatch(): void {
    this.generation++
    this.target = null
    this.cancelFocus()
    this.stop?.()
    this.stop = null
  }

  private apply(next: OwnerView): void {
    this.view = next
    const now = Date.now()
    for (const kept of [this.aside, this.announced]) {
      for (const [reference, expires] of kept) {
        if (expires <= now) kept.delete(reference)
      }
    }
    if (this.target && !this.live(this.target)) this.target = null
    if (this.focusing && !this.live(this.focusing)) this.clearFocus()
    const arrived = next.requests.filter(
      (request) => request.expires_at_ms > now && !this.announced.has(request.reference)
    )
    for (const request of arrived) this.announced.set(request.reference, request.expires_at_ms)
    const [first] = arrived
    if (first) this.target = first
    const generation = this.generation
    this.publish()
    if (first && this.target === first) {
      this.announce(arrived, this.snapshot.shown.length, () => this.review(first, generation))
    }
  }

  private publish(): void {
    const view = this.view
    this.snapshot = {
      view,
      shown: view === null ? [] : view.requests.filter((request) => !this.aside.has(request.reference)),
      focusing: this.focusing
    }
    for (const listener of this.listeners) listener()
  }
}
