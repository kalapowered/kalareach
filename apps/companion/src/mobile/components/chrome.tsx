/**
 * The two bars, and the glyphs on them.
 *
 * The bars are the only chrome on a phone, so they carry the whole answer to "where am I, where
 * can I go, and how do I get out". The tab bar names its destinations for what is in them rather
 * than for a category, and the title bar says what this screen is and what the host connection is
 * doing.
 */

import { useLayoutEffect, useRef, type ReactNode, type RefObject } from 'react'

import type { StillReaching } from '../../host/port'
import { lostLine, unreadLine, type UnreadAnswer } from '../../model/connection-line'
import { StatusLine } from '../../components/ui'
import { minimumTarget, showsBackControl, type Surface } from '../platform'

/**
 * Publishes how high the bar in `element` is, on the document as `property`, for what rests clear of
 * it: a passing message keeps between the two bars. The whole box is watched, since the bar's padding
 * changes with the platform's inset and with nothing inside it.
 */
export function usePublishedHeight(element: RefObject<HTMLElement | null>, property: string): void {
  useLayoutEffect(() => {
    const bar = element.current
    if (bar === null) return
    const root = document.documentElement
    const measure = () => {
      root.style.setProperty(property, `${String(bar.offsetHeight)}px`)
    }
    measure()
    const observer = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(measure)
    observer?.observe(bar, { box: 'border-box' })
    return () => {
      observer?.disconnect()
      root.style.removeProperty(property)
    }
  }, [element, property])
}

/** One destination in the tab bar. */
export interface Destination {
  readonly id: string
  readonly label: string
  readonly glyph: ReactNode
  /** How many things there are to act on, which the badge shows. Zero shows nothing. */
  readonly badge?: number
}

/**
 * The bar along the bottom. It is one row at every text size: its labels grow with the text up to a
 * cap (`--tab-label-size`) and stay there, so a tab keeps its glyph, its whole label and a finger's
 * target, and the content above the bar takes what the larger text needs.
 */
export function TabBar({
  destinations,
  current,
  onChoose,
  surface
}: {
  readonly destinations: readonly Destination[]
  readonly current: string
  readonly onChoose: (id: string) => void
  readonly surface: Surface
}): ReactNode {
  const target = minimumTarget(surface)
  const bar = useRef<HTMLElement | null>(null)
  usePublishedHeight(bar, '--tabbar-room')
  return (
    <nav className="m-tabbar" aria-label="Sections" ref={bar}>
      {destinations.map((destination) => (
        <button
          key={destination.id}
          type="button"
          className="m-tab"
          style={{ minInlineSize: target, minBlockSize: target }}
          aria-current={destination.id === current ? 'page' : undefined}
          onClick={() => {
            onChoose(destination.id)
          }}
        >
          <span className="m-tab-glyph" aria-hidden="true">
            {destination.glyph}
            {destination.badge && destination.badge > 0 ? (
              <span className="m-tab-badge">{destination.badge > 99 ? '99+' : destination.badge}</span>
            ) : null}
          </span>
          <span className="m-tab-label" data-label={destination.label}>{destination.label}</span>
          {destination.badge && destination.badge > 0 ? (
            <span className="visually-hidden">{`, ${destination.badge} waiting for you`}</span>
          ) : null}
        </button>
      ))}
    </nav>
  )
}

/**
 * The control in the top bar that opens the settings, on every screen. It is the size a target is on
 * this platform in both dimensions, like the back control beside it.
 */
export function SettingsButton({
  onPress,
  surface
}: {
  readonly onPress: () => void
  readonly surface: Surface
}): ReactNode {
  const target = minimumTarget(surface)
  return (
    <button
      type="button"
      className="icon-btn"
      style={{ minInlineSize: target, minBlockSize: target }}
      aria-label="Settings"
      aria-haspopup="dialog"
      onClick={onPress}
    >
      <SettingsGlyph />
    </button>
  )
}

/** The bar along the top. */
export function TopBar({
  title,
  onBack,
  backLabel,
  action,
  connection,
  surface
}: {
  readonly title: string
  readonly onBack?: () => void
  readonly backLabel?: string
  readonly action?: ReactNode
  /** Where the connection stands, or null before anything has answered which. */
  readonly connection: {
    readonly connected: boolean
    readonly reason: string | null
    readonly reaching: StillReaching | null
    /** The host in use, where it answered and this application could not read the answer. */
    readonly unread: UnreadAnswer | null
  } | null
  readonly surface: Surface
}): ReactNode {
  const target = minimumTarget(surface)
  const bar = useRef<HTMLElement | null>(null)
  usePublishedHeight(bar, '--topbar-room')
  // Android has a system back gesture and a system affordance; a second one in the bar would be a
  // second way to do the same thing in a place the platform does not put it.
  const back = onBack && showsBackControl(surface)
  // A host that answered and could not be read is there: the bar says the title of its line as plain
  // words, and never the lost line or 'Offline'.
  const unread = connection?.unread ?? null
  const unreadWords = unread === null ? null : unreadLine(unread)
  // The words for a connection that is not live. A slow try's sentence shows whole and has no title.
  const lost = connection === null || connection.connected || unread !== null ? null : lostLine(connection)
  return (
    <header className="m-topbar" ref={bar}>
      <span className="m-topbar-side">
        {back ? (
          <button
            type="button"
            className="icon-btn"
            style={{ minInlineSize: target, minBlockSize: target }}
            aria-label={backLabel ?? 'Back'}
            onClick={onBack}
          >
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
          </button>
        ) : null}
      </span>
      <h1>{title}</h1>
      <span className="m-topbar-side">{action}</span>
      {/* The one place a reader is told that contact is lost. It is always in the page, so its change is spoken once; the line below is met by navigation. */}
      <p className="visually-hidden" aria-live="polite">
        {unreadWords ?? (connection !== null && !connection.connected ? 'Offline' : '')}
      </p>
      <p className="m-connection" title={lost === null || lost.marked ? undefined : (connection?.reason ?? undefined)}>
        {connection === null ? (
          // Before the first answer there is no state to show, so there is no dot to colour.
          <span>Checking the connection…</span>
        ) : unreadWords !== null ? (
          <span className="status-words">{unreadWords}</span>
        ) : lost === null ? null : (
          <StatusLine connected={connection.connected} wordsClass={lost.marked ? 'm-connection-whole' : undefined}>
            {lost.words}
          </StatusLine>
        )}
      </p>
    </header>
  )
}

/* ---- Glyphs ---------------------------------------------------------------------------------- */

/** A bell: what is waiting for you. */
export function AttentionGlyph(): ReactNode {
  return (
    <svg viewBox="0 0 24 24" width="22" height="22" aria-hidden="true" focusable="false">
      <path
        d="M12 4a5 5 0 0 0-5 5v3.5L5.5 16h13L17 12.5V9a5 5 0 0 0-5-5Zm0 16a2.2 2.2 0 0 0 2.1-1.6H9.9A2.2 2.2 0 0 0 12 20Z"
        fill="none"
        stroke="currentColor"
        strokeWidth="1.6"
        strokeLinejoin="round"
      />
    </svg>
  )
}

/** A terminal prompt: the sessions. */
export function SessionsGlyph(): ReactNode {
  return (
    <svg viewBox="0 0 24 24" width="22" height="22" aria-hidden="true" focusable="false">
      <rect
        x="3.5"
        y="5"
        width="17"
        height="14"
        rx="2.5"
        fill="none"
        stroke="currentColor"
        strokeWidth="1.6"
      />
      <path
        d="m7.5 10 2.5 2-2.5 2M13 14h3.5"
        fill="none"
        stroke="currentColor"
        strokeWidth="1.6"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
    </svg>
  )
}

/** A machine: the hosts. */
export function HostsGlyph(): ReactNode {
  return (
    <svg viewBox="0 0 24 24" width="22" height="22" aria-hidden="true" focusable="false">
      <rect
        x="3.5"
        y="4.5"
        width="17"
        height="6"
        rx="1.8"
        fill="none"
        stroke="currentColor"
        strokeWidth="1.6"
      />
      <rect
        x="3.5"
        y="13.5"
        width="17"
        height="6"
        rx="1.8"
        fill="none"
        stroke="currentColor"
        strokeWidth="1.6"
      />
      <path d="M7 7.5h.01M7 16.5h.01" stroke="currentColor" strokeWidth="2" strokeLinecap="round" />
    </svg>
  )
}

/** Two sliders: the settings. */
export function SettingsGlyph(): ReactNode {
  return (
    <svg viewBox="0 0 24 24" width="20" height="20" aria-hidden="true" focusable="false">
      <path
        d="M4 8h8.5M17.5 8H20M4 16h2.5M11.5 16H20"
        fill="none"
        stroke="currentColor"
        strokeWidth="1.8"
        strokeLinecap="round"
      />
      <circle cx="15" cy="8" r="2.5" fill="none" stroke="currentColor" strokeWidth="1.8" />
      <circle cx="9" cy="16" r="2.5" fill="none" stroke="currentColor" strokeWidth="1.8" />
    </svg>
  )
}
