/**
 * The composer's one attach control: it opens the choices of where a file comes from.
 *
 * The choices stay mounted while the panel is closed, hidden: a file field that is taken out of the
 * page while the system's picker is open can lose the file it was opened for. The panel opens by
 * itself when the camera was refused, so the words that say why are not left in a hidden place.
 */

import { useCallback, useEffect, useId, useRef, useState, type ReactNode } from 'react'

export function AttachControl({
  disabled,
  refused,
  target,
  focusField,
  children
}: {
  readonly disabled: boolean
  /** True at the moment the camera was refused. */
  readonly refused: boolean
  readonly target: number
  /** Puts the focus on the draft field. */
  readonly focusField: () => void
  /**
   * The choices, given a way to close the panel once one is made. It puts the focus back on the
   * attach control, which is where the person was before the system's picker opened.
   */
  readonly children: (close: () => void) => ReactNode
}): ReactNode {
  const [open, setOpen] = useState(false)
  const panelId = useId()
  const root = useRef<HTMLDivElement | null>(null)
  const toggle = useRef<HTMLButtonElement | null>(null)

  // A choice goes with the panel that held it: once the panel has closed, the focus goes to the
  // attach control, or to the field where that control is off.
  const [chosen, setChosen] = useState(0)
  const panel = useRef<HTMLDivElement | null>(null)
  // True from a choice until the next press or key. The system's picker gives the focus back to
  // the input that opened it, which stands in the closed panel and may do so after the choice has
  // been read: the focus is sent on to the attach control again.
  const returning = useRef(false)
  const toField = useRef(focusField)
  useEffect(() => {
    toField.current = focusField
  })
  const back = useCallback(() => {
    const button = toggle.current
    if (button !== null && !button.disabled) button.focus()
    else toField.current()
  }, [])
  useEffect(() => {
    if (chosen === 0) return
    returning.current = true
    back()
  }, [chosen, back])

  // The panel opens at the moment the camera is refused, so the words that say why are in view.
  const [wasRefused, setWasRefused] = useState(false)
  if (refused !== wasRefused) {
    setWasRefused(refused)
    if (refused) setOpen(true)
  }

  useEffect(() => {
    if (!open) return undefined
    const away = (event: PointerEvent) => {
      if (event.target instanceof Node && root.current?.contains(event.target) !== true) setOpen(false)
    }
    document.addEventListener('pointerdown', away)
    return () => {
      document.removeEventListener('pointerdown', away)
    }
  }, [open])

  return (
    <div
      className="ms-attach"
      ref={root}
      onFocus={(event) => {
        if (returning.current && event.target instanceof Node && panel.current?.contains(event.target) === true) back()
      }}
      onPointerDown={() => {
        returning.current = false
      }}
      onKeyDown={(event) => {
        returning.current = false
        if (event.key === 'Escape' && open) {
          event.stopPropagation()
          setOpen(false)
          toggle.current?.focus()
        }
      }}
    >
      <button
        ref={toggle}
        type="button"
        className="ms-attach-button"
        aria-label="Attach a photo or file"
        aria-expanded={open}
        aria-controls={panelId}
        disabled={disabled}
        style={{ minBlockSize: target, minInlineSize: target }}
        onClick={() => {
          setOpen((now) => !now)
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
      <div className="ms-attach-panel" id={panelId} ref={panel} hidden={!open}>
        {children(() => {
          setOpen(false)
          setChosen((count) => count + 1)
        })}
      </div>
    </div>
  )
}
