/**
 * The computers the account lists, on a phone that has paired none yet.
 *
 * A person who has installed KalaReach on a computer and signed it in to the account can see it
 * here before any pairing, and learns how to pair it. The list is information and nothing more: no
 * control on this screen pairs, connects or approves, and a listed row hands the pairing flow
 * nothing. Each state is one line and one way on, and Back returns to the first screen. The sign-in
 * is the Account page's own, through the same hook.
 */

import { type ReactNode } from 'react'

import { useApp } from '../../app/state'
import { useAccount } from '../../components/AccountPanel'
import { BACK_LAYER, useBackItem } from '../../components/back-stack'
import { useListedComputers } from '../../components/useListedComputers'
import { Button } from '../../components/ui'
import {
  describeOutcome,
  describeUnavailable,
  LISTED_IN_ACCOUNT,
  LISTED_READ_FAILED,
  type AccountOutcome
} from '../../model/account'
import { ListedRows } from '../places/listed'
import { minimumTarget, type MobilePlatform } from '../platform'
import { Page } from './Page'

const TITLE_ID = 'first-run-account'

/** The phone is paired with no computer on this screen, so no listed row is one of its own. */
const NOT_PAIRED = ''

/** The sign-ins and sign-outs that did not work: each says so once, under the line of the screen. */
const FAILED: ReadonlySet<AccountOutcome> = new Set<AccountOutcome>([
  'refused',
  'unreachable',
  'could_not_return',
  'not_for_this_sign_in',
  'port_busy',
  'timed_out',
  'not_kept',
  'service_refused',
  'browser_failed',
  'sign_out_failed'
])

/** What one state of the screen draws: its one line, its one way on, and whether the account's line follows. */
interface Shown {
  readonly key: string
  readonly title: string
  readonly under?: ReactNode
  readonly action?: ReactNode
  readonly account?: boolean
}

/** The account's computers, with Back to the first screen. */
export function AccountComputers({
  surface,
  back
}: {
  readonly surface: MobilePlatform
  readonly back: () => void
}): ReactNode {
  const { port } = useApp()
  const account = useAccount(port)
  const listed = useListedComputers(port, NOT_PAIRED)
  const { view } = account
  const target = minimumTarget(surface)
  // The platform's Back is the page's own Back control, in every state of the screen.
  useBackItem(BACK_LAYER.page, true, back)

  const backControl = (
    <Button tone="quiet" data-testid="account-computers-back" onClick={back}>
      Back
    </Button>
  )
  const signIn = (
    <Button tone="primary" data-testid="account-sign-in" onClick={account.signIn}>
      Sign in
    </Button>
  )

  let shown: Shown | null = null
  let note: AccountOutcome | null = null
  if (view !== null) {
    switch (view.state) {
      case 'browser_open':
        shown = {
          key: 'signing-in',
          title: 'Signing in',
          action: (
            <Button data-testid="account-cancel" onClick={account.cancel}>
              Cancel
            </Button>
          )
        }
        break
      case 'finishing':
        shown = { key: 'signing-in', title: 'Signing in' }
        break
      case 'unavailable':
        shown = { key: 'unavailable', title: describeUnavailable(view.reason, 'phone') }
        break
      case 'signed_out':
      case 'ended':
      case 'unreadable':
        note = view.state === 'signed_out' ? view.outcome : null
        shown = {
          key: 'signed-out',
          title: "Sign in to see your account's computers.",
          action: signIn
        }
        break
      case 'signed_in': {
        note = view.outcome
        const read = listed.read
        // An answer that says the service lists no computers, or that the read did not work, is what
        // the screen says, whatever the sign-in's flag says. Otherwise a flag that says the sign-in
        // may not read the list wins, over a list as well as before any answer, as does an answer of
        // no scope.
        if (read?.state === 'not_offered') {
          shown = {
            key: 'not-offered',
            title: 'This service does not list computers.',
            account: true
          }
        } else if (read?.state === 'could_not_read' || read?.state === 'signed_out') {
          // An answer of signed out under a sign-in that stands is a read that did not work: the
          // account's own view decides who is signed in, and the person can read again.
          shown = {
            key: 'could-not-read',
            title: LISTED_READ_FAILED,
            action: (
              <Button tone="primary" data-testid="account-try-again" onClick={listed.retry}>
                Try again
              </Button>
            ),
            account: true
          }
        } else if (!view.machines_readable || read?.state === 'no_scope') {
          shown = {
            key: 'no-scope',
            title: "Sign in again to see your account's computers.",
            action: signIn,
            account: true
          }
        } else if (read?.state === 'listed' && read.rows.length === 0) {
          shown = {
            key: 'none-listed',
            title: 'No computers are listed.',
            under: (
              <p className="first-run-lead" data-testid="none-listed-line">
                In a terminal on your computer, run <code>kr account sign-in</code>.
              </p>
            ),
            account: true
          }
        } else if (read?.state === 'listed') {
          shown = {
            key: 'listed',
            title: LISTED_IN_ACCOUNT,
            under: (
              <ListedRows
                rows={read.rows}
                listed={listed}
                target={target}
                onGone={() => {
                  document.getElementById(TITLE_ID)?.focus({ preventScroll: true })
                }}
              />
            ),
            account: true
          }
        }
        break
      }
    }
  }

  const signOut = (
    <Button tone="quiet" data-testid="account-sign-out" onClick={account.signOut}>
      Sign out
    </Button>
  )

  // What a sign-in or a sign-out that did not work says, once, above the account's line: the busy
  // screen says it where the settled one does.
  const outcomeLine =
    note !== null && FAILED.has(note) ? (
      <p className="first-run-note" role="status" data-testid="account-note">
        {describeOutcome(note, 'phone')}
      </p>
    ) : null

  // A view that has not been read, and a list that has not come back, draw nothing and say they are
  // busy. A sign-in that stands still names the account and offers Sign out while the list waits.
  // The busy element holds only what waits: the sentence of a sign-out that failed stands beside it,
  // where a screen reader does not hold it back until the read ends.
  if (shown === null) {
    const waiting = view?.state === 'signed_in' ? (view.name ?? view.email ?? 'Signed in') : null
    return (
      <main className="first-run-page" data-quiet="true">
        <div className="first-run-body">
          {waiting === null ? null : outcomeLine}
          <div aria-busy="true" data-testid="account-computers-loading">
            {waiting === null ? null : (
              <p className="first-run-note" data-testid="account-who">
                {waiting}
              </p>
            )}
          </div>
        </div>
        <div className="first-run-actions">
          <div className="first-run-more">
            {backControl}
            {waiting === null ? null : signOut}
          </div>
        </div>
      </main>
    )
  }

  const who =
    view?.state === 'signed_in' && shown.account === true
      ? (view.name ?? view.email ?? 'Signed in')
      : null
  return (
    <Page
      key={shown.key}
      title={shown.title}
      titleId={TITLE_ID}
      quiet
      actions={
        <>
          {shown.action}
          <div className="first-run-more">
            {backControl}
            {who !== null ? signOut : null}
          </div>
        </>
      }
    >
      {shown.under}
      {outcomeLine}
      {who !== null ? (
        <p className="first-run-note" data-testid="account-who">
          {who}
        </p>
      ) : null}
    </Page>
  )
}
