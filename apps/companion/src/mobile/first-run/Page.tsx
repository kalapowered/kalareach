/**
 * The page of a first-launch screen: a heading, what it says, and the controls at the thumb.
 */

import { useEffect, useRef, type KeyboardEvent, type ReactNode } from 'react'

import type { PairingModel } from '../../pairing/PairingFlow'
import { STOP_LATE_WORDS } from '../../pairing/words'
import { useKeyboardInset } from '../useLifecycle'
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
export function Page({
  title,
  titleId,
  children,
  actions,
  mark,
  stop,
  center = false,
  quiet = false,
  focusHeading = true,
  settled,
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
  /** Whether the page arrives with a fade alone, as a page does that changes in place. */
  readonly quiet?: boolean
  /** Whether the heading takes focus when the screen appears, so a screen reader reads the state. */
  readonly focusHeading?: boolean
  /** Given by a page whose controls wait to be settled: whether they take a press yet. */
  readonly settled?: boolean
  readonly onKeyDown?: (event: KeyboardEvent) => void
}): ReactNode {
  useKeyboardInset()
  const page = useRef<HTMLElement>(null)
  const heading = useRef<HTMLHeadingElement>(null)
  useEffect(() => {
    // A new screen starts at its top: the screen before it may have been scrolled.
    const root = document.scrollingElement ?? document.documentElement
    root.scrollTop = 0
    if (focusHeading) heading.current?.focus({ preventScroll: true })
  }, [focusHeading])
  useEffect(() => {
    const formPage = page.current
    if (!formPage?.querySelector('input') || typeof ResizeObserver === 'undefined') return
    // Focus can precede the keyboard. Keep a field in view as the keyboard rises,
    // but leave the page where the person scrolled to the actions below the field.
    let width = 0
    let height = 0
    let notice: Element | null = null
    const observer = new ResizeObserver(() => {
      const turned = width !== formPage.clientWidth
      const shrank = height > formPage.clientHeight
      width = formPage.clientWidth
      height = formPage.clientHeight
      const next = formPage.nextElementSibling
      const arrived = next !== notice && next?.matches('.toast')
      notice = next
      const field = formPage.querySelector('input:focus')
      if (!field) return
      const input = field.getBoundingClientRect()
      const bounds = formPage.getBoundingClientRect()
      const behindNotice = arrived && input.top < bounds.top && field.closest('.first-run-service')
      if (turned || (shrank && (input.bottom > bounds.bottom || behindNotice))) {
        field.scrollIntoView({ block: 'nearest' })
      }
    })
    observer.observe(formPage)
    return () => { observer.disconnect() }
  }, [])
  return (
    <main
      ref={page}
      className="first-run-page"
      data-center={center}
      data-quiet={quiet}
      data-settled={settled}
      aria-labelledby={titleId}
      onKeyDown={onKeyDown}
    >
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
