/**
 * Closing a session from the phone.
 *
 * The session's own bar carries one control, `Session actions`, that opens a sheet with one
 * action for now: `Close session`. The action asks first, since it ends the session's terminal on the
 * computer and stops a program that runs in it. The host decides: an applied close leads where Back
 * leads, to the place the session was opened from (a session opened by its address or started here
 * leads to Sessions), with a message in passing; a refusal is said in the sheet, which stays. Where the
 * person left the sheet before the host answered, each outcome is one message in passing: nothing is
 * written into the sheet, it is not closed again if it was opened anew, and nothing leads anywhere.
 */

import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  useSyncExternalStore,
  type ReactNode
} from 'react'
import { createPortal } from 'react-dom'

import { useApp } from '../../app/state'
import { Button, Sheet } from '../../components/ui'
import { cameThroughBoundary, failureMessage, failureWords } from '../../host/port'
import { answeredState, leavesOutcomeUnknown, outcomeMessage, type Answer } from '../../model/receipts'
import { ask } from '../model/call'
import './close-session.css'

/** The room a control has, in points, at the least. */
const LEAST_TARGET = 44

/** How long a close may go unanswered before nobody knows what became of it, in milliseconds. */
const UNANSWERED_MS = 20_000

/** What is said where a close was pressed and the screen was left before the host was asked. */
const LEFT_WORDS = 'Not closed. The screen was left.'

/** What is said where the person left the sheet by Back while the session was read, so that no close was sent. */
const NOT_CLOSED_LEFT_SHEET = 'Not closed.'

/** What is said where nothing was sent: the session screen holds no opening, or the read of the session did not answer. */
const NOT_CLOSED_WORDS = 'Not closed. Try again.'

/** What is said where the host never answered a close: it may or may not have been done. */
const UNKNOWN_WORDS = 'Not known whether the session closed. The list shows it.'

/**
 * The way on that follows a refusal. It points at the controls of the question, so it is said inside
 * the question only, and a message in passing holds the reason alone.
 */
const CANCEL_WAY = ' Cancel keeps the session.'

/** The host's own reason for a close it refused or rejected, where its receipt gives one. */
function reasonOf(result: Answer): string {
  const given = result.receipt?.error?.message.trim() ?? ''
  return given === ''
    ? outcomeMessage('The session is closed', result)
    : `${given.charAt(0).toUpperCase()}${given.slice(1)}${/[.!?]$/.test(given) ? '' : '.'}`
}

/** The name of the agent that is bound to a session, or null where a program of another kind runs. */
function agentOf(session: {
  readonly application?: string | null
  readonly application_state: string | null
}): string | null {
  const name = session.application?.trim() ?? ''
  const atPrompt = session.application_state === null || session.application_state === 'shell_ready'
  return name === '' || atPrompt ? null : name
}

interface CloseSessionProps {
  readonly sessionId: string
  /** Whether this device holds the right to close a session. */
  readonly holdsClose: boolean
  /** The size of a target on this platform, in points. */
  readonly target: number
  /** Leads where Back leads (the place the session was opened from, or Sessions), once a close is applied. */
  readonly onClosed: () => void
}

/**
 * The control for a session's actions, and the sheet it opens; nothing where closing is not held, or
 * where the opening is a share's.
 *
 * What the sheet holds, a question asked or a close on its way, belongs to one opening of one
 * session: it starts afresh with another.
 */
export function CloseSession(props: CloseSessionProps): ReactNode {
  const { openings } = useApp()
  const subscribe = useCallback(
    (listener: () => void) => openings.subscribe(listener),
    [openings]
  )
  const opening = useSyncExternalStore(subscribe, () => openings.tokenOf(props.sessionId))
  return <SessionActions key={`${props.sessionId}/${opening ?? ''}`} {...props} />
}

function SessionActions({ sessionId, holdsClose, target, onClosed }: CloseSessionProps): ReactNode {
  const { port, say, openings } = useApp()
  const [open, setOpen] = useState(false)
  // Whether the sheet shows the question that closing asks first, and not the list of actions. It
  // keeps what it showed while the sheet leaves.
  const [asking, setAsking] = useState(false)
  // The session screen's opening: what a close is made under, and which computer it is made on.
  const subscribe = useCallback(
    (listener: () => void) => openings.subscribe(listener),
    [openings]
  )
  const record = useSyncExternalStore(subscribe, () => openings.get(sessionId))
  const grantId = record?.grantId ?? null
  // The name of the computer the opening is on, and of the agent bound to the session, read while the
  // sheet is open.
  const [computer, setComputer] = useState<string | null>(null)
  const [agent, setAgent] = useState<string | null>(null)
  const controls = useRef<HTMLDivElement | null>(null)
  const [closing, setClosing] = useState(false)
  const pressed = useRef(false)
  // Which time the sheet has been open: the cleanup of the layout effect below ends it at each close of
  // the sheet and at each removal, so that an outcome that comes after the person left the sheet (by the
  // platform's Back, while the close was out) is told from one that comes while they are in it.
  const sitting = useRef(0)
  useLayoutEffect(() => {
    if (!open) return undefined
    const counter = sitting
    return () => {
      counter.current += 1
    }
  }, [open])
  const [refusal, setRefusal] = useState<string | null>(null)
  const opener = useRef<HTMLButtonElement | null>(null)
  const size = Math.max(LEAST_TARGET, target)

  useEffect(() => {
    // The opening is a pairing's own, which runs on the computer in use.
    if (!open) return
    let current = true
    port.pairingView().then(
      (view) => {
        const name = view.hosts.find((host) => host.in_use)?.name.trim() ?? ''
        if (current) setComputer(name === '' ? null : name)
      },
      () => undefined
    )
    return () => {
      current = false
    }
  }, [port, open])

  useEffect(() => {
    if (!open) return
    let current = true
    port.sessionRead({ session_id: sessionId }).then(
      (read) => {
        if (current) setAgent(agentOf(read.session))
      },
      () => undefined
    )
    return () => {
      current = false
    }
  }, [port, open, sessionId])

  // The question takes the place of the control that was pressed, which leaves the focus on the page:
  // it goes to the way out.
  useEffect(() => {
    if (!open || !asking) return
    controls.current?.querySelector<HTMLElement>('[data-close-cancel]')?.focus()
  }, [open, asking])

  // The control is drawn over a pairing's own opening only. The reads that a close makes go over the
  // main connection, which a share's host can refuse: a close under a share waits for a read of the
  // session that goes on the opening, and is not offered until then.
  if (!holdsClose || grantId !== null) return null

  // The sheet is dismissed by its own controls, by a drag and by the escape key, which it holds while a
  // close is on its way: the person has not dismissed what is being asked of the host. The platform's
  // Back is not held: it closes the sheet, and the outcome of the close is said in passing.
  const shut = (): void => {
    // The stack commits a Back's close before it returns, so the cleanup of the layout effect above ends
    // the sitting in that commit. This increment ends it at the dismissal itself, a moment before; no
    // answer can come between the two, so it is a second guard with no effect of its own.
    sitting.current += 1
    setOpen(false)
  }

  // Closes the session once: the session is read for its epoch and its number, which the close names.
  // Over a computer this device is paired with the host serves a close only under the opening of the
  // session screen, so the close carries the opening it was pressed under. After each wait the
  // screen is asked whether it is still on that opening: where it is not, the outcome is one message
  // in passing and nothing leads anywhere. A Back that closes the sheet while the session is read
  // stops the close: nothing is sent, and one message says that it was not closed.
  const close = (): void => {
    // A sheet that was told to close stands while it leaves, and a press on it is not a request.
    if (!open || pressed.current) return
    const opening = openings.tokenOf(sessionId)
    if (opening === undefined) {
      setRefusal(NOT_CLOSED_WORDS)
      return
    }
    const stillHere = (): boolean => openings.isCurrent(sessionId, opening)
    // Whether the person is still in the sheet they pressed in: on the screen of this opening, and
    // not gone from the sheet since (by the platform's Back).
    const mine = sitting.current
    const inTheSheet = (): boolean => stillHere() && sitting.current === mine
    // What a close that was not done says: in the sheet while the person is in it (with the way on,
    // where the words have one), and as a message in passing where they are not, with the reason alone.
    const notClosed = (inSheet: string, inPassing = inSheet): void => {
      if (inTheSheet()) setRefusal(inSheet)
      else say(inPassing, 'danger')
    }
    // The press is one attempt. Its answer or the time it may take ends it, whichever comes first,
    // and the other finds it ended and does nothing: nothing is sent again without the person.
    const attempt: { ended: boolean; sent: boolean; timer: ReturnType<typeof setTimeout> | undefined } = {
      ended: false,
      sent: false,
      timer: undefined
    }
    const end = (): boolean => {
      if (attempt.ended) return false
      attempt.ended = true
      clearTimeout(attempt.timer)
      pressed.current = false
      setClosing(false)
      return true
    }
    // One way for a close that left and of which nobody knows what became: the sheet goes, one message
    // says so, and nothing is sent again without the person. The time limit, an answer that is not yet
    // an outcome or settles nothing, and a failure after the request left that is not proven to be the
    // host's own refusal all end here. A sheet that the person left, or opened again, is not touched.
    const leftUnknown = (): void => {
      if (inTheSheet()) setOpen(false)
      say(UNKNOWN_WORDS, 'neutral')
    }
    attempt.timer = setTimeout(() => {
      if (!end()) return
      if (!attempt.sent) {
        notClosed(NOT_CLOSED_WORDS)
        return
      }
      leftUnknown()
    }, UNANSWERED_MS)
    pressed.current = true
    setClosing(true)
    setRefusal(null)
    port
      .sessionRead({ session_id: sessionId })
      .then((read) => {
        if (attempt.ended) return undefined
        if (!stillHere()) {
          if (end()) say(LEFT_WORDS, 'danger')
          return undefined
        }
        // A sheet that the person left before its request went out sends nothing, as the start sheet does.
        // A close is not undone, so the doubt goes to the person, who is told once that it was not made.
        if (!inTheSheet()) {
          if (end()) say(NOT_CLOSED_LEFT_SHEET, 'neutral')
          return undefined
        }
        const subject = { sessionId, sessionEpoch: read.session.session_epoch }
        const number = read.session.display_number
        // The request leaves with the call, and not before: the mark is set where the call is made, once it
        // has returned its promise. A throw on the way to it (while the subject is made, or in the code
        // that stands before the host) left nothing.
        return ask(() => {
          const answering = port.sessionClose({ session_id: sessionId }, subject, opening)
          attempt.sent = true
          return answering
        }).then((result) => ({ result, number }))
      })
      .then(
        (answered) => {
          if (answered === undefined || !end()) return
          const { result, number } = answered
          const state = answeredState(result)
          // The host's own word is a refusal only where it says refused or rejected. Every state that is
          // not that and not applied (a receipt still on its way, one that settles nothing) is of
          // unknown outcome: the request left and the host may yet do it.
          if (state === 'refused' || state === 'rejected') {
            const reason = reasonOf(result)
            notClosed(`${reason}${CANCEL_WAY}`, reason)
            return
          }
          if (state !== 'applied') {
            leftUnknown()
            return
          }
          // Where the person left the sheet (by the platform's Back, or by leaving the screen) the close
          // is said once and nothing moves them: they stay on the screen they chose.
          if (inTheSheet()) {
            setOpen(false)
            say(`Session ${number} closed.`, 'success')
            onClosed()
          } else {
            say(`Session ${number} closed.`, 'success')
          }
        },
        (failure: unknown) => {
          if (!end()) return
          // A request that left and failed in a way that is not proven to be the host's own refusal may
          // have been taken, so it is no more known than one that got no answer. A failure that came
          // through the boundary is a refusal, unless its own word is that the outcome is unknown; one
          // that did not (a thrown or page-made error) is of unknown outcome.
          // Known limit: the boundary's mark proves only that this phone's native side answered. A failure
          // of that side itself after the request left the phone reads as a refusal here, and the close is
          // offered again though the computer may have closed the session; a second close then finds the
          // session gone, and nothing is harmed. The cure is on the native side: its error has to say
          // whether it is the computer's own answer and whether the request had left the phone.
          const hostsWord = cameThroughBoundary(failure) && !leavesOutcomeUnknown(failure)
          if (attempt.sent && !hostsWord) leftUnknown()
          // Nothing was sent, and the failure is not the boundary's: a throw of the page's own code (a read
          // that holds no session, a subject that could not be made). The sheet says it in its own words,
          // and never in an engine's.
          else if (!attempt.sent && !cameThroughBoundary(failure)) notClosed(NOT_CLOSED_WORDS)
          else notClosed(failureMessage(failure), failureWords(failure))
        }
      )
  }

  return (
    <>
      <button
        type="button"
        ref={opener}
        className="icon-btn"
        style={{ minInlineSize: size, minBlockSize: size }}
        aria-label="Session actions"
        aria-haspopup="dialog"
        data-testid="session-actions"
        onClick={() => {
          // A sheet opened again while a close is out shows the form that sent it, held as that one is:
          // the question, with its controls dead and its busy word, until the host answers.
          setAsking(closing)
          setRefusal(null)
          setOpen(true)
        }}
      >
        <svg viewBox="0 0 24 24" width="20" height="20" aria-hidden="true" focusable="false">
          <circle cx="5" cy="12" r="1.8" fill="currentColor" />
          <circle cx="12" cy="12" r="1.8" fill="currentColor" />
          <circle cx="19" cy="12" r="1.8" fill="currentColor" />
        </svg>
      </button>
      {/* The bar blurs what is behind it, which makes the bar the box that a fixed sheet is placed in: the sheet is drawn at the page's top level. */}
      {createPortal(
      <Sheet
        open={open}
        title={asking ? 'Close this session?' : 'Session actions'}
        closeLabel={asking ? 'Dismiss the question' : 'Dismiss the actions'}
        returnTo={opener}
        held={closing}
        onClose={shut}
        footer={
          asking ? (
            <div className="close-session-controls" ref={controls}>
              <Button
                tone="danger"
                disabled={closing}
                style={{ minBlockSize: size }}
                data-testid="close-session-confirm"
                onClick={close}
              >
                {closing ? 'Closing…' : 'Close session'}
              </Button>
              <Button
                disabled={closing}
                style={{ minBlockSize: size }}
                data-close-cancel=""
                onClick={shut}
              >
                Cancel
              </Button>
            </div>
          ) : undefined
        }
      >
        {asking ? (
          <div className="close-session-body" aria-busy={closing}>
            <p data-testid="close-session-words">
              {`Its terminal on ${computer ?? 'the computer'} ends. ${
                agent === null ? 'A program that runs in it stops.' : `${agent} stops, and its work ends.`
              }`}
            </p>
            {refusal === null ? null : (
              <p className="warning-text" role="alert" data-testid="close-session-refusal">
                {refusal}
              </p>
            )}
          </div>
        ) : (
          <div className="close-session-body">
            <Button
              tone="danger"
              style={{ minBlockSize: size }}
              data-testid="close-session-action"
              onClick={() => {
                setAsking(true)
              }}
            >
              Close session
            </Button>
          </div>
        )}
      </Sheet>,
      document.body
      )}
    </>
  )
}
