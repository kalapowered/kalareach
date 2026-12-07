/**
 * The screens of a phone's first launch, drawn over the pairing flow's own state.
 *
 * Pairing is the only thing a phone with no host shows: how to start, the value to compare, the
 * confirmation, and then one question about notifications. The state, its checks and every call
 * to native code stay in `PairingFlow`; these screens are handed what to show and the handlers to
 * call (`PairingModel`), and set nothing of their own beyond which of two entry views is open.
 */

import { Fragment, useEffect, useRef, useState, type KeyboardEvent, type ReactNode } from 'react'

import { sayingAddresses } from '../../components/ServiceAddress'
import { Button } from '../../components/ui'
import { useApp } from '../../app/state'
import { failureMessage, type HostRow } from '../../host/port'
import { usePairingModel, type PairingModel } from '../../pairing/PairingFlow'
import { VerificationValue } from '../../pairing/VerificationValue'
import {
  actionLabel,
  failureAlternatives,
  failureSentence,
  failureWords,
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
  shortFailure
} from './words'
import './first-run.css'

/** The page of a first-launch screen: a heading, what it says, and the controls at the thumb. */
function Page({
  title,
  titleId,
  children,
  actions,
  mark,
  center = false,
  focusHeading = true
}: {
  readonly title: string
  readonly titleId: string
  readonly children?: ReactNode
  readonly actions?: ReactNode
  /** A picture above the heading. It says nothing the heading does not. */
  readonly mark?: ReactNode
  readonly center?: boolean
  /** Whether the heading takes focus when the screen appears, so a screen reader reads the state. */
  readonly focusHeading?: boolean
}): ReactNode {
  const heading = useRef<HTMLHeadingElement>(null)
  useEffect(() => {
    if (focusHeading) heading.current?.focus({ preventScroll: true })
  }, [focusHeading])
  return (
    <main className="first-run-page" data-center={center} aria-labelledby={titleId}>
      <div className="first-run-body">
        {mark}
        <h1 id={titleId} ref={heading} tabIndex={-1} className="first-run-title">
          {title}
        </h1>
        {children}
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
  // Whether the typed-code view is open: the only thing these screens hold of their own. It stays
  // open across an attempt, so a failure that asks for the code again returns to the field.
  const [entering, setEntering] = useState(false)
  const { view } = model
  const state = view.state
  const showsPaired = model.screen === 'paired'
  const status = (
    <p className="visually-hidden" role="status" aria-live="polite">
      {model.announcement}
    </p>
  )

  let screen: ReactNode
  if (showsPaired) {
    const host = state.state === 'paired' ? state.host : null
    screen = (
      <Page
        title={`Paired with ${host?.name ?? 'your computer'}`}
        titleId="first-run-paired"
        center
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
          {model.pairedLine}
        </p>
      </Page>
    )
  } else if (state.state === 'awaiting_approval') {
    screen = (
      <Page
        title="Check the value"
        titleId="first-run-awaiting"
        actions={
          <Button tone="quiet" data-testid="stop-waiting" {...model.stopControl} onClick={model.stopWaiting}>
            Stop waiting
          </Button>
        }
      >
        <p className="first-run-lead">{COMPARE_VALUE}</p>
        <div className="first-run-value">
          <VerificationValue value={state.value} />
        </div>
        <p className="first-run-note" data-testid="grant-line">
          {model.grantLine}
        </p>
        <p className="first-run-waiting tabular" role="status" data-testid="waiting-line">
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
        actions={
          <Button tone="quiet" data-testid="stop-waiting" {...model.stopControl} onClick={model.stopWaiting}>
            Stop waiting
          </Button>
        }
      >
        {state.value !== null ? (
          <>
            <p className="first-run-lead">{COMPARE_VALUE}</p>
            <div className="first-run-value">
              <VerificationValue value={state.value} />
            </div>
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
    screen = (
      <PastedScreen model={model} />
    )
  } else if (entering) {
    screen = (
      <EnterCode
        model={model}
        back={() => {
          setEntering(false)
        }}
      />
    )
  } else {
    screen = (
      <Start
        model={model}
        enter={() => {
          setEntering(true)
        }}
      />
    )
  }
  return (
    <>
      {status}
      <Fragment key={`${state.state}:${model.screen}`}>{screen}</Fragment>
    </>
  )
}

/** The first screen: how to start, and the two ways in. */
function Start({
  model,
  enter
}: {
  readonly model: PairingModel
  readonly enter: () => void
}): ReactNode {
  const hasCamera = model.view.sources.camera
  return (
    <Page
      title="Pair your computer"
      titleId="first-run-pair"
      focusHeading={false}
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
  back
}: {
  readonly model: PairingModel
  readonly back: () => void
}): ReactNode {
  const { codeField } = model
  const field = useRef<HTMLInputElement>(null)
  // The field takes focus as the view opens, and a code kept after a refusal is selected, so that
  // the next typing replaces it.
  useEffect(() => {
    field.current?.focus()
    field.current?.select()
  }, [])
  return (
    <Page
      title="Enter code"
      titleId="first-run-enter"
      focusHeading={false}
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

/** One short sentence for an invitation that could not be brought in, and what to do about it. */
function IntakeFailure({ model }: { readonly model: PairingModel }): ReactNode {
  const { intakeFailure, service } = model
  if (intakeFailure === null) return null
  const words = failureWords({ kind: intakeFailure.kind }, service, 'code', intakeFailure.from)
  return (
    <div className="first-run-problem" role="alert" data-testid="paste-failure">
      <p>{shortFailure(intakeFailure.kind, words.action)}</p>
      {intakeFailure.kind === 'camera_denied' ? (
        <Button tone="quiet" data-testid="open-settings" onClick={model.openSettings}>
          Open Settings
        </Button>
      ) : null}
      <Details>{sayingAddresses(words.sentence, [service])}</Details>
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
      <div
        onKeyDown={(event: KeyboardEvent) => {
          if (event.key === 'Escape') cancel()
        }}
      >
        <p className="first-run-lead" data-testid="invitation-summary">
          {model.invitationLine}
        </p>
      </div>
    </Page>
  )
}

/** An attempt that ended: one short sentence, the way to try again, and the long words behind Details. */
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
  const { action } = failureWords(failure, named, mode, model.reading)
  const alternatives = failureAlternatives(failure)
  return (
    <Page
      title="Pairing did not finish"
      titleId="first-run-ended"
      actions={
        <Button
          tone="primary"
          data-testid="failure-action"
          {...model.stopControl}
          onClick={() => {
            model.next(action)
          }}
        >
          {actionLabel(action, model.reading)}
        </Button>
      }
    >
      <p className="first-run-lead" role="alert" data-testid="failure-short">
        {shortFailure(failure.kind, action)}
      </p>
      <Details>
        <span data-testid="failure-sentence">
          {sayingAddresses(failureSentence(failure, named, mode, model.reading), [named])}
        </span>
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
 * The one screen that asks for notifications, once a host is paired. Turning them on raises the
 * system's own question; "Not now" raises nothing. A refusal shows one line with the way to the
 * system's settings.
 */
export function NotifyScreen({
  host,
  onDone
}: {
  readonly host: HostRow
  /** Called when the person has chosen, or when the question has no place on this device. */
  readonly onDone: () => void
}): ReactNode {
  const { say } = useApp()
  const { view, enable, openSettings } = useNotifications()
  const [failure, setFailure] = useState<string | null>(null)
  const row = view?.hosts.find((each) => each.reference === host.reference)
  const state = row?.state ?? 'off'
  const unavailable = view !== null && !view.available
  const already = state === 'on'
  useEffect(() => {
    // A device that has no notifications, or a host that already has them on, has no question to ask.
    if (unavailable || already) onDone()
  }, [unavailable, already, onDone])

  const turnOn = () => {
    setFailure(null)
    enable(host.reference, row?.unknown?.action_id).catch((error: unknown) => {
      setFailure(failureMessage(error))
    })
  }
  const notNow = onDone
  const blocked = state === 'needs_attention'
  const line = failure ?? (blocked ? (row?.settings === true ? NOTIFY_BLOCKED : NOTIFY_FAILED) : null)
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
            onClick={turnOn}
          >
            {blocked ? 'Try again' : 'Turn on notifications'}
          </Button>
          <Button tone="quiet" data-testid="notifications-later" onClick={notNow}>
            Not now
          </Button>
        </>
      }
    >
      {line === null ? null : (
        <div className="first-run-problem first-run-hint" role="alert" data-testid="notifications-failure">
          <p>{line}</p>
          {blocked && row?.settings === true ? (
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
