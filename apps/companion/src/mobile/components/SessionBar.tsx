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
 *
 * Before the settings, in the trailing group, it holds the control for the session's actions (closing
 * the session) wherever this device may close it, so that every such session has the one place for it.
 */

import { useCallback, useRef, useSyncExternalStore, type ReactNode } from 'react'

import { useApp } from '../../app/state'
import { useHeldConnection } from '../../app/rights'
import { rightsOf } from '../../model/openings'
import type { SessionVisit } from '../model/back'
import { minimumTarget, type Surface } from '../platform'
import type { Status } from '../places/model'
import { StatusPill } from '../places/parts'
import { CloseSession } from '../session/CloseSession'
import { SettingsButton, usePublishedHeight } from './chrome'
import './started-title.css'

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
  visitComputerKey,
  title,
  backName,
  waiting,
  surface,
  status,
  agent,
  onBack,
  onClosed,
  onSettings
}: {
  readonly sessionId: string
  readonly visitComputerKey: SessionVisit['visitComputerKey']
  /** The list title, the plain word or the number from a confirmed start. */
  readonly title: string | { readonly number: string } | { readonly pinned: string }
  /** What the way back is called: the place it leads to, and how many things wait for the person. */
  readonly backName: string
  /** How many things wait for the person, which the mark on the way back shows above zero. */
  readonly waiting: number | null
  readonly surface: Surface
  readonly status: Status | null
  readonly agent: string | null
  readonly onBack: () => void
  /** Leads away from the session once the host has applied a close of it. */
  readonly onClosed: () => void
  readonly onSettings: () => void
}): ReactNode {
  const target = minimumTarget(surface)
  const bar = useRef<HTMLElement | null>(null)
  usePublishedHeight(bar, '--topbar-room')
  // What the host decided for the session's opening: the control is there where it holds the close.
  const { openings } = useApp()
  const { rights: connectionRights } = useHeldConnection()
  const subscribe = useCallback((listener: () => void) => openings.subscribe(listener), [openings])
  const opened = useSyncExternalStore(subscribe, () => openings.get(sessionId))
  const rights = opened === undefined ? null : rightsOf(opened, connectionRights)
  const holdsClose = rights?.includes('session.close') === true
  const pinned = typeof title !== 'string' && 'pinned' in title
  const heading = pinned ? title.pinned
    : typeof title === 'string' || rights?.includes('session.view') ? title : 'Session'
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
          {waiting !== null && waiting > 0 ? (
            <span className="m-back-mark" aria-hidden="true" data-testid="waiting-mark">
              {markOf(waiting)}
            </span>
          ) : null}
        </button>
      </span>
      <div className="m-sessionbar-title">
        {typeof heading === 'string' ? (
          <h1>{heading}</h1>
        ) : (
          <h1 className="m-started-title" aria-label={`Session ${heading.number}`}>
            <span>Session </span>{heading.number}
          </h1>
        )}
        <div className="m-sessionbar-state">{status === null ? null : <StatusPill status={status} />}</div>
      </div>
      <span className="m-topbar-side">
        <CloseSession
          sessionId={sessionId}
          visitComputerKey={visitComputerKey}
          agent={agent}
          pinnedName={pinned && rights?.includes('session.view') ? title.pinned : undefined}
          holdsClose={holdsClose}
          target={target}
          onClosed={onClosed}
        />
        <SettingsButton surface={surface} onPress={onSettings} />
      </span>
    </header>
  )
}
