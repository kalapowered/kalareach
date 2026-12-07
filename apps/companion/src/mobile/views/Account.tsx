/**
 * The account page: who you are, what you have used, and nothing to buy.
 *
 * Section 17 permits exactly two things on a store build: signing in, and seeing usage. Signing in
 * hands the passkey ceremony to the system browser on reach.kala.to, which this page names as text;
 * there is no payment form, no embedded checkout and no control whose purpose is to send a person
 * somewhere to buy something. The page says what the account is and what it has used, and no more.
 */

import { useEffect, useRef, type ReactNode } from 'react'

import { useApp } from '../../app/state'
import { useAccount } from '../../components/AccountPanel'
import { DeleteAccount, useDeletion } from '../../components/DeleteAccount'
import { Button } from '../../components/ui'
import { Wording } from '../../components/Wording'
import {
  ACCOUNT_HOST,
  describeAccount,
  describeOutcome,
  describeUnavailable,
  describeUsage,
  usageFraction,
  type AccountView,
  type Channel,
  type UsageView
} from '../../model/account'
import { minimumTarget, type Surface } from '../platform'
import { ControlRow, Group, PressRow } from '../settings/rows'

/** The account page. */
export function Account({
  surface,
  channel
}: {
  readonly surface: Surface
  readonly channel: Channel
}): ReactNode {
  const { port } = useApp()
  const account = useAccount(port)
  const { view, usage } = account
  const target = minimumTarget(surface)
  const deletion = useDeletion(port, view)
  const statusRef = useRef<HTMLDivElement | null>(null)
  const cancelRef = useRef<HTMLButtonElement | null>(null)
  const entryRef = useRef<HTMLButtonElement | null>(null)
  const previous = useRef<AccountView['state'] | null>(null)
  const wasOpen = useRef(false)

  // Leaving the deletion puts focus back where it began: on the row that opened it, or, when the
  // account is gone and the row with it, on the status of the page that is left.
  useEffect(() => {
    if (wasOpen.current && !deletion.open) {
      const place = entryRef.current ?? statusRef.current
      place?.focus()
    }
    wasOpen.current = deletion.open
  }, [deletion.open])

  // While the browser is open, Cancel is the first control. On the way back, focus goes to the
  // status, so VoiceOver and TalkBack read how the attempt ended.
  useEffect(() => {
    const before = previous.current
    previous.current = view?.state ?? null
    if (!view) return
    if (view.state === 'browser_open') {
      cancelRef.current?.focus()
      return
    }
    if (before === 'browser_open' || before === 'finishing') {
      statusRef.current?.focus()
    }
  }, [view])

  // Every channel signs in and shows usage, and none carries a way to pay, so the channel changes
  // nothing the page draws.
  if (!view) {
    return <div data-testid="mobile-account" data-channel={channel} aria-busy="true" />
  }

  const outcome = view.state === 'signed_out' || view.state === 'signed_in' ? view.outcome : null
  const offersSignIn = view.state === 'signed_out' || view.state === 'ended'
  const busy = view.state === 'browser_open' || view.state === 'finishing'

  return (
    <div data-testid="mobile-account" data-channel={channel}>
      <div className="ms-page" data-testid="account-panel">
        <div className="ms-page" hidden={deletion.open}>
          <Group>
            {view.state === 'signed_in' ? (
              <ControlRow
                surface={surface}
                title={view.name ?? view.email ?? 'Signed in'}
                detail={view.name !== null ? (view.email ?? undefined) : undefined}
                testId="account-signed-in"
              >
                <Button style={{ minBlockSize: target }} onClick={account.signOut}>
                  Sign out
                </Button>
              </ControlRow>
            ) : busy ? (
              <ControlRow surface={surface} title="Signing in" testId="account-signing-in">
                {view.state === 'browser_open' ? (
                  <button
                    type="button"
                    className="btn"
                    ref={cancelRef}
                    style={{ minBlockSize: target }}
                    onClick={account.cancel}
                  >
                    Cancel
                  </button>
                ) : null}
              </ControlRow>
            ) : (
              <ControlRow
                surface={surface}
                title="Not signed in"
                detail={ACCOUNT_HOST}
                testId="account-signed-out"
              >
                {offersSignIn ? (
                  <Button tone="primary" style={{ minBlockSize: target }} onClick={account.signIn}>
                    Sign in
                  </Button>
                ) : null}
              </ControlRow>
            )}
          </Group>
          <div
            role="status"
            tabIndex={-1}
            ref={statusRef}
            aria-busy={view.state === 'finishing'}
            data-testid="account-status"
          >
            {busy ? (
              <p className="ms-note">
                <Wording of={describeAccount(view)} />
              </p>
            ) : null}
            {view.state === 'unavailable' ? (
              <p className="ms-note">{describeUnavailable(view.reason)}</p>
            ) : null}
            {outcome ? <p className="ms-note">{describeOutcome(outcome)}</p> : null}
          </div>

          {view.state === 'signed_in' ? (
            <>
              <UsageGroup
                surface={surface}
                readable={view.usage_readable}
                usage={usage}
                onRetry={account.readUsage}
              />
              <Group>
                <PressRow
                  surface={surface}
                  title="Delete account"
                  tone="danger"
                  testId="delete-account-open"
                  buttonRef={entryRef}
                  onPress={deletion.begin}
                />
              </Group>
            </>
          ) : null}
        </div>
        {deletion.open ? <DeleteAccount flow={deletion} surface={surface} /> : null}
      </div>
    </div>
  )
}

/** Usage: figures and meters, and one line where there are none. */
function UsageGroup({
  surface,
  readable,
  usage,
  onRetry
}: {
  readonly surface: Surface
  readonly readable: boolean
  readonly usage: UsageView | null
  readonly onRetry: () => void
}): ReactNode {
  const heading = usage?.state === 'read' ? usage.period_label : 'Usage'
  let body: ReactNode = null
  if (!readable || usage?.state === 'not_granted') {
    body = <p className="ms-note">This sign-in cannot read usage.</p>
  } else if (usage === null) {
    body = <p className="ms-note">Usage has not been read yet.</p>
  } else if (usage.state === 'could_not_read') {
    body = (
      <ControlRow surface={surface} title="Usage could not be read">
        <Button style={{ minBlockSize: minimumTarget(surface) }} onClick={onRetry}>
          Try again
        </Button>
      </ControlRow>
    )
  } else if (usage.state === 'read') {
    body = usage.lines.map((line) => {
      const fraction = usageFraction(line)
      return (
        <div key={line.label} className="ms-command" data-testid="account-usage">
          <span className="ms-row">
            <span className="ms-row-text ms-row-title">{line.label}</span>
            <span className="ms-row-value">{describeUsage(line)}</span>
          </span>
          {fraction === null ? null : (
            <span
              className="ms-meter"
              role="meter"
              aria-label={`${line.label}: ${describeUsage(line)}`}
              aria-valuenow={line.used}
              aria-valuemin={0}
              aria-valuemax={line.included ?? undefined}
            >
              <span style={{ inlineSize: `${String(Math.round(fraction * 100))}%` }} />
            </span>
          )}
        </div>
      )
    })
  }
  return <Group title={heading}>{body}</Group>
}
