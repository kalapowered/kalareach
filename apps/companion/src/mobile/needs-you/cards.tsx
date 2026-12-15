/**
 * What waits for the person, as cards.
 *
 * A card says what it asks, in the words the host served for it, and how long it has waited; under
 * that, which session asks and on which computer. Who asked is read in the sheet, from the request
 * itself. It has one control, Review, and a tap anywhere on the card is that control. The first card
 * of the place is the next thing to do, and its control is the one filled shape of the place; every
 * other card's control has the tonal look. No answer is given here: the list is read again while it
 * is on the screen, and a card that moved under the thumb could put the wrong request under it. The
 * answer is made in the sheet, which holds one request still.
 *
 * With three or more waiting requests the first is a card and the rest are one line each, so the
 * whole of what waits is in view.
 */

import type { ReactNode } from 'react'

import { Button } from '../../components/ui'
import { describeElapsed, type HostedRow } from '../../model/attention'
import './needs-you.css'

/** The look of a card's control: the filled one for the first card of the place, the tonal one for the rest. */
function actionClass(primary: boolean): string {
  return primary ? 'btn btn-primary nu-review' : 'btn nu-tonal nu-review'
}

/** What a card, a line and the sheet say of one waiting item. */
export interface CardFacts {
  readonly entry: HostedRow
  /** The session, as its host numbers it: "Session 12". */
  readonly session: string
  /** Where the item is from, for a screen reader: the computer and the session. */
  readonly where: string
  /** The computer the item is from. The card names no asker: who asked is read in the sheet. */
  readonly computer: string
  /** The computer as the locks of its answers name it. */
  readonly computerKey: string
  /** How long the item has waited, by this device's clock. */
  readonly waitingMs: number
}

/** The facts that every card and line carries for a test or a screen reader to find it by. */
function marks(facts: CardFacts): Record<string, string> {
  const { item, kind } = facts.entry.row
  return {
    'data-attention': item.key,
    'data-host': facts.entry.host.name,
    'data-kind': kind,
    'data-rule': item.rule
  }
}

/** One waiting item as a card: who and where, how long, what it asks, and Review. */
export function NeedsYouCard({
  facts,
  minTarget,
  primary,
  onReview
}: {
  readonly facts: CardFacts
  readonly minTarget: number
  /** Whether this is the first card of the place, whose control is filled. */
  readonly primary: boolean
  readonly onReview: (button: HTMLButtonElement) => void
}): ReactNode {
  return (
    // A tap anywhere on the card is Review. The keyboard and a screen reader use the control.
    <article
      className="nu-card"
      data-testid="needs-you-card"
      onClick={(event) => {
        if (event.target instanceof Element && event.target.closest('button')) return
        const button = event.currentTarget.querySelector<HTMLButtonElement>('[data-review]')
        if (button) onReview(button)
      }}
      {...marks(facts)}
    >
      <div className="nu-head">
        {/* The host's own words, as they arrive: what the request holds is read in the sheet. */}
        <h3 className="nu-title">{facts.entry.row.title}</h3>
        <span className="nu-wait">{describeElapsed(facts.waitingMs)}</span>
      </div>
      <p className="nu-who">
        {facts.session} · {facts.computer}
      </p>
      <button
        type="button"
        className={actionClass(primary)}
        data-review=""
        style={{ minBlockSize: minTarget }}
        aria-label={`Review. ${facts.entry.row.announcement} ${facts.where}.`}
        onClick={(event) => onReview(event.currentTarget)}
      >
        Review
      </button>
    </article>
  )
}

/** One waiting item as a single line, for three or more waiting. The whole line is Review. */
export function NeedsYouLine({
  facts,
  minTarget,
  onReview
}: {
  readonly facts: CardFacts
  readonly minTarget: number
  readonly onReview: (button: HTMLButtonElement) => void
}): ReactNode {
  return (
    <button
      type="button"
      className="nu-line"
      data-testid="needs-you-line"
      data-review=""
      style={{ minBlockSize: minTarget }}
      aria-label={`Review. ${facts.entry.row.announcement} ${facts.where}.`}
      onClick={(event) => onReview(event.currentTarget)}
      {...marks(facts)}
    >
      <span className="nu-line-title">
        {facts.session}
        <span className="nu-line-where"> · {facts.computer}</span>
      </span>
      <span className="nu-line-ask">{facts.entry.row.title}</span>
      <span className="nu-wait">{describeElapsed(facts.waitingMs)}</span>
    </button>
  )
}

/** One press on the session link or its terminal button. */
export interface AgentVisit {
  readonly facts: CardFacts
  readonly sessionId: string
  readonly origin: string
  readonly pane: 'chat' | 'terminal'
}

/** What the card of an agent's item says and does, whichever of its two kinds it is. */
interface AgentCardProps {
  readonly facts: CardFacts
  readonly minTarget: number
  /** Whether this is the first card of the place, whose control is filled. */
  readonly primary: boolean
  /** Whether the card says 'Needs you': not where every card on the screen needs the person. */
  readonly pill: boolean
  readonly onVisit: ((visit: AgentVisit) => void) | null
}

/**
 * The body of the cards of an agent's items: the host's own words and how long, the session, and the
 * session link and the separate way to its terminal. Neither action answers a request.
 */
function AgentCard({
  facts,
  minTarget,
  primary,
  pill,
  onVisit,
  onDismiss,
  testId,
  time
}: AgentCardProps & {
  readonly testId: string
  /** How long the item has been there, in the words of its kind. */
  readonly time: string
  /** Sends the item away for this person, where its kind may be sent away; the card then has a quiet second control. */
  readonly onDismiss: (() => void) | undefined
}): ReactNode {
  const { item } = facts.entry.row
  const sessionId = item.session_id
  const origin = JSON.stringify([facts.computerKey, sessionId, item.key, item.revision])
  const label = `${facts.session} · ${facts.computer}`
  const visit = sessionId === null || onVisit === null
    ? null
    : (pane: AgentVisit['pane']) => onVisit({ facts, sessionId, origin, pane })
  const openTerminal =
    visit === null ? null : (
      <button
        type="button"
        className={actionClass(primary)}
        data-open-terminal=""
        style={{ minBlockSize: minTarget, minInlineSize: minTarget }}
        aria-label={`Open terminal. ${facts.entry.row.announcement} ${facts.where}.`}
        onClick={() => visit('terminal')}
      >
        Open terminal
      </button>
    )
  return (
    <article className="nu-card nu-agent" data-testid={testId} data-agent-origin={origin} {...marks(facts)}>
      <div className="nu-head">
        <h3 className="nu-title">{facts.entry.row.title}</h3>
        <span className="nu-wait">{time}</span>
      </div>
      <div className="nu-sub">
        {visit === null ? (
          <p className="nu-who">{label}</p>
        ) : (
          // A session URL cannot select the paired computer. Keep this link inside the shell.
          <span
            role="link"
            tabIndex={0}
            className="nu-who nu-chat"
            aria-label={`Open the session. ${label}. Chat.`}
            style={{ minBlockSize: minTarget }}
            onClick={() => visit('chat')}
            onKeyDown={(event) => {
              if (event.key !== 'Enter' || event.repeat) return
              event.preventDefault()
              visit('chat')
            }}
          >
            {label}
          </span>
        )}
        {pill ? (
          <span className="nu-pill" data-state="needs">
            Needs you
          </span>
        ) : null}
      </div>
      {onDismiss === undefined ? (
        openTerminal
      ) : (
        <div className="nu-actions">
          {openTerminal}
          <Button
            tone="quiet"
            data-dismiss=""
            style={{ minBlockSize: minTarget, minInlineSize: minTarget }}
            aria-label={`Dismiss. ${facts.entry.row.announcement} ${facts.where}.`}
            onClick={onDismiss}
          >
            Dismiss
          </Button>
        </div>
      )}
    </article>
  )
}

/** One agent that waits for the person, and for how long it has waited. A wait is not dismissed. */
export function AgentWaitingCard(props: AgentCardProps): ReactNode {
  return (
    <AgentCard
      {...props}
      testId="needs-you-agent-card"
      time={describeElapsed(props.facts.waitingMs)}
      onDismiss={undefined}
    />
  )
}

/**
 * One agent that finished a turn in a session, and how long ago. It waits for nobody, so the card
 * never says 'Needs you'; it is there so that the way to the terminal stands beside what waits. The
 * host ends the item when an agent of the session goes on, so after an agent has exited the person
 * sends the card away with Dismiss, the quiet second control.
 */
export function FinishedTurnCard(
  props: Omit<AgentCardProps, 'pill'> & { readonly onDismiss: () => void }
): ReactNode {
  return (
    <AgentCard
      {...props}
      pill={false}
      testId="needs-you-finished-card"
      time={`${describeElapsed(props.facts.waitingMs)} ago`}
    />
  )
}

/** A session of the host in use whose summary says that an agent is busy. */
export interface WorkingSession {
  readonly id: string
  readonly number: string
  /** The program in the session's foreground, when the host named one. */
  readonly program: string | null
}

/**
 * The sessions of the computer in use that an agent is busy in, below what waits. A session is here
 * only where its summary says so: nothing else is drawn as working.
 */
export function WorkingList({
  sessions,
  minTarget,
  onOpen
}: {
  readonly sessions: readonly WorkingSession[]
  readonly minTarget: number
  readonly onOpen: (sessionId: string) => void
}): ReactNode {
  if (sessions.length === 0) return null
  return (
    <section className="nu-working" aria-label="Working" data-testid="needs-you-working">
      <h3 className="nu-section">Working</h3>
      <ul className="nu-stack">
        {sessions.map((session) => (
          <li key={session.id}>
            <button
              type="button"
              className="nu-session"
              data-session={session.id}
              style={{ minBlockSize: minTarget }}
              onClick={() => {
                onOpen(session.id)
              }}
            >
              <span className="nu-session-title">Session {session.number}</span>
              {session.program === null ? null : <span className="nu-who">{session.program}</span>}
              <span className="nu-pill">Working</span>
            </button>
          </li>
        ))}
      </ul>
    </section>
  )
}

/** Nothing waits: one calm line, and the way on to the sessions when the shell gives it. */
export function NothingWaits({ onOpenSessions }: { readonly onOpenSessions?: () => void }): ReactNode {
  return (
    <div className="nu-quiet" data-testid="needs-you-quiet">
      <p className="nu-quiet-line">Nothing needs you.</p>
      {onOpenSessions === undefined ? null : (
        <Button tone="quiet" onClick={onOpenSessions}>
          Open sessions
        </Button>
      )}
    </div>
  )
}
