import { useLayoutEffect, useRef, useState, type ReactNode } from 'react'

import { Button, CommitButton } from '../../components/ui'
import type { ConfirmationRequest, HostPort, LaunchSurfaceReading, SetupList, SetupRow, SetupStatus } from '../../host/port'
import type { Openings } from '../../model/openings'
import { ConfirmationDetails, confirmLabel } from '../../pairing/Confirmations'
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

interface Visit {
  readonly port: Port
  readonly session: string
  readonly openings: Pick<Openings, 'tokenOf'>
  readonly opening: string
}

interface Review {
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
function enter({ port, session, opening, openings }: Visit, show: (view: Display) => void): () => void {
  let current = true
  let visit: string | null = null
  let busy = false
  let deadline = 0
  let timer: ReturnType<typeof setTimeout> | undefined
  const visible = () => current && openings.tokenOf(session) === opening && document.visibilityState !== 'hidden'
  const cancel = (id: string) => {
    void port.setupCancel(id).catch(() => undefined)
  }
  const leave = () => {
    current = false
    clearTimeout(timer)
    if (visit !== null) cancel(visit)
    visit = null
  }
  const stop = (status: string) => {
    if (!visible()) return
    leave()
    show({ status })
  }

  async function refresh(status?: string, finished?: string): Promise<void> {
    if (!visible()) return
    // Native references last two minutes at most, including the list round trip.
    deadline = Date.now() + 120_000
    const list = await port.setupList(session, opening)
    if (!visible()) {
      cancel(list.visit)
      return
    }
    visit = list.visit
    const rows = list.rows.filter((row) => row.plugin_id !== finished)
    const remaining = deadline - Date.now()
    if (remaining <= 0) return stop(status ?? words.excluded)
    if (rows.some((row) => row.status === 'available' && row.reference)) {
      timer = setTimeout(() => stop(status ?? words.excluded), remaining)
    }
    busy = false
    show({
      list: { ...list, rows },
      ask: (row) => { void ask(row) },
      ...(status ? { status } : {})
    })
  }

  async function ask(row: SetupRow): Promise<void> {
    const reference = row.reference
    if (!visible() || busy || row.status !== 'available' || !reference) return
    if (Date.now() >= deadline) return stop(words.excluded)
    busy = true
    const result = (outcome: Outcome) => `${row.label}: ${words[outcome]}`
    const pending = { status: result('pending') }
    show(pending)
    try {
      const view = await port.setupAsk(reference)
      if (!visible()) return
      const request = view.requests[0]
      const label = confirmLabel(view.ceremony)
      const refuse = () => stop(result('refused'))
      if (view.requests.length !== 1 || !request?.checkable || !request.reference || !label) return refuse()
      const expiry = Math.min(request.expires_at_ms, deadline)
      const valid = () => expiry > Date.now()
      if (!valid()) return refuse()
      let decided = false
      clearTimeout(timer)
      timer = setTimeout(refuse, expiry - Date.now())
      async function confirm(): Promise<void> {
        if (!visible() || decided || !request || !reference) return
        decided = true
        if (!valid()) return refuse()
        show(pending)
        try {
          const answer = await port.ownerConfirmationReview(request.reference)
          if (!visible()) return
          if (answer !== 'confirmed' || !valid()) return stop(result(answer === 'unknown' ? 'unknown' : 'refused'))
          clearTimeout(timer)
          const outcome = await port.setupFinish(reference)
          if (!visible()) return
          const status = result(outcome === 'available' ? 'unknown' : outcome)
          show({ status })
          await refresh(status, row.plugin_id).catch(() => stop(status))
        } catch {
          stop(result('unknown'))
        }
      }
      show({
        review: {
          request,
          label,
          confirm: () => { void confirm() },
          cancel: () => stop(`${row.label}: Setup cancelled`)
        }
      })
    } catch {
      stop(result('unknown'))
    }
  }

  void refresh().catch(() => leave())
  return leave
}

export function AgentSetup({ port, session, opening, openings }: Visit): ReactNode {
  const [view, show] = useState<Display>({})
  const [store] = useState(() => deviceStore(typeof localStorage === 'undefined' ? null : localStorage))
  const [reveal, setReveal] = useState(false)
  const focus = useRef<HTMLDivElement>(null)
  const move = useRef(false)
  useLayoutEffect(() => {
    let leave: (() => void) | undefined
    const hide = () => {
      leave?.()
      leave = undefined
      show({})
      setReveal(false)
    }
    const resume = () => {
      if (document.visibilityState === 'hidden') hide()
      else leave ??= enter({ port, session, opening, openings }, show)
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
  useLayoutEffect(() => {
    if (move.current && focus.current) {
      focus.current.focus()
      move.current = false
    }
  })
  const { list, review, status, ask } = view
  const rows = list?.rows.filter((row) => row.status !== 'excluded' && (row.status !== 'available' || row.reference)) ?? []
  const hidden = (row: SetupRow) => list && row.status === 'available' && store.read(dismissal(list, row)) === '1'
  const shown = rows.filter((row) => reveal || !hidden(row))
  const guard = useEntryPress({ names: shown.map((row) => row.plugin_id), live: Boolean(ask) })
  const ownerGuard = useEntryPress({ names: review ? [review.request.reference] : [], live: Boolean(review) })
  if (!status && !review && !rows.length) return null
  return (
    <div className="m-setup" tabIndex={-1} ref={focus}>
      {status ? <p role="status">{status}</p> : null}
      {review ? (
        <>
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
        </>
      ) : null}
      {shown.some((row) => row.status === 'available') ? <p>Found on this computer</p> : null}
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
