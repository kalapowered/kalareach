import { useEffect, useId, useLayoutEffect, useRef, useState, type ReactNode } from 'react'

import { createPortal } from 'react-dom'

import { Button, CommitButton, Sheet } from '../../components/ui'
import type { ConfirmationRequest, HostPort, LaunchSurfaceReading, ReviewOutcome, SetupList, SetupRow, SetupStatus } from '../../host/port'
import type { Openings } from '../../model/openings'
import { ConfirmationDetails, confirmLabel } from '../../pairing/Confirmations'
import { secondsLeft } from '../../pairing/words'
import { deviceStore } from '../model/store'
import { useEntryPress } from './useEntryPress'

type Port = Pick<HostPort, 'setupList' | 'setupAsk' | 'ownerConfirmationReview' | 'setupFinish' | 'setupCancel'>
type Outcome = Exclude<SetupStatus, 'available'>
const words: Record<Outcome, string> = {
  pending: 'Setup pending',
  unknown: 'Setup result unknown',
  refused: 'Setup refused',
  completed: 'Setup complete',
  excluded: 'Setup unavailable'
}

const reviewFailure: Record<Exclude<ReviewOutcome, 'confirmed'>, string> = {
  not_confirmed: 'Setup not confirmed',
  expired: 'Setup request expired',
  cannot_check: 'Could not check this request',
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
  readonly expiry: number
  readonly request: ConfirmationRequest
  readonly label: string
  confirm(): void
  cancel(): void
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
  if (editor.state === 'verified') return JSON.stringify([editor.prompt_generation, editor.buffer_revision])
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
  restart: () => void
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
    const list = await port.setupList(session, opening)
    if (!visible()) {
      cancel(list.visit)
      return
    }
    visit = list.visit
    if (!accepts(list)) {
      return stop('Computer or environment changed')
    }
    const remaining = deadline - Date.now()
    if (remaining <= 0) return stop('Setup offer expired')
    // The new reading supersedes the receipt. A new offer needs a separate, explicit visit.
    const rows = list.rows.filter((row) => row.status !== 'available' || row.plugin_id !== finished?.plugin_id)
    const missing = finished && !rows.some((row) => row.plugin_id === finished.plugin_id)
    if (rows.some((row) => row.status === 'available' && row.reference)) {
      timer = setTimeout(() => stop('Setup offer expired'), remaining)
    }
    busy = false
    show({
      list: { ...list, rows },
      ask: (row) => { void ask(row) },
      status: missing ? `${finished.label}: ${finished.status === 'refused' ? words.refused : words.unknown}` : undefined,
      refresh: missing || rows.some((row) => row.status !== 'available') ? restart : undefined
    })
  }

  async function ask(row: SetupRow): Promise<void> {
    const reference = row.reference
    if (!visible() || busy || row.status !== 'available' || !reference) return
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
          return fail('unknown')
        }
        if (!visible()) return
        if (answer !== 'confirmed') return fail(answer)
        if (!valid()) return fail('expired')
        clearTimeout(timer)
        let outcome: SetupStatus
        try {
          outcome = await port.setupFinish(reference)
        } catch {
          if (!visible()) return
          cancelVisit()
          outcome = 'unknown'
        }
        if (!visible()) return
        const status = result(outcome === 'available' ? 'unknown' : outcome)
        await refresh({ ...row, status: outcome, reference: null }).catch(() => stop(`${status}. Could not refresh setup`))
      }
      show({
        review: {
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

  void refresh().catch(() => stop('Could not check agent setup'))
  return leave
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

export function AgentSetup({ port, session, opening, openings }: Visit): ReactNode {
  const [view, show] = useState<Display>({})
  const [store] = useState(() => deviceStore(typeof localStorage === 'undefined' ? null : localStorage))
  const [reveal, setReveal] = useState(false)
  const title = useId()
  const heading = useRef<HTMLHeadingElement>(null)
  const focus = useRef<HTMLDivElement>(null)
  const move = useRef(false)
  useLayoutEffect(() => {
    let leave: (() => void) | undefined
    let scope: Pick<SetupList, 'host_device_id' | 'environment_id'> | undefined
    const accepts = (list: SetupList) => {
      scope ??= { host_device_id: list.host_device_id, environment_id: list.environment_id }
      return scope.host_device_id === list.host_device_id && scope.environment_id === list.environment_id
    }
    const hide = () => {
      leave?.()
      leave = undefined
      show({})
      setReveal(false)
    }
    const restart = () => {
      hide()
      resume()
    }
    const resume = () => {
      if (document.visibilityState === 'hidden') hide()
      else leave ??= enter({ port, session, opening, openings }, show, accepts, restart)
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
  }, [port, session, opening, openings])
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
  const rows = list?.rows.filter((row) => row.status !== 'available' || row.reference) ?? []
  const hidden = (row: SetupRow) => list && row.status === 'available' && store.read(dismissal(list, row)) === '1'
  const shown = rows.filter((row) => reveal || !hidden(row))
  const guard = useEntryPress({ names: shown.map((row) => row.plugin_id), live: Boolean(ask) })
  const ownerGuard = useEntryPress({ names: review ? [review.request.reference] : [], live: Boolean(review) })
  if (!status && !review && !rows.length) return null
  return (
    <div className="m-setup" role="group" aria-label="Agent setup" tabIndex={-1} ref={focus}>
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
      {shown.some((row) => row.status === 'available') ? <p>Found on this host</p> : null}
      {list && ask
        ? shown.map((row) =>
            row.status !== 'available' ? (
              <p key={row.plugin_id} role="status">{row.label}: {words[row.status]}</p>
            ) : (
              <div className="m-setup-row" key={row.plugin_id}>
                <CommitButton
                  guard={guard}
                  data-command={row.plugin_id}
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
      {refresh ? (
        <Button tone="quiet" onClick={() => {
          move.current = true
          refresh()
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
