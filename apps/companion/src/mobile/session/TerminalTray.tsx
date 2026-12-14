/**
 * What the tray of the terminal view holds besides the rest of the keys: the zoom, the four buttons
 * that move the window while this device only looks, and everything the view says of itself, whole.
 */

import type { ReactNode, RefObject } from 'react'

import { Badge, Button } from '../../components/ui'
import type { TerminalNote, TerminalRoom } from '../../host/port'
import {
  ATTACHING,
  LIVE,
  LIVE_NAME,
  noteWords,
  ZOOM_STEPS,
  type Presentation,
  type ScreenWarning,
  type ViewMode
} from '../../terminal/modes'

/** The four buttons that move the window a page each way, and the room each one needs. */
const PAGE_MOVES = [
  { name: 'up', label: 'Up', across: 0, down: -1, limit: 'up' },
  { name: 'down', label: 'Down', across: 0, down: 1, limit: 'down' },
  { name: 'left', label: 'Left', across: -1, down: 0, limit: 'left' },
  { name: 'right', label: 'Right', across: 1, down: 0, limit: 'right' }
] as const

export function TerminalTray({
  zoom,
  mode,
  room,
  onMove,
  note,
  warnings,
  position,
  onLive,
  modeWords,
  contact,
  unsent,
  attaching,
  presented,
  sentenceRef,
  onOutput,
  keyboardUp,
  onHideKeyboard
}: {
  /** The zoom's step. */
  readonly zoom: number
  readonly mode: ViewMode
  /** How far the window can move each way, or null before the screen is here. */
  readonly room: TerminalRoom | null
  /** Moves the window a page: `across` and `down` are -1, 0 or 1. */
  readonly onMove: (across: number, down: number) => void
  readonly note: TerminalNote | null
  readonly warnings: readonly ScreenWarning[]
  readonly position: string | null
  /** Brings a window in the history back to the live screen, or null while the window is not above it or the view cannot move. */
  readonly onLive: (() => void) | null
  /** The mode, in words. */
  readonly modeWords: string
  /** The whole of what the status line says of the contact with the host, or null where it says nothing of it. */
  readonly contact: string | null
  /** Why the last input did not reach the program, whole, or null where none was refused. */
  readonly unsent: string | null
  /** Whether the view is not yet attached. */
  readonly attaching: boolean
  readonly presented: Presentation | null
  /** The sentence that says how the view is presented, whole, which the thin line opens the tray to read. */
  readonly sentenceRef: RefObject<HTMLSpanElement | null>
  /** Opens the kept output. */
  readonly onOutput: () => void
  /** Whether a software keyboard is up. */
  readonly keyboardUp: boolean
  /** Lowers the keyboard: the field gives up the focus. */
  readonly onHideKeyboard: () => void
}): ReactNode {
  return (
    <div className="ms-tray-body">
      {/* First, where a tray that scrolls in little room shows it without a scroll: it lowers the keyboard that takes the room. */}
      {keyboardUp ? (
        <div className="ms-tray-line">
          <Button data-testid="tray-hide-keyboard" onClick={onHideKeyboard}>
            Hide keyboard
          </Button>
        </div>
      ) : null}
      <div className="ms-tray-line">
        <span>{`Zoom ${String(Math.round((ZOOM_STEPS[zoom] ?? 1) * 100))}%`}</span>
        {mode === 'view' ? (
          // With larger text the four wrap onto a second line rather than run off the screen.
          <span className="row" role="group" aria-label="Move the window" style={{ flexWrap: 'wrap' }}>
            {PAGE_MOVES.map((move) => (
              <Button
                key={move.name}
                aria-label={`Move the window ${move.name}`}
                disabled={room === null || room[move.limit] === 0}
                onClick={() => {
                  onMove(move.across, move.down)
                }}
              >
                {move.label}
              </Button>
            ))}
          </span>
        ) : null}
      </div>
      {/* What the view says, all of it. A screen reader reads it as it reads the thin line. */}
      <div className="ms-tray-status">
        {contact === null ? null : <p data-testid="terminal-contact">{contact}</p>}
        {unsent === null ? null : <p data-testid="terminal-unsent">{unsent}</p>}
        {note === null ? null : (
          <p>
            <Badge tone="warning" data-testid="terminal-place-note" data-kind={note}>
              {noteWords(note)}
            </Badge>
          </p>
        )}
        {warnings.length > 0 || position !== null ? (
          <p>
            {warnings.map((warning) => (
              <Badge key={warning.id} tone="warning" data-testid={warning.id}>
                {warning.words}
              </Badge>
            ))}
            {position === null ? null : <span data-testid="terminal-position">{position}</span>}
            {/* The way back, beside the place words: the view's `live()` alone. Its mouse-down is cancelled, so the
                press takes no focus: the program's field keeps it, and the keyboard stays up. */}
            {onLive === null ? null : (
              <Button
                data-testid="terminal-live"
                aria-label={LIVE_NAME}
                style={{ marginInlineStart: 'var(--gap-2)', verticalAlign: 'middle' }}
                onMouseDown={(event) => {
                  event.preventDefault()
                }}
                onClick={onLive}
              >
                {LIVE}
              </Button>
            )}
          </p>
        ) : null}
        <p>
          <span>{modeWords}</span>{' '}
          {attaching ? (
            <span data-testid="terminal-presentation" data-presentation="attaching">
              {ATTACHING}
            </span>
          ) : presented === null ? null : (
            // Every presentation is said here whole and wrapped; the thin line, which stands in the page
            // whether this tray is open or shut, says any other than a direct one on one line that may cut.
            <span
              ref={sentenceRef}
              tabIndex={presented.state === 'direct' ? undefined : -1}
              data-testid={presented.state === 'direct' ? 'terminal-presentation' : 'terminal-presentation-whole'}
              data-presentation={presented.state}
            >
              {presented.sentence}
            </span>
          )}
        </p>
      </div>
      <div className="ms-tray-line">
        <Button data-testid="tray-output" onClick={onOutput}>
          Output
        </Button>
      </div>
    </div>
  )
}
