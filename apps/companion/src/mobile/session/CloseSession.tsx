/**
 * Closing a session from the phone.
 *
 * The bar of the session screen carries one control, `Session actions`, that opens a sheet with one
 * action for now: `Close session`. The action asks first, since it ends the session's terminal on the
 * computer and stops a program that runs in it. The host decides: an applied close leads back to the
 * list of sessions with a message in passing; a refusal is said in the sheet, which stays.
 */

import { useCallback, useEffect, useRef, useState, useSyncExternalStore, type ReactNode } from 'react'

import { useApp } from '../../app/state'
import { Button, Sheet } from '../../components/ui'
import { failureMessage } from '../../host/port'
import { answeredState, outcomeMessage } from '../../model/receipts'
import './close-session.css'

/** The room a control has, in points, at the least. */
const LEAST_TARGET = 44

/** The control for a session's actions, and the sheet it opens; nothing where closing is not held. */
export function CloseSession({
  sessionId,
  holdsClose,
  target,
  onClosed
}: {
  readonly sessionId: string
  /** Whether this device holds the right to close a session. */
  readonly holdsClose: boolean
  /** The size of a target on this platform, in points. */
  readonly target: number
  /** Leads back to the list of sessions, once a close is applied. */
  readonly onClosed: () => void
}): ReactNode {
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
  // The name of the computer the opening is on, read while the sheet is open.
  const [computer, setComputer] = useState<string | null>(null)
  const [closing, setClosing] = useState(false)
  const pressed = useRef(false)
  const [refusal, setRefusal] = useState<string | null>(null)
  const opener = useRef<HTMLButtonElement | null>(null)
  const size = Math.max(LEAST_TARGET, target)

  useEffect(() => {
    // A pairing's own opening runs on the computer in use. An opening under a share is on the
    // computer that shared it, which the page holds no name for: it is called "the computer".
    if (!open || grantId !== null) return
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
  }, [port, open, grantId])

  if (!holdsClose) return null

  const shut = (): void => {
    setOpen(false)
  }

  // Closes the session once: the session is read for its epoch and its number, which the close names.
  // Over a computer this device is paired with the host serves a close only under the opening of the
  // session screen, so the close carries the opening it was pressed under, and an answer that comes
  // after the screen has left or opened the session again is not acted on.
  const close = (): void => {
    if (pressed.current) return
    const opening = openings.tokenOf(sessionId)
    if (opening === undefined) {
      setRefusal('Not closed. Try again.')
      return
    }
    const stillHere = (): boolean => openings.isCurrent(sessionId, opening)
    pressed.current = true
    setClosing(true)
    setRefusal(null)
    port
      .sessionRead({ session_id: sessionId })
      .then((read) =>
        stillHere()
          ? port
              .sessionClose(
                { session_id: sessionId },
                { sessionId, sessionEpoch: read.session.session_epoch },
                opening
              )
              .then((result) => ({ result, number: read.session.display_number }))
          : null
      )
      .then(
        (answered) => {
          pressed.current = false
          setClosing(false)
          if (answered === null || !stillHere()) return
          const { result, number } = answered
          if (answeredState(result) === 'applied') {
            shut()
            say(`Session ${number} closed.`, 'success')
            onClosed()
          } else {
            setRefusal(outcomeMessage('The session is closed', result))
          }
        },
        (failure: unknown) => {
          pressed.current = false
          setClosing(false)
          if (stillHere()) setRefusal(failureMessage(failure))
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
          setAsking(false)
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
      <Sheet
        open={open}
        title={asking ? 'Close this session?' : 'Session actions'}
        closeLabel={asking ? 'Dismiss the question' : 'Dismiss the actions'}
        returnTo={opener}
        onClose={shut}
        footer={
          asking ? (
            <div className="close-session-controls">
              <Button
                tone="danger"
                disabled={closing}
                style={{ minBlockSize: size }}
                data-testid="close-session-confirm"
                onClick={close}
              >
                Close session
              </Button>
              <Button disabled={closing} style={{ minBlockSize: size }} onClick={shut}>
                Cancel
              </Button>
            </div>
          ) : undefined
        }
      >
        {asking ? (
          <div className="close-session-body" aria-busy={closing}>
            <p data-testid="close-session-words">
              {`Its terminal on ${grantId === null ? (computer ?? 'the computer') : 'the computer'} ends, and a program that runs in it stops.`}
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
      </Sheet>
    </>
  )
}
