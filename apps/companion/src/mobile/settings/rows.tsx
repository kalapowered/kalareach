/**
 * The rows the settings sheet, the account page and the pages under Advanced are drawn from: a
 * group with a heading, and in it rows of one line, a row that opens something ending in a chevron.
 */

import type { ReactNode, Ref } from 'react'

import { minimumTarget, type Surface } from '../platform'

import './settings.css'

/** A heading and the card of rows under it. */
export function Group({
  title,
  children
}: {
  readonly title?: string
  readonly children: ReactNode
}): ReactNode {
  return (
    <section className="ms-group">
      {title === undefined ? null : <h2 className="ms-heading">{title}</h2>}
      <div className="ms-card">{children}</div>
    </section>
  )
}

/** The mark at the end of a row that opens something. */
function Chevron({ open }: { readonly open?: boolean }): ReactNode {
  return (
    <svg
      className="ms-chevron"
      viewBox="0 0 24 24"
      width="20"
      height="20"
      aria-hidden="true"
      focusable="false"
    >
      <path
        d={open === true ? 'm6 15 6-6 6 6' : 'm9 6 6 6-6 6'}
        fill="none"
        stroke="currentColor"
        strokeWidth="1.8"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
    </svg>
  )
}

/**
 * A row that does one thing when pressed: it opens a page, or opens or closes a list. `value` is
 * what the row stands at, on the right; `detail` is one line of what it is, under its title. A row
 * that opens a list says so (`expanded`), and the chevron turns up.
 */
export function PressRow({
  surface,
  title,
  detail,
  value,
  expanded,
  tone,
  onPress,
  testId,
  buttonRef
}: {
  readonly surface: Surface
  readonly title: string
  readonly detail?: string
  readonly value?: string
  readonly expanded?: boolean
  readonly tone?: 'danger'
  readonly onPress: () => void
  readonly testId?: string
  /** For a caller that returns the focus here when what the row opened is closed. */
  readonly buttonRef?: Ref<HTMLButtonElement>
}): ReactNode {
  return (
    <button
      type="button"
      className="ms-row"
      ref={buttonRef}
      data-tone={tone}
      data-testid={testId}
      style={{ minBlockSize: minimumTarget(surface) }}
      aria-expanded={expanded}
      onClick={onPress}
    >
      <span className="ms-row-text">
        <span className="ms-row-title">{title}</span>
        {detail === undefined ? null : <span className="ms-row-detail">{detail}</span>}
      </span>
      {value === undefined ? null : <span className="ms-row-value">{value}</span>}
      {tone === 'danger' ? null : <Chevron open={expanded} />}
    </button>
  )
}

/** A row that holds a control, such as a switch, on the right. */
export function ControlRow({
  surface,
  title,
  detail,
  testId,
  children
}: {
  readonly surface: Surface
  readonly title: string
  readonly detail?: string
  readonly testId?: string
  readonly children: ReactNode
}): ReactNode {
  return (
    <div
      className="ms-row"
      data-testid={testId}
      style={{ minBlockSize: minimumTarget(surface) }}
    >
      <span className="ms-row-text">
        <span className="ms-row-title">{title}</span>
        {detail === undefined ? null : <span className="ms-row-detail">{detail}</span>}
      </span>
      {children}
    </div>
  )
}
