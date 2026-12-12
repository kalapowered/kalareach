/**
 * Pairing this computer with a host.
 *
 * One column, read top to bottom: how to pair, then the attempt, then the hosts this computer is
 * already paired with. Native code runs the attempt and tells this component where it has got to;
 * the component draws that state and nothing else. The one secret the page ever holds is the code a
 * person types, and only in its field: native code parses it and never hands it back, and an
 * invitation pasted from the clipboard is read in native code and never reaches the page.
 *
 * Each state change moves focus to the new state's heading, so a screen reader reads the state
 * rather than the person having to look for it. Nothing spins: while native code works, one status
 * line says what it is doing, and while the page waits for a person the countdown is the only thing
 * that changes. While a stop waits for its answer, one line at the foot of the column says so, and
 * says after ten seconds that the stop has not been confirmed; every control that asks for a stop is
 * inert until the answer comes. While a stop waits, the line is empty only at the entry after a stop
 * that began on another screen, where the entry itself shows that the stop has taken effect.
 */

import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useId,
  useRef,
  useState,
  type ReactNode,
  type RefObject
} from 'react'

import { HostMark } from '../components/HostMark'
import { sayingAddresses, ServiceAddress, spokenAddress } from '../components/ServiceAddress'
import { TechnicalWord } from '../components/TechnicalWord'
import { Button, Card, StatusLine, Switch } from '../components/ui'
import { useApp } from '../app/state'
import {
  failureMessage,
  type AttemptState,
  type WaitlessKind,
  type HostRow,
  type IntakeView,
  type InvitationSummary,
  type PairedHostView,
  type PairingFailure,
  type PairingView
} from '../host/port'
import type { Notifications } from '../mobile/model/push'
import { ListedComputers } from './ListedComputers'
import { SetupGuideAddress } from './SetupGuideAddress'
import { usePairingStopBack } from './stopBack'
import { VerificationValue } from './VerificationValue'
import {
  actionLabel,
  choiceUnreadWords,
  clockTime,
  codeComplete,
  codeProblem,
  failureAlternatives,
  failureSentence,
  failureWords,
  listUnreadWords,
  minutesLeft,
  readingFrom,
  STOP_LATE_MS,
  STOP_LATE_WORDS,
  STOPPING_WORDS,
  timeLeft,
  triesTheCodeAgain,
  UNTIL_THEN,
  type AttemptMode,
  type NextAction,
  type Reading
} from './words'

/**
 * A stop that has been asked for and has not answered. `late` is whether ten seconds have passed,
 * and `fromIdle` whether the screen was already at its start when the stop was pressed, as a pasted
 * invitation's is: such a screen is no sign that the stop has taken effect.
 */
interface Stopping {
  readonly late: boolean
  readonly fromIdle: boolean
}

/**
 * What a control that asks for a stop carries while one is in flight: inert, and described by the
 * line that says why. It is not disabled, because a disabled button loses the focus a keyboard or a
 * screen reader is on.
 */
export interface StopControl {
  readonly 'aria-disabled': boolean
  readonly 'aria-describedby'?: string
}

/** Which of the column's states is showing. */
export type PairingScreen =
  | 'entry'
  | 'pasted'
  | 'working'
  | 'awaiting'
  | 'reconnecting'
  | 'paired'
  | 'ended'
type Screen = PairingScreen

function screenOf(view: PairingView): Screen {
  switch (view.state.state) {
    case 'idle':
      return view.invitation ? 'pasted' : 'entry'
    case 'working':
      return 'working'
    case 'awaiting_approval':
      return 'awaiting'
    case 'reconnecting':
      return 'reconnecting'
    case 'paired':
      return 'paired'
    case 'ended':
      return 'ended'
  }
}

/**
 * Whether `view` shows the typed code spent. It is the one secret the page holds, and only until
 * pairing ends: once the attempt pairs, or ends in a way no second try of the same code can mend,
 * it leaves the field.
 */
function spends(view: PairingView): boolean {
  const { state } = view
  return (
    state.state === 'paired' ||
    (state.state === 'ended' &&
      !triesTheCodeAgain(
        failureWords(state.failure, state.service ?? view.origin.host, state.mode).action
      ))
  )
}

/** " until 14:30", or nothing for a grant that does not end. */
function until(ms: number | null): string {
  return ms === null ? '' : ` until ${clockTime(ms)}`
}

/** The first letter of `words` as a capital, for a sentence that starts with it. */
function capitalised(words: string): string {
  return words.charAt(0).toUpperCase() + words.slice(1)
}

/** What a paired host lets this device do, as the column's paired state says it. */
function pairedSentence(host: PairedHostView, thisDevice: string): string {
  const name = host.name ?? 'your computer'
  return host.owner
    ? `${capitalised(thisDevice)} is an owner of ${name}. You confirm sensitive changes here.`
    : `${capitalised(thisDevice)} can ${host.authority} on ${name}${until(host.grant_expires_at_ms)}.`
}

/** What a pasted invitation is, as the person is told before it is used. */
function invitationSummary(
  invitation: InvitationSummary,
  thisDevice: string,
  now: number
): ReactNode {
  if (invitation.mode === 'direct') {
    const expires =
      invitation.expires_at_ms !== null
        ? ` It expires in ${timeLeft(invitation.expires_at_ms, now).replace(' left', '')}.`
        : ''
    return `Code from a computer on your network. Once approved, ${thisDevice} can ${invitation.authority ?? 'view sessions'}${until(invitation.grant_expires_at_ms)}.${expires}`
  }
  return (
    <>
      Code for a computer that pairs through{' '}
      {invitation.origin_host === null ? 'another service' : <TechnicalWord text={invitation.origin_host} />}.
    </>
  )
}

/**
 * What a screen that is drawn in place of the column is given: what to show, and the handlers to
 * call. It is no way to set the attempt's state, to skip a check or to mark a host as paired: every
 * call goes to native code through the same handlers the column's own controls use, and the state
 * the screen shows is the state native code reports.
 */
export interface PairingModel {
  readonly view: PairingView
  readonly screen: PairingScreen
  /** The service the attempt goes through, by its host name. */
  readonly service: string
  /** Where this device brings an invitation in from first. */
  readonly reading: Reading
  /** The time the countdown is measured against. */
  readonly now: number
  /** Said once when the last minute of a wait begins, and empty otherwise. */
  readonly announcement: string
  /** What an approval would let this device do, as one sentence, while the host is asked. */
  readonly grantLine: string | null
  /** What the host lets this device do, once it has confirmed. */
  readonly pairedLine: string | null
  /** What a pasted invitation is, while one is held. */
  readonly invitationLine: ReactNode
  /** The one line that says what native code is doing while it works. */
  readonly workingLine: string
  readonly stopControl: StopControl
  /** What a stop says while it runs, and when it has not answered in time; empty when none runs. */
  readonly stopWords: string
  /** The id of the line that says it, which `stopControl` points at while a stop runs. */
  readonly stopLineId: string
  /**
   * The form that changes the service codes go through, while it is open; null otherwise. It is
   * the column's own form, with the column's own handlers.
   */
  readonly serviceForm: ReactNode
  /** Closes the service form without changing the service. */
  readonly closeServiceForm: () => void
  /** Whether a scanner, a picker or the pasteboard is being asked now. */
  readonly taking: boolean
  /** The kind of failure that bringing an invitation in ended with, and where it was brought from. */
  readonly intakeFailure: { readonly kind: WaitlessKind; readonly from: Reading } | null
  /** What is wrong with the typed code, or null. */
  readonly codeError: string | null
  /** What the code field is given. */
  readonly codeField: {
    readonly value: string
    readonly onChange: (typed: string) => void
    readonly onCompositionStart: () => void
    readonly onCompositionEnd: (typed: string) => void
  }
  /** Whether the typed code is complete enough to send. */
  readonly codeIsComplete: boolean
  readonly scan: () => void
  readonly choosePhoto: () => void
  readonly paste: () => void
  /** Checks the typed code and sends it. */
  readonly pair: () => void
  /** Sends the pasted invitation that is held. */
  readonly pairInvitation: () => void
  /** Ends the wait for the host, as the column's own control does. */
  readonly stopWaiting: () => void
  /** Ends the attempt that has finished, and goes on with `afterwards` when native code has answered. */
  readonly finish: (afterwards?: () => void) => void
  /** Does what a failure's next action says. */
  readonly next: (action: NextAction) => void
  readonly openSettings: () => void
}

const PairingModelContext = createContext<PairingModel | null>(null)

/** What the column holds, for the screens that `drawn` puts in its place. */
export function usePairingModel(): PairingModel {
  const model = useContext(PairingModelContext)
  if (model === null) throw new Error('usePairingModel is read outside a pairing flow that draws')
  return model
}

/**
 * The pairing screen's column.
 *
 * `chooseHost` is given where the application's commands may go to a paired host: a phone, which has
 * none of its own. It is called with the host's reference, and the host's row then offers the
 * choice. `forgetHost` is given with it: forgetting is this computer's own action, and a host that
 * revoked it is still listed here until it is forgotten.
 */
export function PairingFlow({
  chooseHost,
  forgetHost,
  notifications,
  focusTheField = true,
  device = 'computer',
  showBuiltInService = true,
  drawn
}: {
  readonly chooseHost?: (reference: string) => Promise<void>
  readonly forgetHost?: (reference: string) => Promise<void>
  /** Where each host's notifications stand, and how to turn them on: a phone has them. */
  readonly notifications?: Notifications
  /**
   * Whether the code field takes focus when the column is at its start. The desktop's pairing view
   * is a screen of its own and starts typing. On a phone the column is one place among four, and
   * focusing a field there would raise the keyboard over a screen the person only opened.
   */
  readonly focusTheField?: boolean
  /** What the person calls the device the application runs on, in the words that name it. */
  readonly device?: 'phone' | 'computer'
  /**
   * Whether the row that names the service codes go through is drawn while the built-in service is in
   * use and its form is closed. A service of the person's own is always named, and so is the built-in
   * one while its form is open: a phone leaves the row out, since the setting lives in Advanced.
   */
  readonly showBuiltInService?: boolean
  /**
   * What to draw in place of the column. The state, the checks and the calls to native code stay
   * here; what is drawn reads what to show and the handlers to call with `usePairingModel`.
   */
  readonly drawn?: ReactNode
} = {}): ReactNode {
  const { port, say } = useApp()
  const [view, setView] = useState<PairingView | null>(null)
  const [failure, setFailure] = useState<string | null>(null)
  const [code, setCode] = useState('')
  const [composing, setComposing] = useState(false)
  const [codeError, setCodeError] = useState<string | null>(null)
  const [pasteFailure, setPasteFailure] = useState<WaitlessKind | null>(null)
  const [changing, setChanging] = useState(false)
  const [draftOrigin, setDraftOrigin] = useState('')
  const [now, setNow] = useState(() => Date.now())
  const heading = useRef<HTMLHeadingElement>(null)
  const field = useRef<HTMLInputElement>(null)
  const selectOnEntry = useRef(false)
  const [stopping, setStopping] = useState<Stopping | null>(null)
  // The web view's own timer for the ten seconds, so that no state of native code can hold it. It is
  // set for as long as a stop is in flight, and a press while it is set asks for nothing.
  const stopTimer = useRef<ReturnType<typeof setTimeout> | null>(null)
  const stopLine = useId()

  useEffect(() => {
    let watching = true
    let stop: (() => void) | null = null
    // The state is read once the listener is registered, so no change can fall between the two. The
    // events heard are counted, and the count is taken when the read begins: an event heard after
    // that is newer than the read's answer, so the answer is let go then. An event heard before the
    // read began is older, and the answer stands over it.
    let events = 0
    let began = 0
    const shown = (next: PairingView) => {
      setView(next)
      if (spends(next)) setCode('')
    }
    port
      .onPairing((next) => {
        events += 1
        if (!watching) return
        // The records are still not open, for a reason that has changed: the words follow it.
        if ('unavailable' in next) setFailure(next.unavailable)
        else shown(next)
      })
      .then(async (unlisten) => {
        if (!watching) {
          unlisten()
          return
        }
        stop = unlisten
        began = events
        const current = await port.pairingView()
        if (watching && events === began) shown(current)
      })
      .catch((error: unknown) => {
        // The read's failure is let go as its answer is when an event was heard after the read began:
        // the event is newer, and its words are the ones that stand.
        if (watching && events === began) setFailure(failureMessage(error))
      })
    return () => {
      watching = false
      stop?.()
    }
  }, [port])

  const screen = view ? screenOf(view) : null

  // Focus follows the state: the new state's heading, or the field when the person is back to
  // typing a code.
  useEffect(() => {
    if (screen === null) return
    if (screen === 'entry') {
      if (!focusTheField) return
      field.current?.focus()
      if (selectOnEntry.current) {
        field.current?.select()
        selectOnEntry.current = false
      }
      return
    }
    heading.current?.focus()
  }, [screen, focusTheField])

  // A person holds this device beside the host's screen to compare the value on both, so a phone's
  // screen stays on for as long as the value shows, and may sleep again when it goes. A computer
  // has nothing to keep on, and the host says so by doing nothing.
  const showsValue =
    view?.state.state === 'awaiting_approval' ||
    (view?.state.state === 'reconnecting' && view.state.value !== null)
  const keepsAwake = showsValue && device === 'phone'
  useEffect(() => {
    if (!keepsAwake) return
    port.pairingKeepAwake(true).catch(() => undefined)
    return () => {
      port.pairingKeepAwake(false).catch(() => undefined)
    }
  }, [port, keepsAwake])

  // The countdown ticks while the person decides, and says "One minute left" once.
  const expiresAt =
    view?.state.state === 'awaiting_approval' || view?.state.state === 'reconnecting'
      ? view.state.expires_at_ms
      : null
  useEffect(() => {
    if (expiresAt === null) return
    const tick = setInterval(() => {
      setNow(Date.now())
    }, 1000)
    return () => {
      clearInterval(tick)
    }
  }, [expiresAt])
  // Announced once, when the last minute begins: the region's text changes then and not again.
  const announcement =
    expiresAt !== null && minutesLeft(expiresAt, now) <= 1 ? 'One minute left' : ''

  const service = view?.origin.host ?? 'the pairing service'
  const thisDevice = device === 'phone' ? 'this phone' : 'this computer'

  useEffect(
    () => () => {
      if (stopTimer.current !== null) clearTimeout(stopTimer.current)
    },
    []
  )

  const atStart = view?.state.state === 'idle'
  const stop = useCallback(
    (afterwards?: () => void) => {
      if (stopTimer.current !== null) return
      setStopping({ late: false, fromIdle: atStart })
      stopTimer.current = setTimeout(() => {
        setStopping((now) => (now === null ? null : { ...now, late: true }))
      }, STOP_LATE_MS)
      const answered = () => {
        if (stopTimer.current !== null) clearTimeout(stopTimer.current)
        stopTimer.current = null
        setStopping(null)
      }
      port
        .pairingStop()
        .then(() => {
          answered()
          afterwards?.()
        })
        .catch((error: unknown) => {
          answered()
          say(failureMessage(error), 'danger')
        })
    },
    [port, say, atStart]
  )
  const stopControl: StopControl =
    stopping === null
      ? { 'aria-disabled': false }
      : { 'aria-disabled': true, 'aria-describedby': stopLine }
  // The line is empty once the screen has gone back to its entry after a stop that began elsewhere:
  // the stop's effect is on screen then, and no control waits on an answer. A pasted invitation is
  // idle too, but its Cancel stays inert until the answer, so the line goes on explaining that.
  const stopWords =
    stopping === null || (screen === 'entry' && !stopping.fromIdle)
      ? ''
      : stopping.late
        ? STOP_LATE_WORDS
        : STOPPING_WORDS

  const startComposing = () => {
    setComposing(true)
  }
  const endComposing = (typed: string) => {
    setComposing(false)
    setCodeError(codeProblem(typed))
  }
  const typeCode = (typed: string) => {
    setCode(typed)
    // An input method's text is checked once its composition ends, not before.
    if (!composing) setCodeError(codeProblem(typed))
  }

  const pair = () => {
    const problem = codeProblem(code)
    if (problem !== null || !codeComplete(code)) {
      setCodeError(problem ?? 'Enter all ten characters of the code.')
      return
    }
    setCodeError(null)
    port.pairingStartCode(code).catch((error: unknown) => {
      setCodeError(failureMessage(error))
    })
  }

  // The invitation held from the pasteboard is sent as it is read in native code.
  const pairInvitation = () => {
    port.pairingStartRead().catch((error: unknown) => {
      say(failureMessage(error), 'danger')
    })
  }

  // Taking an invitation in: from the pasteboard, from the phone's scanner or from a picture. What
  // comes back says what it was, never what it says; a scanner or a picker the person closed is no
  // failure and says nothing.
  const [taking, setTaking] = useState(false)
  // Where the failure that is shown came from: the words speak of the source that failed, not of
  // the one this device offers first.
  const [failedFrom, setFailedFrom] = useState<Reading>('pasteboard')
  const takeIn = (from: Reading, take: () => Promise<IntakeView>) => {
    // One at a time: a second request while the scanner or the picker is up would ask the system
    // the same question twice.
    if (taking) return
    setTaking(true)
    setPasteFailure(null)
    take()
      .then((result) => {
        if (result.failure !== null) {
          setFailedFrom(from)
          setPasteFailure(result.failure)
        }
        if (result.cleared) say('The code was taken from the clipboard and cleared from it.')
        if (result.declined) say('Nothing was contacted.')
      })
      .catch((error: unknown) => {
        say(failureMessage(error), 'danger')
      })
      .finally(() => {
        setTaking(false)
      })
  }
  const paste = () => {
    takeIn('pasteboard', () => port.pairingPaste())
  }
  const scan = () => {
    takeIn('camera', () => port.pairingScan())
  }
  const choosePhoto = () => {
    takeIn('photo', () => port.pairingScanPhoto())
  }
  const reading: Reading = readingFrom(view?.sources)
  // The same invitation brought in again, the way this device brings one in first.
  const again = () => {
    if (reading === 'camera') scan()
    else if (reading === 'photo') choosePhoto()
    else paste()
  }
  const openSettings = () => {
    port.openAppSettings().catch((error: unknown) => {
      say(failureMessage(error), 'danger')
    })
  }

  const next = (action: NextAction) => {
    switch (action) {
      case 'fix_code':
        selectOnEntry.current = true
        stop()
        return
      case 'change_service':
        stop(() => {
          setDraftOrigin(view?.origin.origin ?? '')
          setChanging(true)
        })
        return
      case 'new_invitation':
        stop(again)
        return
      case 'open_settings':
        openSettings()
        return
      case 'new_code':
      case 'try_again':
      case 'start_again':
      case 'done':
        stop()
        return
    }
  }

  // What the control that ends a wait does: the typed code goes, the attempt stops, and the person
  // is told what the host still holds.
  const stopWaiting = () => {
    setCode('')
    stop(() => {
      say('Stopped. Your computer keeps the request until it expires or its owner declines it.')
    })
  }

  // On a phone the platform's Back is the stop control of the column's wait, its reconnection and its
  // pasted invitation. The screens that `drawn` puts in place of the column stand their own items. The
  // protected confirmation and the working step have none.
  const ownsBack = drawn === undefined
  const stopOut = stopping !== null
  usePairingStopBack(ownsBack && (screen === 'awaiting' || screen === 'reconnecting'), stopOut, stopWaiting)
  usePairingStopBack(ownsBack && screen === 'pasted', stopOut, () => {
    stop()
  })

  // The form that changes the service codes go through, drawn by the column and by the screens that
  // `drawn` puts in its place.
  const serviceForm = changing ? (
    <form
      className="form-field"
      onSubmit={(event) => {
        event.preventDefault()
        port
          .pairingSetOrigin(draftOrigin)
          .then((origin) => {
            setChanging(false)
            say(
              `Codes now go through ${origin.host}.`,
              'success',
              undefined,
              `Codes now go through ${spokenAddress(origin.host)}.`
            )
          })
          .catch((error: unknown) => {
            say(failureMessage(error), 'danger')
          })
      }}
    >
      <label htmlFor="pairing-service">Pairing service</label>
      <input
        id="pairing-service"
        data-testid="service-input"
        value={draftOrigin}
        autoCapitalize="off"
        autoCorrect="off"
        spellCheck={false}
        onChange={(event) => {
          setDraftOrigin(event.target.value)
        }}
      />
      <p className="form-hint">An https address, like <TechnicalWord text="https://reach.kala.to" />.</p>
      <div className="row">
        <Button type="submit" tone="primary" data-testid="save-service">
          Use this service
        </Button>
      </div>
    </form>
  ) : null

  if (view === null) {
    // The records could not be read, or opened at all: the words are native code's own, and say
    // what does not work, why, and what to do. They stay in place of the column, because there is
    // nothing to enter a code into.
    return failure ? (
      <div className="pairing-column">
        <section aria-labelledby="pairing-unavailable" className="pairing-section">
          <h1 id="pairing-unavailable">Pairing is not available</h1>
          <p role="alert" className="pairing-unavailable" data-testid="records-failure">
            {failure}
          </p>
        </section>
      </div>
    ) : null
  }

  if (drawn !== undefined) {
    const model: PairingModel = {
      view,
      screen: screen ?? 'entry',
      service,
      reading,
      now,
      announcement,
      grantLine:
        view.state.state === 'awaiting_approval'
          ? `If approved, ${thisDevice} can ${view.state.authority}${until(view.state.grant_expires_at_ms)}.`
          : null,
      pairedLine:
        view.state.state === 'paired' ? pairedSentence(view.state.host, thisDevice) : null,
      invitationLine: view.invitation ? invitationSummary(view.invitation, thisDevice, now) : null,
      workingLine: workingLine(view.state),
      stopControl,
      // The screens drawn in place of the column keep the stop's words for as long as the stop has
      // not answered: a page held for its answer has no other way to say why its control waits.
      stopWords: stopping === null ? '' : stopping.late ? STOP_LATE_WORDS : STOPPING_WORDS,
      stopLineId: stopLine,
      serviceForm,
      closeServiceForm: () => {
        setChanging(false)
      },
      taking,
      intakeFailure: pasteFailure === null ? null : { kind: pasteFailure, from: failedFrom },
      codeError,
      codeField: {
        value: code,
        onChange: typeCode,
        onCompositionStart: startComposing,
        onCompositionEnd: endComposing
      },
      codeIsComplete: codeComplete(code),
      scan,
      choosePhoto,
      paste,
      pair,
      pairInvitation,
      stopWaiting,
      finish: stop,
      next,
      openSettings
    }
    return <PairingModelContext.Provider value={model}>{drawn}</PairingModelContext.Provider>
  }

  // The row stays while the form is open, so that the form's own Change control can close it again.
  const namesService = showBuiltInService || !view.origin.is_default || changing

  return (
    <div className="pairing-column">
      <p className="visually-hidden" role="status" aria-live="polite">
        {announcement}
      </p>
      {screen === 'entry' ? (
        <section aria-labelledby="pairing-entry" className="pairing-section">
          <h1 id="pairing-entry" ref={heading} tabIndex={-1}>
            Pair another computer
          </h1>
          <p className="muted">
            On that computer, run <code>kr pair</code> in a new terminal window, outside any KalaReach session.
          </p>
          <p className="small muted">
            Not installed there yet? Its setup guide is at <SetupGuideAddress />.
          </p>
          {view.sources.camera ? (
            <div className="pairing-scan" aria-busy={taking}>
              <Button tone="primary" data-testid="scan-code" disabled={taking} onClick={scan}>
                Scan code
              </Button>
            </div>
          ) : null}
          <form
            className="pairing-entry"
            onSubmit={(event) => {
              event.preventDefault()
              pair()
            }}
          >
            <div className="form-field">
              <label htmlFor="pairing-code">Pairing code</label>
              <input
                id="pairing-code"
                ref={field}
                className="mono"
                data-testid="code-input"
                value={code}
                placeholder="XXXX-XXX-XXX"
                autoCapitalize="off"
                autoCorrect="off"
                autoComplete="off"
                spellCheck={false}
                enterKeyHint="go"
                aria-invalid={codeError !== null}
                aria-describedby={codeError !== null ? 'pairing-code-problem' : undefined}
                onCompositionStart={startComposing}
                onCompositionEnd={(event) => {
                  endComposing(event.currentTarget.value)
                }}
                onChange={(event) => {
                  typeCode(event.target.value)
                }}
              />
              {codeError !== null ? (
                <p id="pairing-code-problem" className="form-hint danger-text" role="alert">
                  {codeError}
                </p>
              ) : null}
            </div>
            <div className="row wrap">
              <Button type="submit" tone="primary" data-testid="pair" disabled={!codeComplete(code)}>
                Pair
              </Button>
              {view.sources.photo ? (
                <Button
                  tone="quiet"
                  data-testid="choose-photo"
                  disabled={taking}
                  onClick={choosePhoto}
                >
                  Choose a photo
                </Button>
              ) : null}
              <Button
                tone="quiet"
                data-testid="paste-invitation"
                disabled={taking}
                onClick={paste}
              >
                Paste code
              </Button>
            </div>
            {pasteFailure !== null ? (
              <p className="small danger-text" role="alert" data-testid="paste-failure">
                {sayingAddresses(failureWords({ kind: pasteFailure }, service, 'code', failedFrom).sentence, [service])}
              </p>
            ) : null}
            {pasteFailure === 'camera_denied' ? (
              <div className="row">
                <Button tone="quiet" data-testid="open-settings" onClick={openSettings}>
                  Open Settings
                </Button>
              </div>
            ) : null}
          </form>
          <div className="pairing-settings">
            {namesService ? (
              <div className="divided-row">
                <p className="small">
                  Codes go through <ServiceAddress host={view.origin.host} testId="pairing-service" />
                </p>
                <Button
                  tone="quiet"
                  data-testid="change-service"
                  aria-expanded={changing}
                  onClick={() => {
                    setDraftOrigin(view.origin.origin)
                    setChanging((open) => !open)
                    // Closing the form takes the row with it when the built-in service is in use, and
                    // focus stays on the screen instead of falling with the control.
                    if (changing && !showBuiltInService && view.origin.is_default) {
                      heading.current?.focus()
                    }
                  }}
                >
                  Change
                </Button>
              </div>
            ) : null}
            {serviceForm}
            <p className="small muted" data-testid="device-name">
              {capitalised(thisDevice)} appears as “{view.device_name}”
            </p>
          </div>
        </section>
      ) : null}

      {screen === 'pasted' && view.invitation ? (
        <Pasted
          thisDevice={thisDevice}
          invitation={view.invitation}
          heading={heading}
          now={now}
          onPair={pairInvitation}
          onCancel={() => {
            stop()
          }}
          stopControl={stopControl}
        />
      ) : null}

      {screen === 'working' ? (
        <section aria-labelledby="pairing-working" className="pairing-section">
          <h1 id="pairing-working" ref={heading} tabIndex={-1} className="visually-hidden">
            Pairing
          </h1>
          <p className="pairing-status" role="status" data-testid="pairing-status">
            {workingLine(view.state)}
          </p>
        </section>
      ) : null}

      {screen === 'awaiting' && view.state.state === 'awaiting_approval' ? (
        <section aria-labelledby="pairing-awaiting" className="pairing-section">
          <h1 id="pairing-awaiting" ref={heading} tabIndex={-1}>
            Type this value on your computer
          </h1>
          <VerificationValue value={view.state.value} />
          <p>
            Your computer is asking for the verification value now. If another {device} is already
            paired, approve {thisDevice} there only if it shows the same value.
          </p>
          <p className="muted" data-testid="grant-line">
            If approved, {thisDevice} can {view.state.authority}
            {until(view.state.grant_expires_at_ms)}.
          </p>
          <p className="small muted tabular" data-testid="waiting-line">
            Waiting for approval
            {view.state.expires_at_ms !== null ? `, ${timeLeft(view.state.expires_at_ms, now)}` : ''}
          </p>
          <div className="row">
            <Button
              data-testid="stop-waiting"
              {...stopControl}
              onClick={stopWaiting}
            >
              Stop waiting
            </Button>
          </div>
        </section>
      ) : null}

      {screen === 'reconnecting' && view.state.state === 'reconnecting' ? (
        <section aria-labelledby="pairing-reconnecting" className="pairing-section">
          <h1 id="pairing-reconnecting" ref={heading} tabIndex={-1}>
            {view.state.value !== null ? 'Type this value on your computer' : 'Reaching your computer'}
          </h1>
          {view.state.value !== null ? <VerificationValue value={view.state.value} /> : null}
          <p className="pairing-status" role="status" data-testid="pairing-status">
            Connection lost. Reconnecting.
          </p>
          <div className="row">
            <Button
              data-testid="stop-waiting"
              {...stopControl}
              onClick={stopWaiting}
            >
              Stop waiting
            </Button>
          </div>
        </section>
      ) : null}

      {screen === 'paired' && view.state.state === 'paired' ? (
        <section aria-labelledby="pairing-paired" className="pairing-section">
          <h1 id="pairing-paired" ref={heading} tabIndex={-1}>
            Paired with {view.state.host.name ?? 'your computer'}
          </h1>
          <p data-testid="paired-line">
            {pairedSentence(view.state.host, thisDevice)}
          </p>
          <div className="row">
            <Button
              tone="primary"
              data-testid="pairing-done"
              {...stopControl}
              onClick={() => {
                stop()
              }}
            >
              Close
            </Button>
          </div>
        </section>
      ) : null}

      {screen === 'ended' && view.state.state === 'ended' ? (
        <Ended
          failure={view.state.failure}
          mode={view.state.mode}
          service={view.state.service ?? service}
          reading={reading}
          heading={heading}
          onAction={next}
          stopControl={stopControl}
        />
      ) : null}

      {screen === 'entry' && !view.hosts_known ? (
        <p role="status" className="small" data-testid="hosts-unread">
          {listUnreadWords(device)}
        </p>
      ) : null}

      {/* The rows carry a mark and a use control only where a host can be chosen here. A choice that
          no read has shown is not said: the sentence is for a read that ran and could not tell. The
          control stays on each row, because a press writes the choice. */}
      {screen === 'entry' &&
      chooseHost !== undefined &&
      view.hosts.length > 0 &&
      view.in_use_settled &&
      !view.in_use_known ? (
        <p role="status" className="small" data-testid="choice-unread">
          {choiceUnreadWords(device)}
        </p>
      ) : null}

      {screen === 'entry' && view.hosts.length > 0 ? (
        <PairedHosts
          hosts={view.hosts}
          chooseHost={chooseHost}
          notifications={notifications}
          forgetHost={
            forgetHost === undefined
              ? undefined
              : async (host) => {
                  await forgetHost(host.reference)
                  say(`${host.name} is forgotten. This phone no longer lists it.`)
                  // The row the person was on is gone: the screen's own heading is where they are.
                  heading.current?.focus()
                }
          }
        />
      ) : null}

      {screen === 'entry' && device !== 'phone' ? (
        <ListedComputers
          pairings={view.hosts.map((host) => host.reference).join(',')}
          onGone={() => heading.current?.focus()}
        />
      ) : null}

      <p
        id={stopLine}
        role="status"
        data-testid="stop-line"
        className={`pairing-stop-line small${stopping?.late === true ? '' : ' muted'}`}
      >
        {stopWords}
      </p>
    </div>
  )
}

/**
 * How an attempt ended, in the words for how it was made and the service it went through, with
 * the one thing the person can do next. A failure that names paths that still work lists them
 * after "Until then:", each as text as received: the managed relay service's own words for a
 * failure for want of capacity, this application's own for a version the managed relay does not
 * support.
 */
function Ended({
  failure,
  mode,
  service,
  reading,
  heading,
  onAction,
  stopControl
}: {
  readonly failure: PairingFailure
  readonly mode: AttemptMode
  readonly service: string
  readonly reading: Reading
  readonly heading: RefObject<HTMLHeadingElement | null>
  readonly onAction: (action: NextAction) => void
  readonly stopControl: StopControl
}): ReactNode {
  const { action } = failureWords(failure, service, mode, reading)
  const alternatives = failureAlternatives(failure)
  return (
    <section aria-labelledby="pairing-ended" className="pairing-section">
      <h1 id="pairing-ended" ref={heading} tabIndex={-1}>
        Pairing did not finish
      </h1>
      <p role="alert" data-testid="failure-sentence">
        {sayingAddresses(failureSentence(failure, service, mode, reading), [service])}
      </p>
      {alternatives.length > 0 ? (
        <div className="pairing-alternatives" data-testid="failure-alternatives">
          {/* The list is named by these words, so a screen reader says them once, as its name. */}
          <p id="pairing-until-then" aria-hidden="true">
            {UNTIL_THEN}
          </p>
          <ul aria-labelledby="pairing-until-then">
            {alternatives.map((path, at) => (
              <li key={at}>{path}</li>
            ))}
          </ul>
        </div>
      ) : null}
      <div className="row">
        <Button
          tone="primary"
          data-testid="failure-action"
          {...stopControl}
          onClick={() => {
            onAction(action)
          }}
        >
          {actionLabel(action, reading)}
        </Button>
      </div>
    </section>
  )
}

/** The one line a working state shows. */
function workingLine(state: AttemptState): string {
  if (state.state !== 'working') return ''
  switch (state.stage) {
    case 'reaching_service':
      return 'Connecting'
    case 'checking_code':
      return 'Checking the code'
    case 'reaching_host':
      return 'Reaching your computer'
  }
}

/** The summary of an invitation read from the clipboard, before the person uses it. */
function Pasted({
  thisDevice,
  invitation,
  heading,
  now,
  onPair,
  onCancel,
  stopControl
}: {
  readonly thisDevice: string
  readonly invitation: InvitationSummary
  readonly heading: RefObject<HTMLHeadingElement | null>
  readonly now: number
  readonly onPair: () => void
  readonly onCancel: () => void
  readonly stopControl: StopControl
}): ReactNode {
  return (
    <section
      aria-labelledby="pairing-pasted"
      className="pairing-section"
      onKeyDown={(event) => {
        if (event.key === 'Escape') onCancel()
      }}
    >
      <h1 id="pairing-pasted" ref={heading} tabIndex={-1}>
        Pair with this code?
      </h1>
      <Card>
        <div className="card-body">
          <p data-testid="invitation-summary">
            {invitationSummary(invitation, thisDevice, now)}
          </p>
        </div>
        <div className="card-footer">
          <Button onClick={onCancel} data-testid="cancel-invitation" {...stopControl}>
            Cancel
          </Button>
          <Button tone="primary" onClick={onPair} data-testid="pair-invitation">
            Pair
          </Button>
        </div>
      </Card>
    </section>
  )
}

/**
 * One host's notifications: where they stand in words, and the one thing the person can do about it.
 *
 * Off asks for them to be turned on. While the steps run the words say which one, announced politely
 * and never as an alert: nothing is wrong. A stop says what is, and offers another go, and the
 * system's settings when that is where the person has to act. A registration the host may or may
 * not have taken is said so, with the earlier result in the words, and the one thing offered is to
 * register again: native code makes no other registration of its own accord after it, and this
 * press names the registration shown. On says so and asks for nothing: only the host ends a
 * destination, and the system's setting stops the notifications on this phone.
 *
 * Beneath the words, once the person has asked for notifications, is one choice: whether the
 * notification shows what needs them or only that something does. It takes effect at once on this
 * phone and is passed to the host; while a step is running it waits.
 */
function HostNotifications({
  host,
  notifications
}: {
  readonly host: HostRow
  readonly notifications: Notifications
}): ReactNode {
  const { view, enable, setPreviews, openSettings } = notifications
  const [failure, setFailure] = useState<string | null>(null)
  // What the person just chose, shown at once and until native code has answered.
  const [asked, setAsked] = useState<boolean | null>(null)
  const previewsHelp = useId()
  if (view === null || !view.available) return null
  const row = view.hosts.find((each) => each.reference === host.reference)
  const state = row?.state ?? 'off'
  const words =
    state === 'off'
      ? 'Notifications are off.'
      : state === 'on'
        ? 'Notifications are on for this computer.'
        : (row?.words ?? '')
  return (
    <div className="host-notifications" data-testid="host-notifications" data-state={state}>
      {/* One live region for every state, so a change from a step to a stop is announced: a node
          that changes its role as its words change is not. Politely, since nothing is wrong. */}
      <div role="status">
        <p className="small muted" data-testid="notifications-words">
          {words}
        </p>
      </div>
      {state === 'off' || state === 'needs_attention' ? (
        <div className="row wrap">
          <Button
            data-testid="notifications-enable"
            onClick={() => {
              setFailure(null)
              // A host whose registration nobody knows the outcome of is registered again only
              // by this press, which names the registration the words above describe.
              enable(host.reference, row?.unknown?.action_id).catch((error: unknown) => {
                setFailure(failureMessage(error))
              })
            }}
          >
            {state === 'off'
              ? 'Turn on notifications'
              : row?.unknown === undefined
                ? 'Try again'
                : 'Turn on notifications again'}
          </Button>
          {row?.settings === true ? (
            <Button
              tone="quiet"
              data-testid="notifications-settings"
              onClick={() => {
                openSettings().catch((error: unknown) => {
                  setFailure(failureMessage(error))
                })
              }}
            >
              Open Settings
            </Button>
          ) : null}
        </div>
      ) : null}
      {row === undefined || state === 'off' ? null : (
        <div
          className="account-switch"
          data-testid="notifications-previews"
          data-state={(asked ?? row.previews) ? 'on' : 'off'}
        >
          <div className="account-switch-head">
            <p className="account-lead">Show previews</p>
            <Switch
              checked={asked ?? row.previews}
              label="Show previews"
              describedBy={previewsHelp}
              disabled={state === 'working'}
              onChange={(next) => {
                setFailure(null)
                setAsked(next)
                setPreviews(host.reference, next)
                  .catch((error: unknown) => {
                    setFailure(failureMessage(error))
                  })
                  .finally(() => {
                    setAsked(null)
                  })
              }}
            />
          </div>
          <p className="account-note" id={previewsHelp}>
            {PREVIEWS_HELP}
          </p>
        </div>
      )}
      {failure === null ? null : (
        <p role="alert" className="small" data-testid="notifications-failure">
          {failure}
        </p>
      )}
    </div>
  )
}

/** What the choice of previews does, in the words the row gives beside it. */
const PREVIEWS_HELP = 'The notification shows what needs you. Off, it shows only that something does.'

/** The hosts this computer is paired with, newest first. */
function PairedHosts({
  hosts,
  chooseHost,
  notifications,
  forgetHost
}: {
  readonly hosts: readonly HostRow[]
  readonly chooseHost: ((reference: string) => Promise<void>) | undefined
  readonly notifications: Notifications | undefined
  readonly forgetHost: ((host: HostRow) => Promise<void>) | undefined
}): ReactNode {
  const [using, setUsing] = useState<string | null>(null)
  const [failure, setFailure] = useState<string | null>(null)
  // The host being asked about, and the one being forgotten. Forgetting is asked twice: this
  // computer cannot pair with the host again from here, so the first press only asks.
  const [asking, setAsking] = useState<string | null>(null)
  const [forgetting, setForgetting] = useState<string | null>(null)
  const [forgetFailure, setForgetFailure] = useState<string | null>(null)
  const keep = useRef<HTMLButtonElement>(null)
  const forgetButtons = useRef(new Map<string, HTMLButtonElement>())
  const restore = useRef<string | null>(null)

  // Focus follows the question: to the safe answer when it opens, and back to the host's own
  // control when it closes without an answer.
  useEffect(() => {
    if (asking !== null) {
      keep.current?.focus()
      return
    }
    if (restore.current !== null) {
      forgetButtons.current.get(restore.current)?.focus()
      restore.current = null
    }
  }, [asking])

  return (
    <section aria-labelledby="paired-hosts" className="pairing-section">
      <h2 id="paired-hosts">Paired computers</h2>
      <ul className="paired-hosts" data-testid="paired-hosts">
        {hosts.map((host) => (
          <li key={host.reference} className="divided-row">
            <div className="spacer">
              <strong>{host.name}</strong>
              <p className="small muted">
                {host.owner
                  ? 'Owner'
                  : `Can ${host.authority}${until(host.grant_expires_at_ms)}`}
              </p>
              <p className="small muted" data-testid="host-mark">
                Fingerprint <HostMark mark={host.mark} />
              </p>
              {host.refusal === undefined ? null : (
                <p className="small" data-testid="host-refusal">
                  {host.refusal}
                </p>
              )}
              {notifications === undefined ? null : (
                <HostNotifications host={host} notifications={notifications} />
              )}
            </div>
            {host.in_contact !== false ? null : (
              <span className="small muted">
                <StatusLine connected={false}>Offline</StatusLine>
              </span>
            )}
            {asking === host.reference && forgetHost !== undefined ? (
              <div
                className="paired-host-ask"
                role="group"
                aria-label={`Forget ${host.name}`}
                data-testid="forget-host-ask"
              >
                <p className="small">
                  Forget {host.name}? This phone will no longer show or reach it. The computer still
                  lets this phone in until you remove the phone there.
                  {host.owner ? ' This phone also stops confirming its requests.' : ''}
                </p>
                <div className="row wrap">
                  <Button
                    ref={keep}
                    data-testid="keep-host"
                    onClick={() => {
                      restore.current = host.reference
                      setAsking(null)
                    }}
                  >
                    Keep it
                  </Button>
                  <Button
                    tone="danger"
                    data-testid="forget-host-confirm"
                    aria-disabled={forgetting !== null}
                    onClick={() => {
                      // Not disabled while it works: a button that is disabled loses the focus
                      // the person's keyboard or screen reader is on, and keeps it nowhere after a
                      // refusal.
                      if (forgetting !== null) return
                      setForgetting(host.reference)
                      setForgetFailure(null)
                      forgetHost(host)
                        .then(() => {
                          setAsking(null)
                        })
                        .catch((error: unknown) => {
                          setForgetFailure(failureMessage(error))
                        })
                        .finally(() => {
                          setForgetting(null)
                        })
                    }}
                  >
                    {forgetting === host.reference ? 'Forgetting…' : 'Forget this computer'}
                  </Button>
                </div>
              </div>
            ) : (
              <>
                {chooseHost === undefined ? null : host.in_use ? (
                  <span className="small muted" data-testid="host-in-use">
                    In use
                  </span>
                ) : (
                  <Button
                    disabled={using !== null}
                    data-testid="use-host"
                    onClick={() => {
                      setUsing(host.reference)
                      setFailure(null)
                      chooseHost(host.reference)
                        .catch((error: unknown) => {
                          setFailure(failureMessage(error))
                        })
                        .finally(() => {
                          setUsing(null)
                        })
                    }}
                  >
                    {using === host.reference ? 'Reaching this computer' : 'Use this computer'}
                  </Button>
                )}
                {forgetHost === undefined ? null : (
                  <Button
                    ref={(button) => {
                      if (button === null) forgetButtons.current.delete(host.reference)
                      else forgetButtons.current.set(host.reference, button)
                    }}
                    tone="quiet"
                    aria-label={`Forget ${host.name}`}
                    data-testid="forget-host"
                    disabled={using !== null}
                    onClick={() => {
                      setForgetFailure(null)
                      setAsking(host.reference)
                    }}
                  >
                    Forget this computer
                  </Button>
                )}
              </>
            )}
          </li>
        ))}
      </ul>
      {failure === null ? null : (
        <p role="alert" className="small" data-testid="use-host-failure">
          {failure}
        </p>
      )}
      {forgetFailure === null ? null : (
        <p role="alert" className="small danger-text" data-testid="forget-host-failure">
          {forgetFailure}
        </p>
      )}
    </section>
  )
}
