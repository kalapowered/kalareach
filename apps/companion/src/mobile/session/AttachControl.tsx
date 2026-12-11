/**
 * The composer's one attach control: it opens the choices of where a file comes from, in the look's
 * sheet.
 *
 * Each choice hands the page to the system's own picker, and the sheet stays open under it: a file
 * field that is taken out of the page while the picker is open can lose the file it was opened for,
 * and the sheet takes its content out of the page once it has left. The sheet closes when a pick
 * returns with a file (the caller closes it); a pick that is cancelled leaves it open, and so does a
 * camera that was refused, whose notice is drawn inside it. Only a press on this control opens it.
 *
 * The control is not re-made when another session is shown, so the picker and its file fields stay in
 * the page while the system's picker is open. What it holds is the session that its sheet was opened for:
 * the sheet is shut in the drawing that shows another session, and the focus does not go back to the
 * control that opened it, since that control now belongs to the next session. The session that asked is
 * known to whoever takes a file that returns, so that a file never goes to another session's draft.
 *
 * Opening takes the focus from the field, so no keyboard stands over the sheet. At the close the focus
 * goes to this control, never back to the field.
 *
 * The caller says whether the control is offered in the screen (`drawn`). While its own sheet is open it
 * stays drawn whatever the caller says, since a control that is taken out of the page with its sheet open
 * can lose the file that the picker returns. Nothing else keeps it drawn: once the sheet is shut and the
 * caller draws no control, it goes.
 */

import { useLayoutEffect, useRef, useState, type ReactNode } from 'react'

import { Sheet } from '../../components/ui'

/** The sheet's name, which is the control's own. */
const TITLE = 'Attach a photo or file'

export function AttachControl({
  session,
  drawn,
  disabled,
  target,
  leaveField,
  onPress,
  focusWhenGone,
  children
}: {
  /** The session that is shown: the sheet belongs to the one that it was opened for. */
  readonly session: string
  /** Whether the screen offers the control; an open sheet keeps it drawn where this is false. */
  readonly drawn: boolean
  readonly disabled: boolean
  readonly target: number
  /** Called at the start of every press on this control, before the focus leaves the field. */
  readonly onPress: () => void
  /** Takes the focus from the field as the sheet opens. */
  readonly leaveField: () => void
  /** Where the focus goes at the close when this control has gone, cannot hold it or belongs to another session. */
  readonly focusWhenGone: () => HTMLElement | null
  /** The choices, given a way to close the sheet and the session that the sheet was opened for. */
  readonly children: (close: () => void, asked: string) => ReactNode
}): ReactNode {
  // The session that the sheet is open for, or none.
  const [openFor, setOpenFor] = useState<string | null>(null)
  // Another session is shown: the sheet is shut in this drawing, and stays shut if the first one comes back.
  if (openFor !== null && openFor !== session) setOpenFor(null)
  const open = openFor === session
  const toggle = useRef<HTMLButtonElement | null>(null)
  // Where the focus goes at the close: this control, until another session is shown.
  const returnTo = useRef<HTMLButtonElement | null>(null)
  // The session that the latest opening of the sheet was made for, which stays after the sheet is shut.
  const [asked, setAsked] = useState(session)
  useLayoutEffect(() => {
    returnTo.current = null
  }, [session])
  const close = () => {
    setOpenFor(null)
  }

  if (!drawn && !open) return null
  return (
    <div className="ms-attach">
      <button
        ref={toggle}
        type="button"
        className="ms-attach-button"
        aria-label={TITLE}
        aria-haspopup="dialog"
        aria-expanded={open}
        disabled={disabled}
        style={{ minBlockSize: target, minInlineSize: target }}
        onPointerDown={onPress}
        onClick={() => {
          // A click that no press came before (a reader's) takes its snapshot here, before the focus leaves.
          onPress()
          leaveField()
          returnTo.current = toggle.current
          setAsked(session)
          setOpenFor(session)
        }}
      >
        <svg viewBox="0 0 24 24" width="22" height="22" aria-hidden="true" focusable="false">
          <path
            d="M20 11.5 12.2 19.3a5 5 0 0 1-7.1-7.1l8-8a3.3 3.3 0 0 1 4.7 4.7l-8 8a1.7 1.7 0 0 1-2.4-2.4l7.3-7.3"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.8"
            strokeLinecap="round"
            strokeLinejoin="round"
          />
        </svg>
      </button>
      <Sheet
        open={open}
        title={TITLE}
        closeLabel="Close"
        onClose={close}
        returnTo={returnTo}
        focusWhenGone={focusWhenGone}
      >
        {children(close, asked)}
      </Sheet>
    </div>
  )
}
