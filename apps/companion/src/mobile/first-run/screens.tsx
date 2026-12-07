/**
 * The screens of a phone's first launch, drawn over the pairing flow's own state.
 *
 * Pairing is the only thing a phone with no host shows: how to start, the value to compare, the
 * confirmation, and then one question about notifications. The state, its checks and every call
 * to native code stay in `PairingFlow`; these screens are handed what to show and the handlers to
 * call (`PairingModel`), and set nothing of their own beyond which of two entry views is open and
 * which page of the confirmation is held.
 */

import {
  Fragment,
  useEffect,
  useRef,
  useState,
  type KeyboardEvent,
  type MouseEvent,
  type ReactNode
} from 'react'

import { sayingAddresses, ServiceAddress } from '../../components/ServiceAddress'
import { Button } from '../../components/ui'
import { useApp } from '../../app/state'
import { failureMessage, type HostRow } from '../../host/port'
import { usePairingModel, type PairingModel } from '../../pairing/PairingFlow'
import { VerificationValue } from '../../pairing/VerificationValue'
import {
  actionLabel,
  failureAlternatives,
  STOP_LATE_WORDS,
  timeLeft,
  UNTIL_THEN
} from '../../pairing/words'
import { useNotifications } from '../model/push'
import {
  COMPARE_VALUE,
  LOST_CONNECTION,
  NOTIFY_BLOCKED,
  NOTIFY_FAILED,
  NOTIFY_TITLE,
  shownFailure
} from './words'
import './first-run.css'

/** The line that says what a stop is doing, which the controls that wait on a stop point at. */
function StopLine({ model }: { readonly model: PairingModel }): ReactNode {
  return (
    <p
      id={model.stopLineId}
      role="status"
      data-testid="stop-line"
      data-late={model.stopWords === STOP_LATE_WORDS}
      className="first-run-stop-line"
    >
      {model.stopWords}
    </p>
  )
}

/** The page of a first-launch screen: a heading, what it says, and the controls at the thumb. */
function Page({
  title,
  titleId,
  children,
  actions,
  mark,
  stop,
  center = false,
  focusHeading = true,
  onKeyDown
}: {
  readonly title: string
  readonly titleId: string
  readonly children?: ReactNode
  readonly actions?: ReactNode
  /** A picture above the heading. It says nothing the heading does not. */
  readonly mark?: ReactNode
  /** Given by a page whose controls wait on a stop: it draws the line that says what the stop does. */
  readonly stop?: PairingModel
  readonly center?: boolean
  /** Whether the heading takes focus when the screen appears, so a screen reader reads the state. */
  readonly focusHeading?: boolean
  readonly onKeyDown?: (event: KeyboardEvent) => void
}): ReactNode {
  const heading = useRef<HTMLHeadingElement>(null)
  useEffect(() => {
    // A new screen starts at its top: the screen before it may have been scrolled.
    const root = document.scrollingElement ?? document.documentElement
    root.scrollTop = 0
    if (focusHeading) heading.current?.focus({ preventScroll: true })
  }, [focusHeading])
  return (
    <main className="first-run-page" data-center={center} aria-labelledby={titleId} onKeyDown={onKeyDown}>
      <div className="first-run-body">
        {mark}
        <h1 id={titleId} ref={heading} tabIndex={-1} className="first-run-title">
          {title}
        </h1>
        {children}
        {stop === undefined ? null : <StopLine model={stop} />}
      </div>
      {actions === undefined ? null : <div className="first-run-actions">{actions}</div>}
    </main>
  )
}

/** The pairing screens, by the state native code reports. */
export function PairScreens({
  onPaired
}: {
  /** Called once the attempt has ended after the host's confirmation, for the next step. */
  readonly onPaired: () => void
}): ReactNode {
  const model = usePairingModel()
  // Whether the typed-code view is open. It stays open across an attempt, so a failure that asks for
  // the code again returns to the field.
  const [entering, setEntering] = useState(false)
  // The page of the confirmation, kept from the moment the host confirms until `onPaired` has run:
  // native code may publish the first screen again before the stop that Continue asks for answers.
  const [confirmed, setConfirmed] = useState<{ readonly title: string; readonly line: string } | null>(
    null
  )
  // Whether an attempt has begun on this screen, so that a view that comes back after one takes
  // focus, and the first view of the first launch does not.
  const [attempted, setAttempted] = useState(false)
  const { view } = model
  const state = view.state
  if (confirmed === null && model.screen === 'paired' && state.state === 'paired') {
    setConfirmed({
      title: `Paired with ${state.host.name ?? 'your computer'}`,
      line: model.pairedLine ?? ''
    })
  }
  if (!attempted && (state.state !== 'idle' || model.screen !== 'entry')) setAttempted(true)

  // A phone that already holds a paired host and stands at the entry again has nothing left to pair:
  // it goes on to the question. The confirmation's own page goes on by its Continue.
  const holdsHost = view.hosts.length > 0
  const atEntry = model.screen === 'entry'
  const holding = confirmed !== null
  useEffect(() => {
    if (holdsHost && atEntry && !holding) onPaired()
  }, [holdsHost, atEntry, holding, onPaired])

  const status = (
    <p className="visually-hidden" role="status" aria-live="polite">
      {model.announcement}
    </p>
  )

  let screen: ReactNode
  if (confirmed !== null) {
    screen = (
      <Page
        title={confirmed.title}
        titleId="first-run-paired"
        center
        stop={model}
        mark={
          <span className="first-run-check" aria-hidden="true">
            <svg width="36" height="36" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.5" strokeLinecap="round" strokeLinejoin="round">
              <path d="M5 12.5l4.5 4.5L19 7.5" />
            </svg>
          </span>
        }
        actions={
          <Button
            tone="primary"
            data-testid="pairing-done"
            {...model.stopControl}
            onClick={() => {
              model.finish(onPaired)
            }}
          >
            Continue
          </Button>
        }
      >
        <p className="first-run-note" data-testid="paired-line">
          {confirmed.line}
        </p>
      </Page>
    )
  } else if (state.state === 'awaiting_approval') {
    screen = (
      <Page
        title="Check the value"
        titleId="first-run-awaiting"
        stop={model}
        actions={
          <Button tone="quiet" data-testid="stop-waiting" {...model.stopControl} onClick={model.stopWaiting}>
            Stop waiting
          </Button>
        }
      >
        <div className="first-run-value">
          <VerificationValue value={state.value} />
        </div>
        <p className="first-run-lead">{COMPARE_VALUE}</p>
        <p className="first-run-note" data-testid="grant-line">
          {model.grantLine}
        </p>
        <p className="first-run-waiting tabular" data-testid="waiting-line">
          Waiting for your computer
          {state.expires_at_ms !== null ? `, ${timeLeft(state.expires_at_ms, model.now)}` : ''}
        </p>
      </Page>
    )
  } else if (state.state === 'reconnecting') {
    screen = (
      <Page
        title={state.value !== null ? 'Check the value' : 'Reaching your computer'}
        titleId="first-run-reconnecting"
        stop={model}
        actions={
          <Button tone="quiet" data-testid="stop-waiting" {...model.stopControl} onClick={model.stopWaiting}>
            Stop waiting
          </Button>
        }
      >
        {state.value !== null ? (
          <>
            <div className="first-run-value">
              <VerificationValue value={state.value} />
            </div>
            <p className="first-run-lead">{COMPARE_VALUE}</p>
          </>
        ) : null}
        <p className="first-run-waiting" role="status" data-testid="pairing-status">
          {LOST_CONNECTION}
        </p>
      </Page>
    )
  } else if (state.state === 'working') {
    screen = (
      <Page title="Pairing" titleId="first-run-working" center>
        <p className="first-run-waiting" role="status" data-testid="pairing-status">
          {model.workingLine}
        </p>
      </Page>
    )
  } else if (state.state === 'ended') {
    screen = <Ended model={model} failure={state.failure} mode={state.mode} service={state.service} />
  } else if (model.screen === 'pasted') {
    screen = <PastedScreen model={model} />
  } else if (model.serviceForm !== null) {
    screen = <ServiceScreen model={model} />
  } else if (entering) {
    screen = (
      <EnterCode
        model={model}
        returned={attempted}
        back={() => {
          setEntering(false)
        }}
      />
    )
  } else {
    screen = (
      <Start
        model={model}
        returned={attempted}
        enter={() => {
          setEntering(true)
        }}
      />
    )
  }
  // A screen is drawn anew when the state it shows changes; the held page of the confirmation stays
  // one screen whatever native code publishes beneath it.
  const shown = confirmed !== null ? 'confirmed' : `${state.state}:${model.screen}:${model.serviceForm === null}`
  return (
    <>
      {status}
      <Fragment key={shown}>{screen}</Fragment>
    </>
  )
}

/** The first screen: how to start, and the two ways in. */
function Start({
  model,
  returned,
  enter
}: {
  readonly model: PairingModel
  /** The view is back after an attempt, and says so to a screen reader by taking focus. */
  readonly returned: boolean
  readonly enter: () => void
}): ReactNode {
  const hasCamera = model.view.sources.camera
  return (
    <Page
      title="Pair your computer"
      titleId="first-run-pair"
      focusHeading={returned}
      actions={
        <>
          {hasCamera ? (
            <Button tone="primary" data-testid="scan-code" disabled={model.taking} onClick={model.scan}>
              Scan code
            </Button>
          ) : null}
          <Button
            tone={hasCamera ? 'default' : 'primary'}
            data-testid="enter-code"
            onClick={enter}
          >
            Enter code
          </Button>
        </>
      }
    >
      <p className="first-run-lead">
        On your computer, run <code>kr pair</code>
      </p>
      <IntakeFailure model={model} />
    </Page>
  )
}

/** The typed-code view: the field, and the other two ways to bring an invitation in. */
function EnterCode({
  model,
  returned,
  back
}: {
  readonly model: PairingModel
  /** The view is back after an attempt: its heading takes focus, and the field waits for a touch. */
  readonly returned: boolean
  readonly back: () => void
}): ReactNode {
  const { codeField } = model
  const field = useRef<HTMLInputElement>(null)
  // The field takes focus as the view opens, so that the person can type at once; a view that comes
  // back after an attempt says where it is first.
  useEffect(() => {
    if (returned) return
    field.current?.focus()
    field.current?.select()
  }, [returned])
  return (
    <Page
      title="Enter code"
      titleId="first-run-enter"
      focusHeading={returned}
      actions={
        <>
          <Button
            tone="primary"
            data-testid="pair"
            disabled={!model.codeIsComplete}
            onClick={model.pair}
          >
            Pair
          </Button>
          <div className="first-run-more">
            <Button tone="quiet" data-testid="paste-invitation" disabled={model.taking} onClick={model.paste}>
              Paste invitation
            </Button>
            {model.view.sources.photo ? (
              <Button tone="quiet" data-testid="choose-photo" disabled={model.taking} onClick={model.choosePhoto}>
                Choose a photo
              </Button>
            ) : null}
            <Button tone="quiet" data-testid="enter-back" onClick={back}>
              Back
            </Button>
          </div>
        </>
      }
    >
      <form
        className="first-run-form"
        onSubmit={(event) => {
          event.preventDefault()
          model.pair()
        }}
      >
        <label htmlFor="first-run-code" className="first-run-label">
          Pairing code
        </label>
        <input
          id="first-run-code"
          ref={field}
          className="first-run-code mono"
          data-testid="code-input"
          value={codeField.value}
          placeholder="XXXX-XXX-XXX"
          autoCapitalize="off"
          autoCorrect="off"
          autoComplete="off"
          spellCheck={false}
          enterKeyHint="go"
          aria-invalid={model.codeError !== null}
          aria-describedby={model.codeError !== null ? 'first-run-code-problem' : undefined}
          onCompositionStart={codeField.onCompositionStart}
          onCompositionEnd={(event) => {
            codeField.onCompositionEnd(event.currentTarget.value)
          }}
          onChange={(event) => {
            codeField.onChange(event.target.value)
          }}
        />
        {model.codeError !== null ? (
          <p id="first-run-code-problem" className="first-run-problem" role="alert">
            {model.codeError}
          </p>
        ) : null}
      </form>
      <IntakeFailure model={model} />
    </Page>
  )
}

/** The page that changes the service codes go through, drawn for the one failure that asks for it. */
function ServiceScreen({ model }: { readonly model: PairingModel }): ReactNode {
  return (
    <Page
      title="Change the pairing service"
      titleId="first-run-service"
      actions={
        <Button tone="quiet" data-testid="service-back" onClick={model.closeServiceForm}>
          Back
        </Button>
      }
    >
      <p className="first-run-lead">
        Codes go through <ServiceAddress host={model.service} testId="service-current" />
      </p>
      <div className="first-run-service">{model.serviceForm}</div>
    </Page>
  )
}

/** One short sentence for an invitation that could not be brought in, and what to do about it. */
function IntakeFailure({ model }: { readonly model: PairingModel }): ReactNode {
  const { intakeFailure, service } = model
  if (intakeFailure === null) return null
  const shown = shownFailure(
    { kind: intakeFailure.kind, tries_left: null },
    service,
    'code',
    intakeFailure.from
  )
  return (
    <div className="first-run-problem" role="alert" data-testid="paste-failure">
      <p>{shown.sentence}</p>
      {intakeFailure.kind === 'camera_denied' ? (
        <Button tone="quiet" data-testid="open-settings" onClick={model.openSettings}>
          Open Settings
        </Button>
      ) : null}
      {shown.long === null ? null : <Details>{sayingAddresses(shown.long, [service])}</Details>}
    </div>
  )
}

/** What a pasted invitation is, and the choice to use it or not. */
function PastedScreen({ model }: { readonly model: PairingModel }): ReactNode {
  const cancel = () => {
    model.finish()
  }
  return (
    <Page
      title="Pair with this invitation?"
      titleId="first-run-pasted"
      stop={model}
      onKeyDown={(event) => {
        if (event.key === 'Escape') cancel()
      }}
      actions={
        <>
          <Button tone="primary" data-testid="pair-invitation" onClick={model.pairInvitation}>
            Pair
          </Button>
          <Button tone="quiet" data-testid="cancel-invitation" {...model.stopControl} onClick={cancel}>
            Cancel
          </Button>
        </>
      }
    >
      <p className="first-run-lead" data-testid="invitation-summary">
        {model.invitationLine}
      </p>
    </Page>
  )
}

/** An attempt that ended: one short sentence, the way to go on, and the long words behind Details. */
function Ended({
  model,
  failure,
  mode,
  service
}: {
  readonly model: PairingModel
  readonly failure: Extract<PairingModel['view']['state'], { state: 'ended' }>['failure']
  readonly mode: 'code' | 'direct'
  readonly service: string | null
}): ReactNode {
  const named = service ?? model.service
  const shown = shownFailure(failure, named, mode, model.reading)
  const alternatives = failureAlternatives(failure)
  return (
    <Page
      title="Pairing did not finish"
      titleId="first-run-ended"
      stop={model}
      actions={
        <Button
          tone="primary"
          data-testid="failure-action"
          {...model.stopControl}
          onClick={() => {
            model.next(shown.action)
          }}
        >
          {actionLabel(shown.action, model.reading)}
        </Button>
      }
    >
      <p className="first-run-lead" role="alert" data-testid="failure-short">
        {sayingAddresses(shown.sentence, [named])}
      </p>
      {shown.long === null && alternatives.length === 0 ? null : (
        <Details>
          {shown.long === null ? null : (
            <span data-testid="failure-sentence">{sayingAddresses(shown.long, [named])}</span>
          )}
          {alternatives.length > 0 ? (
            <span className="first-run-alternatives" data-testid="failure-alternatives">
              <span id="first-run-until-then" aria-hidden="true">
                {UNTIL_THEN}
              </span>
              <ul aria-labelledby="first-run-until-then">
                {alternatives.map((path, at) => (
                  <li key={at}>{path}</li>
                ))}
              </ul>
            </span>
          ) : null}
        </Details>
      )}
    </Page>
  )
}

/** The long words, closed until the person asks for them. */
function Details({ children }: { readonly children: ReactNode }): ReactNode {
  return (
    <details className="first-run-details">
      <summary>Details</summary>
      <div className="first-run-details-body">{children}</div>
    </details>
  )
}

/**
 * What a pointer press must have done for its click to count on a control. A tap that began on the
 * screen before may end on this one, because the control under the finger changed between the press
 * and the release: that click counts for nothing. A key or an assistive technology clicks with no
 * press at all (`detail` is 0), and counts.
 */
function usePressBegunHere(): {
  readonly onPointerDown: () => void
  readonly onPointerCancel: () => void
  readonly counts: (event: MouseEvent) => boolean
} {
  const began = useRef(false)
  return {
    onPointerDown: () => {
      began.current = true
    },
    onPointerCancel: () => {
      began.current = false
    },
    counts: (event) => {
      const here = began.current
      began.current = false
      return event.detail === 0 || here
    }
  }
}

/**
 * The one screen that asks for notifications, once a host is paired. Turning them on raises the
 * system's own question; "Not now" raises nothing. A refusal shows one line with the way to the
 * system's settings, and the screen reads where notifications stand again when the person comes
 * back from them.
 */
export function NotifyScreen({
  host,
  onDone
}: {
  readonly host: HostRow
  /** Called when the person has chosen, or when the question has no place on this device. */
  readonly onDone: () => void
}): ReactNode {
  const { port, say } = useApp()
  const { view, enable, openSettings } = useNotifications()
  const [failure, setFailure] = useState<string | null>(null)
  const turnOnPress = usePressBegunHere()
  const notNowPress = usePressBegunHere()
  const row = view?.hosts.find((each) => each.reference === host.reference)
  const state = row?.state ?? 'off'
  const unavailable = view !== null && !view.available
  const already = state === 'on'
  useEffect(() => {
    // A device that has no notifications, or a host that already has them on, has no question to ask.
    if (unavailable || already) onDone()
  }, [unavailable, already, onDone])

  // The person who left for the system's settings comes back to this screen: what they changed there
  // is read again, so that the refusal clears and the question can go on.
  useEffect(() => {
    const back = () => {
      if (document.visibilityState === 'visible') port.pushRefresh().catch(() => undefined)
    }
    document.addEventListener('visibilitychange', back)
    return () => {
      document.removeEventListener('visibilitychange', back)
    }
  }, [port])

  const turnOn = (event: MouseEvent) => {
    if (!turnOnPress.counts(event)) return
    setFailure(null)
    enable(host.reference, row?.unknown?.action_id).catch((error: unknown) => {
      setFailure(failureMessage(error))
    })
  }
  const notNow = (event: MouseEvent) => {
    if (notNowPress.counts(event)) onDone()
  }
  const blocked = state === 'needs_attention'
  const unknown = row?.unknown !== undefined
  const settings = blocked && row?.settings === true
  // The system's refusal has its own short sentence. Any other stop speaks in native code's words,
  // and a registration that nobody knows the outcome of keeps them: they say what is not known.
  const words = row !== undefined && row.words !== '' ? row.words : NOTIFY_FAILED
  const line = failure ?? (blocked ? (settings && !unknown ? NOTIFY_BLOCKED : words) : null)
  return (
    <Page
      title={NOTIFY_TITLE}
      titleId="first-run-notify"
      actions={
        <>
          <Button
            tone="primary"
            data-testid="notifications-enable"
            disabled={view === null || state === 'working'}
            onPointerDown={turnOnPress.onPointerDown}
            onPointerCancel={turnOnPress.onPointerCancel}
            onClick={turnOn}
          >
            {blocked ? (unknown ? 'Register again' : 'Try again') : 'Turn on notifications'}
          </Button>
          <Button
            tone="quiet"
            data-testid="notifications-later"
            onPointerDown={notNowPress.onPointerDown}
            onPointerCancel={notNowPress.onPointerCancel}
            onClick={notNow}
          >
            Not now
          </Button>
        </>
      }
    >
      {line === null ? null : (
        <div className="first-run-problem first-run-hint" role="alert" data-testid="notifications-failure">
          <p>{line}</p>
          {settings ? (
            <Button
              tone="quiet"
              data-testid="notifications-settings"
              onClick={() => {
                openSettings().catch((error: unknown) => {
                  say(failureMessage(error), 'danger')
                })
              }}
            >
              Open Settings
            </Button>
          ) : null}
        </div>
      )}
    </Page>
  )
}
