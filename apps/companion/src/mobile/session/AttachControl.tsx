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
 * Opening takes the focus from the field, so no keyboard stands over the sheet. At the close the focus
 * goes to this control, never back to the field.
 */

import { useRef, useState, type ReactNode } from 'react'

import { Sheet } from '../../components/ui'

/** The sheet's name, which is the control's own. */
const TITLE = 'Attach a photo or file'

export function AttachControl({
  disabled,
  target,
  leaveField,
  onPress,
  focusWhenGone,
  children
}: {
  readonly disabled: boolean
  readonly target: number
  /** Called at the start of every press on this control, before the focus leaves the field. */
  readonly onPress: () => void
  /** Takes the focus from the field as the sheet opens. */
  readonly leaveField: () => void
  /** Where the focus goes at the close when this control has gone or cannot hold it. */
  readonly focusWhenGone: () => HTMLElement | null
  /** The choices, given a way to close the sheet once a pick has come back. */
  readonly children: (close: () => void) => ReactNode
}): ReactNode {
  const [open, setOpen] = useState(false)
  const toggle = useRef<HTMLButtonElement | null>(null)
  const close = () => {
    setOpen(false)
  }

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
          setOpen(true)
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
        returnTo={toggle}
        focusWhenGone={focusWhenGone}
      >
        {children(close)}
      </Sheet>
    </div>
  )
}
