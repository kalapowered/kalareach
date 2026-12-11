/**
 * The computers the account lists, in the phone's Computers place.
 *
 * A listed row is information for the person and never a way to a computer: it carries no control
 * that pairs, connects or approves, and it hands the pairing flow nothing. The rows that remain
 * after matching are the ones this phone is not paired with; a paired card gains one quiet row of
 * its own when the account lists it too. Each row's day and its Remove stand one tap away behind the
 * row's details, as a card's Forget does.
 *
 * A list that has not been read draws nothing. A list that could not be read says so in one quiet
 * line, and a signed-out account, a sign-in without the right to read the list and a service that
 * lists no computers draw nothing here: the first run is where those are said.
 */

import { useId, useState, type ReactNode } from 'react'

import { HostMark } from '../../components/HostMark'
import { listedName, listedNote, RemoveListed } from '../../components/RemoveListed'
import type { ListedHandle } from '../../components/useListedComputers'
import type { HostRow } from '../../host/port'
import {
  LISTED_IN_ACCOUNT,
  LISTED_READ_FAILED,
  listedOn,
  listedRowWords,
  type ListedComputer
} from '../../model/account'
import { useNow } from './data'
import { ComputerGlyph } from './parts'

/** The rows of the latest read, whether or not this phone is paired with them. */
function rowsOf(listed: ListedHandle): readonly ListedComputer[] {
  return listed.read?.state === 'listed' ? listed.read.rows : []
}

/**
 * The listed row of the paired computer `host`, when there is exactly one. The row is found among the
 * rows that native code marked as paired here, which needs both keys of one pairing record, and the
 * card's mark only picks the card among them. The row and the card are matched by the mark both
 * carry, which is a display aid and not an identity, so a mark that two paired computers or two
 * rows share matches nothing.
 */
export function listedRowOf(
  listed: ListedHandle,
  host: HostRow,
  paired: readonly HostRow[]
): ListedComputer | null {
  if (paired.filter((each) => each.mark === host.mark).length !== 1) return null
  const rows = rowsOf(listed).filter((row) => row.here && row.mark === host.mark)
  return rows.length === 1 ? (rows[0] ?? null) : null
}

/** The computers the account lists that this phone is not paired with. */
export function ListedSection({
  listed,
  target,
  onGone
}: {
  readonly listed: ListedHandle
  readonly target: number
  /** Called when a row is removed, for the place to put the focus where the person is. */
  readonly onGone: () => void
}): ReactNode {
  const heading = useId()
  if (listed.loading) return <div className="pl-listed" aria-busy="true" />
  if (listed.read?.state === 'could_not_read') {
    return (
      <p className="pl-fact" data-testid="listed-read-failed">
        {LISTED_READ_FAILED}
      </p>
    )
  }
  const rows = rowsOf(listed).filter((row) => !row.here)
  if (rows.length === 0) return null
  return (
    <section className="pl-listed" aria-labelledby={heading} data-testid="listed-section">
      <h2 id={heading} className="visually-hidden">
        {LISTED_IN_ACCOUNT}
      </h2>
      <ListedRows rows={rows} listed={listed} target={target} onGone={onGone} />
    </section>
  )
}

/** The rows of listed computers, and under them the line that says how a computer is paired. */
export function ListedRows({
  rows,
  listed,
  target,
  onGone
}: {
  readonly rows: readonly ListedComputer[]
  readonly listed: ListedHandle
  readonly target: number
  readonly onGone: () => void
}): ReactNode {
  return (
    <>
      <ul className="pl-cards" data-testid="listed-cards">
        {rows.map((row) => (
          <ListedCard
            key={row.reference}
            row={row}
            note={listedNote(row, rows)}
            listed={listed}
            target={target}
            onGone={onGone}
          />
        ))}
      </ul>
      <p className="pl-fact" data-testid="listed-pair-line">
        On that computer, run <code>kr pair</code>.
      </p>
    </>
  )
}

/** One listed computer this phone is not paired with. */
function ListedCard({
  row,
  note,
  listed,
  target,
  onGone
}: {
  readonly row: ListedComputer
  /** The first group of the row's mark, where another row lists the same platform. */
  readonly note: string | null
  readonly listed: ListedHandle
  readonly target: number
  readonly onGone: () => void
}): ReactNode {
  const [open, setOpen] = useState(false)
  // The day is drawn against the clock as it moves on, so a day of another year says its year the
  // moment the year turns.
  const now = useNow()
  const details = useId()
  const removal = listed.removals.get(row.reference)
  const day = listedOn(row.listed_at_ms, now)
  return (
    <li
      className="pl-card pl-card-listed"
      data-testid="listed-card"
      data-removing={removal === 'removing' ? 'true' : undefined}
    >
      <div className="pl-card-top">
        <div className="pl-card-main">
          <span className="pl-tile" aria-hidden="true">
            <ComputerGlyph />
          </span>
          <span className="pl-body">
            <span className="pl-line">
              <span className="pl-title">{listedRowWords(row.platform, 'phone')}</span>
              {note === null ? null : (
                <span className="pl-mark" data-testid="listed-mark-note">
                  {note}
                </span>
              )}
            </span>
          </span>
        </div>
        <button
          type="button"
          className="pl-more"
          data-testid="listed-details-toggle"
          style={{ minBlockSize: target, minInlineSize: target }}
          aria-expanded={open}
          aria-controls={details}
          aria-label={`Details of ${listedName(row, note)}`}
          onClick={() => {
            setOpen(!open)
          }}
        >
          <svg viewBox="0 0 24 24" width="20" height="20" aria-hidden="true" focusable="false">
            <path
              d={open ? 'm6 15 6-6 6 6' : 'm6 9 6 6 6-6'}
              fill="none"
              stroke="currentColor"
              strokeWidth="1.8"
              strokeLinecap="round"
              strokeLinejoin="round"
            />
          </svg>
        </button>
      </div>
      {open ? (
        <div className="pl-details" id={details} data-testid="listed-details">
          <dl className="pl-facts">
            <div className="pl-facts-row" data-testid="listed-mark">
              <dt>Fingerprint</dt>
              <dd>
                <HostMark mark={row.mark} />
              </dd>
            </div>
          </dl>
          {day === null ? null : (
            <p className="pl-fact" data-testid="listed-day">
              {day}
            </p>
          )}
          <RemoveListed
            computer={row}
            note={note}
            listed={listed}
            device="phone"
            target={target}
            onGone={onGone}
          />
        </div>
      ) : null}
    </li>
  )
}
