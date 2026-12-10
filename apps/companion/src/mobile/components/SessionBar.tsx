/**
 * The bar of a session.
 *
 * A session has its own bar and no tab bar: the person is inside one thing, and the bar says which,
 * where they came from and how to leave. It holds a way back that names the place it leads to, the
 * session's title with its one state under it, and the settings. It stands in the shell, outside the
 * boundary around the screen, so that Back and Settings are still there when the screen is not.
 *
 * It is one height in every state: the title takes one line, and the line under it is kept whether a
 * state is drawn there or not. It says nothing of the connection, which the screen's own contact
 * banner says once.
 */

import { useRef, type ReactNode } from 'react'

import { minimumTarget, type Surface } from '../platform'
import { useSessionStatus } from '../model/session-status'
import { StatusPill } from '../places/parts'
import { SettingsButton, usePublishedHeight } from './chrome'

/** The waiting count as the mark shows it: a number, and 99+ beyond that. */
function markOf(waiting: number): string {
  return waiting > 99 ? '99+' : String(waiting)
}

/** The way back: a chevron on iOS, and on Android the system's own arrow. */
function BackGlyph({ surface }: { readonly surface: Surface }): ReactNode {
  return surface === 'android' ? (
    <svg viewBox="0 0 24 24" width="22" height="22" aria-hidden="true" focusable="false">
      <path
        d="M19 12H5.5M11.5 5.5 5 12l6.5 6.5"
        fill="none"
        stroke="currentColor"
        strokeWidth="1.8"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
    </svg>
  ) : (
    <svg viewBox="0 0 24 24" width="20" height="20" aria-hidden="true" focusable="false">
      <path
        d="M15 5 8 12l7 7"
        fill="none"
        stroke="currentColor"
        strokeWidth="1.8"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
    </svg>
  )
}

export function SessionBar({
  sessionId,
  title,
  backName,
  waiting,
  surface,
  connected,
  onBack,
  onSettings
}: {
  readonly sessionId: string
  /** The session's title, or the plain word where no list named it. */
  readonly title: string
  /** What the way back is called: the place it leads to, and how many things wait for the person. */
  readonly backName: string
  /** How many things wait for the person, which the mark on the way back shows above zero. */
  readonly waiting: number
  readonly surface: Surface
  /**
   * Whether a host is being reached now, or null before anything has said. The bar does not show it:
   * a read of the session's state that the host refused is asked again when it changes.
   */
  readonly connected: boolean | null
  readonly onBack: () => void
  readonly onSettings: () => void
}): ReactNode {
  const target = minimumTarget(surface)
  const bar = useRef<HTMLElement | null>(null)
  usePublishedHeight(bar, '--topbar-room')
  const status = useSessionStatus(sessionId, connected)
  return (
    <header className="m-topbar m-sessionbar" ref={bar}>
      <span className="m-topbar-side">
        <button
          type="button"
          className="icon-btn m-back"
          style={{ minInlineSize: target, minBlockSize: target }}
          aria-label={backName}
          onClick={onBack}
        >
          <BackGlyph surface={surface} />
          {waiting > 0 ? (
            <span className="m-back-mark" aria-hidden="true" data-testid="waiting-mark">
              {markOf(waiting)}
            </span>
          ) : null}
        </button>
      </span>
      <div className="m-sessionbar-title">
        <h1>{title}</h1>
        <div className="m-sessionbar-state">{status === null ? null : <StatusPill status={status} />}</div>
      </div>
      <span className="m-topbar-side">
        <SettingsButton surface={surface} onPress={onSettings} />
      </span>
    </header>
  )
}
