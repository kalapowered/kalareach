import { useEffect, useId, useLayoutEffect, useRef, useState, type ReactNode } from 'react'

import { createPortal } from 'react-dom'

import { Button, CommitButton, Sheet } from '../../components/ui'
import type { ConfirmationRequest, HostPort, LaunchSurfaceReading, ReviewOutcome, SetupFinish, SetupList, SetupRow } from '../../host/port'
import type { Openings } from '../../model/openings'
import { ConfirmationDetails, confirmLabel } from '../../pairing/Confirmations'
import { secondsLeft } from '../../pairing/words'
import { deviceStore } from '../model/store'
import { useEntryPress } from './useEntryPress'
import { LOOK_BOUND_MS } from './useSetupLook'

type Port = Pick<HostPort, 'setupList' | 'setupAsk' | 'ownerConfirmationReview' | 'setupFinish' | 'setupCancel'>
type Outcome = Exclude<SetupFinish, 'available'>
const words: Record<Outcome, string> = {
  pending: 'Setup pending',
  not_sent: 'Setup request not sent',
  unknown: 'Setup result unknown',
  refused: 'Setup refused',
  completed: 'Setup complete',
  excluded: 'Setup unavailable'
}

const reviewFailure: Record<Exclude<ReviewOutcome, 'confirmed'>, string> = {
  not_confirmed: 'Setup not confirmed',
  expired: 'Setup request expired',
  cannot_check: 'Could not check this request. Setup did not start.',
  no_ceremony: 'Identity check unavailable',
  unknown: 'Confirmation result unknown. Setup did not start.'
}

interface Visit {
  readonly port: Port
  readonly session: string
  readonly openings: Pick<Openings, 'tokenOf'>
  readonly opening: string
}

interface Review {
  readonly earlierUnknown: boolean
  readonly expiry: number
  readonly request: ConfirmationRequest
  readonly label: string
  confirm(): void
  cancel(): void
}

interface Attempt {
  readonly row: SetupRow
  readonly outcome: Outcome
}

const earlierResult = 'The result of an earlier setup request is unknown.'

function receipt(label: string, outcome: Outcome): string {
  const past = outcome === 'completed' || outcome === 'refused'
  return `${label}: ${past ? 'Previous request: ' : ''}${words[outcome]}`
}

interface Display {
  readonly list?: SetupList
  readonly ask?: (row: SetupRow) => void
  readonly status?: string
  readonly review?: Review
  readonly refresh?: () => void
}

export function setupPrompt(reading: LaunchSurfaceReading | null): string | null {
  if (reading?.state !== 'served' || reading.surface.input !== 'free') return null
  const { editor } = reading.surface
  if (editor.state === 'verified') return editor.prompt_generation
  // The session reader never takes input, so it can see a free prompt without a fence.
  return editor.reason === 'no_fence' ? 'free' : null
}

function dismissal(list: SetupList, row: SetupRow): string {
  return JSON.stringify(['agent-setup', list.host_device_id, list.environment_id, row.plugin_id])
}

// A reference belongs to exactly one visit. Invalidate it synchronously before awaiting any cancellation.
function enter(
  { port, session, opening, openings }: Visit,
  show: (view: Display) => void,
  accepts: (list: SetupList) => boolean,
  notFound: (ids: readonly string[] | null) => void,
  restart: () => void,
  history: { latest?: Attempt }
): () => void {
  let current = true
  let visit: string | null = null
  let busy = false
  let deadline = 0
  let timer: ReturnType<typeof setTimeout> | undefined
  const visible = () => current && openings.tokenOf(session) === opening && document.visibilityState !== 'hidden'
  const cancel = (id: string) => {
    void port.setupCancel(id).catch(() => undefined)
  }
  const cancelVisit = () => {
    if (visit !== null) cancel(visit)
    visit = null
  }
  const leave = () => {
    current = false
    clearTimeout(timer)
    cancelVisit()
  }
  const stop = (status: string) => {
    if (!visible()) return
    leave()
    show({ status, refresh: restart })
  }

  async function refresh(finished?: SetupRow): Promise<void> {
    if (!visible()) return
    deadline = Date.now() + 120_000
    const latest = history.latest
    const prior = latest ? receipt(latest.row.label, latest.outcome) : ''
    const error = prior ? `${prior}. Could not refresh setup` : 'Could not check agent setup'
    // A look that gives no answer is told to the palette, which then draws every offer.
    const unanswered = (status: string) => {
      if (visible()) notFound(null)
      stop(status)
    }
    timer = setTimeout(() => unanswered(error), 30_000)
    // The visit's look has a bound of its own, shorter than the sheet's: past it the look counts as failed for the
    // palette, and its answer, if it comes, is not told.
    let late = false
    const bound = setTimeout(() => {
      late = true
      if (visible()) notFound(null)
    }, LOOK_BOUND_MS)
    let list: SetupList
    try {
      list = await port.setupList(session, opening)
    } catch {
      clearTimeout(bound)
      return unanswered(error)
    }
    clearTimeout(bound)
    if (!visible()) {
      cancel(list.visit)
      return
    }
    clearTimeout(timer)
    visit = list.visit
    if (!accepts(list)) return unanswered('Computer or environment changed')
    // What this look found of the programs is told to the palette whatever else the visit comes to.
    if (!late) notFound(list.not_found)
    const remaining = deadline - Date.now()
    if (remaining <= 0) return stop('Setup offer expired')
    // A new offer needs a separate visit. Its previous result still belongs on this screen.
    const rows = list.rows.filter((row) => row.status !== 'available' || row.plugin_id !== finished?.plugin_id)
    const currentRow = list.rows.find((row) => row.plugin_id === latest?.row.plugin_id)
    let status: string | undefined
    if (latest) {
      const { outcome, row } = latest
      const known = outcome === 'completed' || outcome === 'refused' || outcome === 'not_sent'
      const same = row.attempt !== null && currentRow?.previous_attempt === row.attempt
      const recovered = same ? currentRow.previous : null
      const result = known ? outcome : recovered ?? outcome
      history.latest = { row, outcome: result }
      const displayed = same && rows.includes(currentRow) &&
        (currentRow.status === result || currentRow.previous === result)
      if (!displayed) {
        status = receipt(row.label, result)
      }
    }
    if (rows.some((row) => row.status === 'available' && row.reference)) {
      timer = setTimeout(() => stop(status ? `${status}. Setup offer expired` : 'Setup offer expired'), remaining)
    }
    busy = false
    show({
      list: { ...list, rows },
      ask: (row) => { void ask(row) },
      status,
      refresh: status || rows.length === 0 || rows.some((row) => row.status !== 'available') ? restart : undefined
    })
  }

  async function ask(row: SetupRow): Promise<void> {
    const reference = row.reference
    if (!visible() || busy || row.status !== 'available' || !reference || !row.attempt) return
    if (Date.now() >= deadline) return stop('Setup offer expired')
    busy = true
    clearTimeout(timer)
    timer = setTimeout(() => stop(reviewFailure.expired), deadline - Date.now())
    const result = (outcome: Outcome) => `${row.label}: ${words[outcome]}`
    const pending = { status: result('pending') }
    show(pending)
    try {
      const view = await port.setupAsk(reference)
      if (!visible()) return
      const request = view.requests[0]
      const label = confirmLabel(view.ceremony)
      const fail = (reason: Exclude<ReviewOutcome, 'confirmed'>) => stop(`${row.label}: ${reviewFailure[reason]}`)
      if (view.requests.length !== 1 || !request?.checkable || !request.reference) return fail('cannot_check')
      if (!label) return fail('no_ceremony')
      const expiry = Math.min(request.expires_at_ms, deadline)
      const valid = () => expiry > Date.now()
      if (!valid()) return fail('expired')
      let decided = false
      clearTimeout(timer)
      timer = setTimeout(() => fail('expired'), expiry - Date.now())
      async function confirm(): Promise<void> {
        if (!visible() || decided || !request || !reference) return
        decided = true
        if (!valid()) return fail('expired')
        show(pending)
        let answer: ReviewOutcome
        try {
          answer = await port.ownerConfirmationReview(request.reference)
        } catch {
          return fail('cannot_check')
        }
        if (!visible()) return
        if (answer !== 'confirmed') return fail(answer)
        if (!valid()) return fail('expired')
        clearTimeout(timer)
        history.latest = { row, outcome: 'unknown' }
        timer = setTimeout(() => stop(result('unknown')), 30_000)
        let outcome: SetupFinish
        try {
          outcome = await port.setupFinish(reference)
        } catch {
          if (!visible()) return
          cancelVisit()
          outcome = 'unknown'
        }
        if (!visible()) return
        clearTimeout(timer)
        history.latest = { row, outcome: outcome === 'available' ? 'unknown' : outcome }
        await refresh(row)
      }
      show({
        review: {
          earlierUnknown: row.earlier_unknown,
          expiry,
          request,
          label,
          confirm: () => { void confirm() },
          cancel: () => stop(`${row.label}: Setup cancelled`)
        }
      })
    } catch {
      stop(`${row.label}: Could not get the request. Setup did not start.`)
    }
  }

  void refresh()
  return leave
}

// Pointerup removes the offer before touchend. Keep the listener on the original button so
// the browser cannot send the same tap to a control or the backdrop in the new sheet.
function followOfferTouch(button: HTMLButtonElement, identifier: number): void {
  const release = (event: TouchEvent) => {
    clear()
    if (!button.isConnected && event.touches.length === 0 && event.changedTouches.length === 1 &&
        event.changedTouches[0]?.identifier === identifier && event.cancelable) event.preventDefault()
  }
  const clear = () => {
    button.removeEventListener('touchstart', clear)
    button.removeEventListener('touchcancel', clear)
    button.removeEventListener('touchend', release)
  }
  button.addEventListener('touchstart', clear, { passive: true })
  button.addEventListener('touchcancel', clear, { passive: true })
  button.addEventListener('touchend', release, { passive: false })
}

function TimeLeft({ expiry }: { readonly expiry: number }): ReactNode {
  const [now, setNow] = useState(Date.now)
  useEffect(() => {
    const tick = setInterval(() => setNow(Date.now()), 1000)
    return () => clearInterval(tick)
  }, [])
  return (
    <p className="tabular">
      <time dateTime={new Date(expiry).toISOString()}>{secondsLeft(expiry, now)}</time>
    </p>
  )
}

export function AgentSetup({ port, session, opening, openings, prompt, activePlugins, onNotFound }: Visit & {
  readonly activePlugins: readonly string[]
  readonly prompt: string | null | undefined
  /** Told the plugins whose program the host looked for and did not find, at each look of this visit, or null where a look gave no answer. */
  readonly onNotFound: (ids: readonly string[] | null) => void
}): ReactNode {
  const [view, show] = useState<Display>({})
  // A failed palette read says nothing about a review already in progress.
  const [last, remember] = useState(prompt)
  const active = prompt === undefined ? last : prompt
  const scopeRef = useRef<Pick<SetupList, 'host_device_id' | 'environment_id'> | undefined>(undefined)
  const history = useRef<{ latest?: Attempt }>({})
  const [store] = useState(() => deviceStore(typeof localStorage === 'undefined' ? null : localStorage))
  const [reveal, setReveal] = useState(false)
  const closed = 'Setup review closed. The session changed.'
  if (prompt !== undefined && prompt !== last) {
    remember(prompt)
    setReveal(false)
    show(view.review || (view.status && !view.refresh && !view.list) ? { status: closed } : {})
  }
  const title = useId()
  const heading = useRef<HTMLHeadingElement>(null)
  const focus = useRef<HTMLDivElement>(null)
  const move = useRef(false)
  useLayoutEffect(() => {
    if (!active) return
    let leave: (() => void) | undefined
    const accepts = (list: SetupList) => {
      scopeRef.current ??= { host_device_id: list.host_device_id, environment_id: list.environment_id }
      const scope = scopeRef.current
      return scope.host_device_id === list.host_device_id && scope.environment_id === list.environment_id
    }
    const hide = () => {
      leave?.()
      leave = undefined
      show({})
      setReveal(false)
    }
    const restart = () => {
      if (openings.tokenOf(session) !== opening || document.visibilityState === 'hidden') return
      hide()
      resume()
    }
    const resume = () => {
      if (document.visibilityState === 'hidden') hide()
      else leave ??= enter({ port, session, opening, openings }, (next) => {
        show((before) => before.status === closed && next.list && !next.status ? { ...next, status: closed } : next)
      }, accepts, onNotFound, restart, history.current)
    }
    resume()
    document.addEventListener('visibilitychange', resume)
    window.addEventListener('pagehide', hide)
    window.addEventListener('pageshow', resume)
    return () => {
      leave?.()
      document.removeEventListener('visibilitychange', resume)
      window.removeEventListener('pagehide', hide)
      window.removeEventListener('pageshow', resume)
    }
  }, [port, session, opening, openings, active, onNotFound])
  useEffect(() => {
    if (view.review && heading.current) {
      heading.current.focus()
      move.current = false
    } else if (move.current && focus.current) {
      focus.current.focus()
      move.current = false
    }
  }, [view, reveal])
  const { list, review, status, ask, refresh } = view
  const revealControl = (event: React.FocusEvent) => {
    if (event.target instanceof HTMLButtonElement && event.target.matches(':focus-visible')) {
      event.target.scrollIntoView?.({ block: 'center', behavior: 'instant' })
    }
  }
  const rows = list?.rows.filter((row) => row.status !== 'available' || (prompt && row.reference)) ?? []
  const hidden = (row: SetupRow) => list && row.status === 'available' && store.read(dismissal(list, row)) === '1'
  const shown = rows.filter((row) => reveal || !hidden(row))
  const guard = useEntryPress({ names: shown.map((row) => row.plugin_id), live: Boolean(ask) })
  const ownerGuard = useEntryPress({ names: review ? [review.request.reference] : [], live: Boolean(review) })
  const available = shown.filter((row) => row.status === 'available').length
  const canRefresh = prompt ? refresh : undefined
  // Keep every warning and any result that the current shortcuts cannot account for.
  const result = list?.rows.length === 1 && !status ? list.rows[0] : null
  const summary = result?.status === 'completed' && result.previous === 'completed' && result.previous_attempt &&
    !result.earlier_unknown && !result.reference && !result.attempt && result.plugin_id &&
    activePlugins.filter((id) => id === result.plugin_id).length === 1 ? result : null
  if (!status && !review && !rows.length && !canRefresh) return null
  return (
    <div className="m-setup" role="group" aria-label="Agent setup" data-shortcuts={activePlugins.length > 0 || undefined}
      onFocus={revealControl} tabIndex={-1} ref={focus}>
      {status ? <p role="status">{status}</p> : null}
      {createPortal(
        <Sheet
          open={Boolean(review)}
          title="Agent setup"
          closeLabel="Close setup review"
          returnTo={focus}
          onClose={() => review?.cancel()}
        >
          {review ? (
            <section className="m-setup-review" aria-labelledby={title}>
              <h3 id={title} ref={heading} tabIndex={-1}>Review setup on {review.request.host_name}</h3>
              {review.earlierUnknown ? <p role="status">{earlierResult} This is a new request.</p> : null}
              <TimeLeft expiry={review.expiry} />
              <ConfirmationDetails request={review.request} />
              <CommitButton
                tone="primary"
                guard={ownerGuard}
                data-command={review.request.reference}
                onCommit={() => {
                  move.current = true
                  review.confirm()
                }}
              >
                {review.label}
              </CommitButton>
              <Button
                onClick={() => {
                  move.current = true
                  review.cancel()
                }}
              >
                Cancel
              </Button>
            </section>
          ) : null}
        </Sheet>,
        document.body
      )}
      {available > 0 && (activePlugins.length === 0 || shown.length > 1) ? (
        <p className="m-caption">Agent setup</p>
      ) : null}
      {list && ask
        ? shown.map((row) =>
            row === summary ? (
              <details className="m-setup-history" key={row.plugin_id}>
                <summary aria-label={`${row.label}: ${words.completed}`}>
                  <span role="status">{words.completed}</span>
                </summary>
                <p>{receipt(row.label, 'completed')}</p>
              </details>
            ) : row.status !== 'available' ? (
              <p key={row.plugin_id} role="status">
                {row.status === 'pending'
                  ? `${row.label}: An earlier confirmation request may still be open. Refresh after two minutes.`
                  : receipt(row.label, row.status)}
                {row.earlier_unknown ? <><br />{earlierResult}</> : null}
                {row.previous && row.previous !== row.status ? <><br />{receipt(row.label, row.previous)}</> : null}
              </p>
            ) : (
              <div className="m-setup-row" key={row.plugin_id}>
                {row.earlier_unknown ? <p role="status">{earlierResult}</p> : null}
                {row.previous ? <p role="status">{receipt(row.label, row.previous)}</p> : null}
                <CommitButton
                  tone={available === 1 && activePlugins.length === 0 ? 'primary' : 'default'}
                  guard={guard}
                  data-command={row.plugin_id}
                  onTouchStart={(event) => {
                    const finger = event.touches[0]
                    if (event.touches.length === 1 && finger) followOfferTouch(event.currentTarget, finger.identifier)
                  }}
                  onCommit={() => {
                    move.current = true
                    ask(row)
                  }}
                >
                  Set up {row.label}
                </CommitButton>
                <Button
                  tone="quiet"
                  aria-label={`Not now: ${row.label}`}
                  onClick={() => {
                    store.write(dismissal(list, row), '1')
                    move.current = true
                    setReveal(false)
                    show({ ...view })
                  }}
                >
                  Not now
                </Button>
              </div>
            )
          )
        : null}
      {canRefresh ? (
        <Button tone="quiet" onClick={() => {
          move.current = true
          canRefresh()
        }}>
          Refresh setup
        </Button>
      ) : null}
      {list && !reveal && rows.some(hidden) ? (
        <Button
          tone="quiet"
          onClick={() => {
            for (const row of rows) if (hidden(row)) store.remove(dismissal(list, row))
            move.current = true
            setReveal(true)
          }}
        >
          Show hidden agents
        </Button>
      ) : null}
    </div>
  )
}
