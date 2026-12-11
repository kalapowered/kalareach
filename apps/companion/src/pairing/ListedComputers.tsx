/**
 * The computers the account lists, on the desktop's pairing screen.
 *
 * A listed row is information for the person and never a way to a computer: it carries no control
 * that pairs, connects or approves, and it hands the pairing flow nothing. The section draws with
 * no pairing at all, since a person who has paired nothing is the one who most needs to see what the
 * account lists. It shows the computers this one is not paired with, each with its day and Remove.
 *
 * A list that has not been read draws nothing. A list that could not be read says so in one quiet
 * line, and a signed-out account, a sign-in without the right to read the list and a service that
 * lists no computers draw nothing here.
 */

import { useId, useState, type ReactNode } from 'react'

import { useApp } from '../app/state'
import { HostMark } from '../components/HostMark'
import { RemoveListed } from '../components/RemoveListed'
import { useListedComputers } from '../components/useListedComputers'
import {
  LISTED_IN_ACCOUNT,
  LISTED_READ_FAILED,
  LISTED_REMOVE_FAILED,
  listedOn,
  listedRowWords
} from '../model/account'

/**
 * The computers the account lists that this computer is not paired with. `pairings` names the
 * computers this one is paired with, and the list is read again whenever it changes.
 */
export function ListedComputers({
  pairings,
  onGone
}: {
  readonly pairings: string
  /** Called when a row is removed, for the screen to put the focus where the person is. */
  readonly onGone: () => void
}): ReactNode {
  const { port } = useApp()
  const listed = useListedComputers(port, pairings)
  // The day is a day: a screen that stays open past midnight need not move it.
  const [now] = useState(() => Date.now())
  const heading = useId()
  if (listed.loading) return <div className="pairing-listed" aria-busy="true" />
  if (listed.read?.state === 'could_not_read') {
    return (
      <p className="small muted" data-testid="listed-read-failed">
        {LISTED_READ_FAILED}
      </p>
    )
  }
  const rows = listed.read?.state === 'listed' ? listed.read.rows.filter((row) => !row.here) : []
  if (rows.length === 0) return null
  return (
    <section
      aria-labelledby={heading}
      className="pairing-section pairing-listed"
      data-testid="listed-section"
    >
      <h2 id={heading} className="visually-hidden">
        {LISTED_IN_ACCOUNT}
      </h2>
      <ul className="paired-hosts" data-testid="listed-hosts">
        {rows.map((row) => {
          const removal = listed.removals.get(row.reference)
          const day = listedOn(row.listed_at_ms, now)
          return (
            <li
              key={row.reference}
              className="divided-row"
              data-testid="listed-host"
              data-removing={removal === 'removing' ? 'true' : undefined}
            >
              <div className="spacer">
                <strong>{listedRowWords(row.platform, 'computer')}</strong>
                <p className="small muted" data-testid="listed-mark">
                  Fingerprint <HostMark mark={row.mark} />
                </p>
                {day === null ? null : (
                  <p className="small muted" data-testid="listed-day">
                    {day}
                  </p>
                )}
                {removal === 'failed' ? (
                  <p role="alert" className="small danger-text" data-testid="remove-listed-failure">
                    {LISTED_REMOVE_FAILED}
                  </p>
                ) : null}
              </div>
              <RemoveListed computer={row} listed={listed} device="computer" onGone={onGone} />
            </li>
          )
        })}
      </ul>
      <p className="small muted" data-testid="listed-pair-line">
        On that computer, run <code>kr pair</code>.
      </p>
    </section>
  )
}
