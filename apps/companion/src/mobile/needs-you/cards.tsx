/**
 * What waits for the person, as cards.
 *
 * A card says which session asks, who asks and where, how long it has waited, and what it asks, in
 * the words the host served for it. It has one control, Review, and a tap anywhere on the card is
 * that control. No answer is given here: the list is read again while it is on the screen, and a
 * card that moved under the thumb could put the wrong request under it. The answer is made in the
 * sheet, which holds one request still.
 *
 * Three or more waiting items are drawn as one line each, so the whole of what waits is in view.
 */

import type { ReactNode } from 'react'

import { Button } from '../../components/ui'
import { describeElapsed, type HostedRow } from '../../model/attention'
import './needs-you.css'

/** What a card, a line and the sheet say of one waiting item. */
export interface CardFacts {
  readonly entry: HostedRow
  /** The session, as its host numbers it: "Session 12". */
  readonly session: string
  /** Where the item is from, for a screen reader: the computer and the session. */
  readonly where: string
  /** The program in the session's foreground, when the host in use named it. */
  readonly agent: string | null
  readonly computer: string
  /** How long the item has waited, by this device's clock. */
  readonly waitingMs: number
}

/** Who asks, and where: the agent and the computer, or the computer alone. */
export function whoAsks(facts: CardFacts): string {
  return facts.agent === null ? facts.computer : `${facts.agent} · ${facts.computer}`
}

/** What the item asks, as its card says it. */
export function requestOf(facts: CardFacts): {
  /** The line before a command, when there is one. */
  readonly lead: string | null
  /** A command, for the code box. */
  readonly command: string | null
  /** The host's own words, when the item has no command to show. */
  readonly words: string
} {
  const { item, title } = facts.entry.row
  if (item.rule === 'attention.pending_approval' && item.summary !== null) {
    // The host's line reads "<agent> asks to run <command>": the command is shown once, as code.
    const asked = /^.+? asks to run (.+)$/s.exec(item.summary)
    return {
      lead: `${facts.agent ?? 'The agent'} wants to run`,
      command: asked?.[1] ?? item.summary,
      words: title
    }
  }
  return { lead: null, command: null, words: title }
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
  onReview
}: {
  readonly facts: CardFacts
  readonly minTarget: number
  readonly onReview: () => void
}): ReactNode {
  const request = requestOf(facts)
  return (
    // A tap anywhere on the card is Review. The keyboard and a screen reader use the control.
    <article
      className="nu-card"
      data-testid="needs-you-card"
      onClick={(event) => {
        if (!(event.target instanceof Element) || event.target.closest('button') === null) onReview()
      }}
      {...marks(facts)}
    >
      <div className="nu-head">
        <h3 className="nu-title">{facts.session}</h3>
        <span className="nu-wait">{describeElapsed(facts.waitingMs)}</span>
      </div>
      <p className="nu-who">{whoAsks(facts)}</p>
      {request.command !== null ? (
        <>
          <p className="nu-ask">{request.lead}</p>
          <pre className="nu-code">
            <code>{request.command}</code>
          </pre>
        </>
      ) : (
        <p className="nu-ask">{request.words}</p>
      )}
      <button
        type="button"
        className="btn nu-review"
        data-review=""
        style={{ minBlockSize: minTarget }}
        aria-label={`Review. ${facts.entry.row.announcement} ${facts.where}.`}
        onClick={onReview}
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
  readonly onReview: () => void
}): ReactNode {
  const request = requestOf(facts)
  return (
    <button
      type="button"
      className="nu-line"
      data-testid="needs-you-line"
      data-review=""
      style={{ minBlockSize: minTarget }}
      aria-label={`Review. ${facts.entry.row.announcement} ${facts.where}.`}
      onClick={onReview}
      {...marks(facts)}
    >
      <span className="nu-line-title">
        {facts.session}
        <span className="nu-line-where"> · {facts.computer}</span>
      </span>
      <span className="nu-line-ask">{request.command ?? request.words}</span>
      <span className="nu-wait">{describeElapsed(facts.waitingMs)}</span>
    </button>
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
