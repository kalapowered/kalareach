/**
 * The small parts the sessions place and the computers place share: the status pill and the two
 * glyphs of a row and a card.
 */

import type { ReactNode } from 'react'

import type { Status } from './model'

import './places.css'

/**
 * One status, in one or two words, with a dot. The words carry the meaning and the dot only adds to
 * them, so no state is told by a colour alone.
 */
export function StatusPill({ status }: { readonly status: Status }): ReactNode {
  if (status.words === null) return null
  return (
    <span className="pl-status" data-status={status.kind} data-testid="status-pill">
      <span className="pl-dot" aria-hidden="true" />
      {status.words}
    </span>
  )
}

/** The terminal's prompt, on the tile of a session row. */
export function SessionGlyph(): ReactNode {
  return (
    <svg viewBox="0 0 24 24" width="22" height="22" aria-hidden="true" focusable="false">
      <path
        d="m5 8 4 4-4 4M12 16h7"
        fill="none"
        stroke="currentColor"
        strokeWidth="1.8"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
    </svg>
  )
}

/** A screen on a stand, on the tile of a computer's card. */
export function ComputerGlyph(): ReactNode {
  return (
    <svg viewBox="0 0 24 24" width="22" height="22" aria-hidden="true" focusable="false">
      <path
        d="M4 5.5h16v10H4zM9 19.5h6M12 15.5v4"
        fill="none"
        stroke="currentColor"
        strokeWidth="1.8"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
    </svg>
  )
}
