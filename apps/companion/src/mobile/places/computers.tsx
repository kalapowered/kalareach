/**
 * The computers place: one card for each computer this phone is paired with.
 *
 * A card says the computer's name, its system, its sessions and how it stands, in plain words. A tap
 * makes it the computer in use, and says that it is reaching it until that is done. What else is
 * known of it, and the way to forget it, stands one tap away behind the card's details, and
 * forgetting is asked once before anything is removed. The computers the account lists that this
 * phone is not paired with stand under the cards, with no control that reaches them: a listed row
 * is information, never a way to a computer. The way to pair another computer opens the pairing
 * flow as it is.
 *
 * A card draws what the connection holds only where the connection is to that very computer: the
 * pairing list can name a computer in use a moment before the connection does, and for that moment
 * the card says its name and that it is reaching it, and nothing of the computer before it.
 */

import { useCallback, useEffect, useRef, useState, type ReactNode } from 'react'

import type { EnvironmentListResult } from '@kalareach/protocol'

import { useApp } from '../../app/state'
import { failureMessage, type HostRow } from '../../host/port'
import { BACK_LAYER, useBackItem } from '../../components/back-stack'
import { Banner, Button } from '../../components/ui'
import { HostMark } from '../../components/HostMark'
import { RemoveListed } from '../../components/RemoveListed'
import { useListedComputers } from '../../components/useListedComputers'
import { LISTED_IN_ACCOUNT, listedDay } from '../../model/account'
import { PairingFlow } from '../../pairing/PairingFlow'
import { choiceUnreadWords } from '../../pairing/words'
import { accountName } from '../../views/account-name'
import { useOtherHosts } from '../model/hosts-inbox'
import { useNotifications } from '../model/push'
import { minimumTarget, type Surface } from '../platform'
import { useNow, usePairedComputers } from './data'
import { ListedSection, listedRowOf } from './listed'
import {
  accessWords,
  computerState,
  markNote,
  refusalLine,
  sessionCount,
  stillReaching,
  systemName,
  unreadWords
} from './model'
import { ComputerGlyph, StatusPill } from './parts'
import { connectionIdentity, connectionKey, useFresh, useRead } from './reach'

/** What one computer's forget stands at: working, or why it failed. */
type Forget = { readonly state: 'working' } | { readonly state: 'failed'; readonly message: string }

/** The computers this phone is paired with, and the way to pair another. */
export function MobileHosts({
  surface,
  connected,
  environmentId
}: {
  readonly surface: Surface
  /** Whether a host is being reached now, or null before anything has said. */
  readonly connected?: boolean | null
  /** The environment the connection belongs to, which says which host is reached. */
  readonly environmentId?: string | null
}): ReactNode {
  const { port, say } = useApp()
  const { hosts: computers, choice } = usePairedComputers()
  // The account's list says which rows are paired here as it is read, so it is read again when the
  // computers this phone is paired with change.
  const inAccount = useListedComputers(
    port,
    computers === null || computers === 'unavailable'
      ? ''
      : computers.map((each) => each.reference).join(',')
  )
  const notifications = useNotifications()
  const others = useOtherHosts()
  const now = useNow()
  const target = minimumTarget(surface)
  const place = useRef<HTMLDivElement | null>(null)

  // The computer the connection is to, by its reference: a card draws the connection's facts only
  // when this is its own reference.
  const latest = others.latest
  const connectedTo = latest?.host?.kind === 'paired' ? latest.host.reference : null

  // What the computer in use listed of its environments, read again while the place shows and kept
  // with the connection it was read under.
  const key = connectionKey(connected, environmentId, connectedTo)
  const readEnvironments = useCallback((): Promise<EnvironmentListResult> => port.environmentList(), [port])
  const listed = useRead(key, connectionIdentity(latest), connected !== false, readEnvironments)
  const environments = listed.value?.environments ?? null
  const error = listed.failure?.message ?? null
  // The count of sessions is a claim about now, so it stands only while the read is young.
  const fresh = useFresh(listed.readAt)

  const [pairing, setPairing] = useState(false)
  // Both Back paths remount the button. Restore focus only if it opened pairing.
  const restorePairFocus = useRef(false)
  const focusPairOnReturn = useCallback((button: HTMLButtonElement | null) => {
    if (button === null || !restorePairFocus.current) return
    restorePairFocus.current = false
    button.focus()
  }, [])

  // The flow has a way back only where a computer is paired to go back to: that way is the platform's
  // Back as well. With none paired the flow is the place, and a Back is the place's own.
  const hasComputers = computers !== null && computers !== 'unavailable' && computers.length > 0
  useBackItem(BACK_LAYER.page, pairing && hasComputers, () => {
    setPairing(false)
  })
  const [open, setOpen] = useState<string | null>(null)
  const [using, setUsing] = useState<string | null>(null)
  const [useFailure, setUseFailure] = useState<string | null>(null)
  // The computer being asked about, and what each forget stands at, by the computer's reference.
  // Forgetting is asked twice: this phone cannot pair with the computer again from here, so the
  // first press only asks. After the second yes the request cannot be taken back.
  const [asking, setAsking] = useState<string | null>(null)
  const [forgets, setForgets] = useState<ReadonlyMap<string, Forget>>(new Map())
  const keep = useRef<HTMLButtonElement>(null)
  const forgetButtons = useRef(new Map<string, HTMLButtonElement>())
  const forgetLines = useRef(new Map<string, HTMLParagraphElement>())
  const restore = useRef<string | null>(null)
  const focusLine = useRef<string | null>(null)
  // The pairing flow's own wrapper, and whether the heading of its next screen is to take the focus
  // because the last computer was forgotten.
  const [flow, setFlow] = useState<HTMLDivElement | null>(null)
  const focusFlow = useRef(false)
  // The computer whose question the cards show: they are drawn, its card is open, the list still names
  // it and its forget is not working. The question and its Back item stand on this alone.
  const asked =
    asking !== null &&
    !pairing &&
    open === asking &&
    forgets.get(asking)?.state !== 'working' &&
    computers !== null &&
    computers !== 'unavailable' &&
    computers.some((each) => each.reference === asking)
  // The platform's Back answers the question as Keep it does: nothing is forgotten, and the focus goes
  // back to the computer's own control.
  useBackItem(BACK_LAYER.page, asked, () => {
    restore.current = asking
    setAsking(null)
  })

  const markForget = (reference: string, next: Forget | null): void => {
    setForgets((held) => {
      const copy = new Map(held)
      if (next === null) copy.delete(reference)
      else copy.set(reference, next)
      return copy
    })
  }

  // With no computer paired, or the records unreadable, the pairing flow is the place. It stays the
  // place until the person leaves it: a computer that pairs while it shows must not take away the
  // screen that says so.
  const empty = computers !== null && (computers === 'unavailable' || computers.length === 0)
  if (empty && !pairing) setPairing(true)

  // Focus follows the question: to the safe answer when it opens, and back to the computer's own
  // control when it closes without an answer.
  useEffect(() => {
    if (asking !== null) {
      keep.current?.focus()
      return
    }
    if (restore.current !== null) {
      forgetButtons.current.get(restore.current)?.focus()
      restore.current = null
    }
  }, [asking])

  // After the second yes the card says that it forgets, and the focus goes to that line; after a
  // failure it goes back to the computer's own Forget control.
  useEffect(() => {
    if (focusLine.current !== null) {
      forgetLines.current.get(focusLine.current)?.focus()
      focusLine.current = null
      return
    }
    if (restore.current !== null) {
      forgetButtons.current.get(restore.current)?.focus()
      restore.current = null
    }
  }, [forgets])

  // After the last computer is forgotten the pairing flow takes the place, and the focus goes to the
  // heading of its screen, which stands a moment after the flow does.
  useEffect(() => {
    if (flow === null || !focusFlow.current) return undefined
    const focusHeading = (): boolean => {
      const heading = flow.querySelector<HTMLElement>('h1')
      if (heading === null) return false
      if (!heading.hasAttribute('tabindex')) heading.tabIndex = -1
      heading.focus()
      focusFlow.current = false
      return true
    }
    if (focusHeading()) return undefined
    const watching = new MutationObserver(() => {
      if (focusHeading()) watching.disconnect()
    })
    watching.observe(flow, { childList: true, subtree: true })
    return () => {
      watching.disconnect()
    }
  }, [flow])

  const chooseHost = async (reference: string): Promise<void> => {
    await port.hostsUse(reference)
  }
  const forgetHost = async (reference: string): Promise<void> => {
    await port.hostsForget(reference)
  }

  if (computers === null) return <p className="m-empty">Reading the computers…</p>

  // The pairing flow is the place when it is open, and when no computer is paired it says what
  // stands in the way. The way back is there once there is a computer to go back to.
  if (computers === 'unavailable' || computers.length === 0 || pairing) {
    return (
      <div className="pl-place" ref={setFlow}>
        {computers !== 'unavailable' && computers.length > 0 ? (
          <button
            type="button"
            className="pl-link"
            data-testid="pairing-back"
            style={{ minBlockSize: target }}
            onClick={() => {
              setPairing(false)
            }}
          >
            Back to computers
          </button>
        ) : null}
        <PairingFlow
          device="phone"
          focusTheField={false}
          chooseHost={chooseHost}
          forgetHost={forgetHost}
          notifications={notifications}
          showBuiltInService={false}
        />
      </div>
    )
  }

  const paired: readonly HostRow[] = computers
  const usingName = paired.find((each) => each.reference === using)?.name ?? null
  // The connection names its environment once it is made, and only that one is the card's own: no
  // other is taken for it by its place in a list that may have come from another computer.
  const own = environments?.find((each) => each.environment_id === environmentId)

  const card = (host: HostRow): ReactNode => {
    // The connection is to this computer: only then are its facts this computer's.
    const live = connectedTo === host.reference
    const contact = live
      ? latest?.contact
      : others.contacts.find((each) => each.reference === host.reference)?.contact
    // A computer the pairing list names in use before the connection is to it, a computer the person
    // has just tapped, and a connection that is still being made all say that this phone is reaching
    // it, and nothing else.
    const reaching =
      using === host.reference || (host.in_use && !live) || stillReaching(live, connected, contact)
    const status = reaching ? null : computerState({ live, connected, contact, row: host, nowMs: now })
    const refusal = status?.kind === 'refused' ? refusalLine(contact, host) : null
    // A computer that answered and whose answer could not be read says one line of its own: the act
    // where the two releases explain it, and none where they do not. It is not lost and not connected.
    const unread =
      contact?.state === 'unread' ? unreadWords(host.name, contact.version_fit ?? null, host.reference, paired) : null
    const environment = live ? own : undefined
    // A count is drawn only for the computer in use: another computer that refuses its list would
    // read as none.
    const sessions = live && fresh ? environment?.live_sessions : undefined
    const line = [
      environment === undefined ? null : systemName(environment.os),
      sessions === undefined ? null : sessionCount(sessions),
      host.in_use ? 'In use' : null
    ]
      .filter((part) => part !== null)
      .join(' · ')
    const same = markNote(host, paired)
    const opened = open === host.reference
    const details = `computer-details-${host.reference}`
    const forget = forgets.get(host.reference)
    const listing = listedRowOf(inAccount, host, paired)
    const listingDay = listing === null ? null : listedDay(listing.listed_at_ms, now)
    // Only the account's entry dims while its remove is out: the card, its name, its state, Use and
    // Forget stay as they are, because the remove leaves the pairing and its sessions alone.
    const entryRemoving =
      listing !== null && inAccount.removals.get(listing.reference) === 'removing' ? 'true' : undefined
    const body = (
      <>
        <span className="pl-tile" aria-hidden="true">
          <ComputerGlyph />
        </span>
        <span className="pl-body">
          <span className="pl-line">
            <span className="pl-title">{host.name}</span>
            {same === null ? null : (
              <span className="pl-mark" data-testid="host-mark-note">
                {same}
              </span>
            )}
            {status === null ? null : <StatusPill status={status} />}
          </span>
          {line === '' ? null : <span className="pl-second">{line}</span>}
          {reaching ? (
            <span className="pl-reaching" data-testid="reaching-host">
              Reaching {host.name}…
            </span>
          ) : null}
          {refusal === null ? null : (
            <span className="pl-second" data-testid="host-refusal-words">
              {refusal}
            </span>
          )}
          {unread === null ? null : (
            <span className="pl-second" data-testid="host-unread-words">
              {unread.detail === null ? unread.title : `${unread.title} ${unread.detail}`}
            </span>
          )}
        </span>
      </>
    )
    return (
      <li
        key={host.reference}
        className="pl-card"
        data-status={status?.kind ?? 'unknown'}
        data-in-use={host.in_use ? 'true' : undefined}
      >
        <div className="pl-card-top">
          {host.in_use ? (
            <div className="pl-card-main" data-testid="host-in-use">
              {body}
            </div>
          ) : (
            <button
              type="button"
              className="pl-card-main pl-card-press"
              data-testid="use-host"
              style={{ minBlockSize: target }}
              aria-disabled={using !== null}
              onClick={() => {
                // A second tap waits for the first to end.
                if (using !== null) return
                setUsing(host.reference)
                setUseFailure(null)
                chooseHost(host.reference)
                  .catch((failure: unknown) => {
                    setUseFailure(failureMessage(failure))
                  })
                  .finally(() => {
                    setUsing(null)
                  })
              }}
            >
              {body}
              {reaching ? null : <span className="visually-hidden">Use this computer</span>}
            </button>
          )}
          <button
            type="button"
            className="pl-more"
            data-testid="computer-details-toggle"
            style={{ minBlockSize: target, minInlineSize: target }}
            aria-expanded={opened}
            aria-controls={details}
            aria-label={`Details of ${host.name}`}
            onClick={() => {
              setOpen(opened ? null : host.reference)
              setAsking(null)
            }}
          >
            <svg viewBox="0 0 24 24" width="20" height="20" aria-hidden="true" focusable="false">
              <path
                d={opened ? 'm6 15 6-6 6 6' : 'm6 9 6 6 6-6'}
                fill="none"
                stroke="currentColor"
                strokeWidth="1.8"
                strokeLinecap="round"
                strokeLinejoin="round"
              />
            </svg>
          </button>
        </div>
        {forget?.state === 'working' ? (
          <p
            className="pl-fact"
            role="status"
            tabIndex={-1}
            data-testid="forgetting-host"
            ref={(line) => {
              if (line === null) forgetLines.current.delete(host.reference)
              else forgetLines.current.set(host.reference, line)
            }}
          >
            Forgetting {host.name}. This cannot be taken back.
          </p>
        ) : null}
        {forget?.state === 'failed' ? (
          <p role="alert" className="pl-fact danger-text" data-testid="forget-host-failure">
            {host.name} was not forgotten. {forget.message}
          </p>
        ) : null}
        {opened ? (
          <div className="pl-details" id={details} data-testid="computer-details">
            {environment === undefined ? null : (
              <p className="pl-fact" data-testid="host-label">
                {environment.label}
              </p>
            )}
            <dl className="pl-facts">
              <div className="pl-facts-row">
                <dt>Role</dt>
                <dd>{accessWords(host)}</dd>
              </div>
              <div className="pl-facts-row" data-testid="host-mark">
                <dt>Fingerprint</dt>
                <dd>
                  <HostMark mark={host.mark} />
                </dd>
              </div>
              {environment === undefined ? null : (
                <div className="pl-facts-row" data-testid="host-system">
                  <dt>System</dt>
                  <dd>
                    {systemName(environment.os)} · {accountName(environment)}
                  </dd>
                </div>
              )}
              {listingDay === null ? null : (
                <div className="pl-facts-row" data-testid="host-listed" data-removing={entryRemoving}>
                  <dt>{LISTED_IN_ACCOUNT}</dt>
                  <dd>{listingDay}</dd>
                </div>
              )}
            </dl>
            {listing === null ? null : (
              <div className="pl-listed-remove" data-testid="host-listed-remove" data-removing={entryRemoving}>
                <RemoveListed
                  computer={listing}
                  listed={inAccount}
                  device="phone"
                  target={target}
                  onGone={() => {
                    if (document.activeElement === document.body) place.current?.focus()
                  }}
                />
              </div>
            )}
            {host.refusal === undefined ? null : (
              <p className="pl-fact" data-testid="host-refusal">
                {host.refusal}
              </p>
            )}
            {forget?.state === 'working' ? null : asked && asking === host.reference ? (
              <div
                className="pl-ask"
                role="group"
                aria-label={`Forget ${host.name}`}
                data-testid="forget-host-ask"
              >
                <p className="pl-fact">
                  Forget {host.name}? This phone will no longer show or reach it. The computer still lets
                  this phone in until you remove the phone there.
                  {host.owner ? ' This phone also stops confirming its requests.' : ''}
                </p>
                <div className="pl-ask-buttons">
                  <Button
                    ref={keep}
                    data-testid="keep-host"
                    style={{ minBlockSize: target }}
                    onClick={() => {
                      restore.current = host.reference
                      setAsking(null)
                    }}
                  >
                    Keep it
                  </Button>
                  <Button
                    tone="danger"
                    data-testid="forget-host-confirm"
                    style={{ minBlockSize: target }}
                    disabled={using !== null}
                    onClick={() => {
                      // From here nothing takes the request back, so the question goes with its
                      // buttons and the card says that it forgets. Each forget and each failure
                      // stands by its own computer, so another card's question is not held up. This
                      // is the last computer when every other one is already being forgotten.
                      const last = paired.every(
                        (each) => each.reference === host.reference || forgets.get(each.reference)?.state === 'working'
                      )
                      setAsking(null)
                      markForget(host.reference, { state: 'working' })
                      focusLine.current = host.reference
                      if (last) focusFlow.current = true
                      forgetHost(host.reference)
                        .then(() => {
                          markForget(host.reference, null)
                          setOpen((current) => (current === host.reference ? null : current))
                          say(`${host.name} is forgotten. This phone no longer lists it.`)
                          // The card the person was on is gone: the place is where they are.
                          if (!last && document.activeElement === document.body) place.current?.focus()
                        })
                        .catch((failure: unknown) => {
                          focusFlow.current = false
                          restore.current = host.reference
                          markForget(host.reference, { state: 'failed', message: failureMessage(failure) })
                        })
                    }}
                  >
                    Forget this computer
                  </Button>
                </div>
              </div>
            ) : (
              <>
                <Button
                  ref={(button) => {
                    if (button === null) forgetButtons.current.delete(host.reference)
                    else forgetButtons.current.set(host.reference, button)
                  }}
                  tone="quiet"
                  data-testid="forget-host"
                  aria-label={`Forget ${host.name}`}
                  style={{ minBlockSize: target }}
                  disabled={using !== null}
                  onClick={() => {
                    markForget(host.reference, null)
                    setAsking(host.reference)
                  }}
                >
                  Forget this computer
                </Button>
                {using === null ? null : (
                  <p className="pl-fact" data-testid="forget-unavailable">
                    Forget is not available while {usingName ?? 'a computer'} is being reached.
                  </p>
                )}
              </>
            )}
          </div>
        ) : null}
      </li>
    )
  }

  return (
    <div className="pl-place" ref={place} tabIndex={-1}>
      {error ? <Banner tone="warning" title="Could not load your computers." detail={error} /> : null}
      {/* Said once, only after a read that could not tell which computer is in use. No card is marked
          as in use meanwhile, and each keeps its control: a press writes the choice. */}
      {choice === 'unread' ? (
        <p className="pl-fact" role="status" data-testid="choice-unread">
          {choiceUnreadWords('phone')}
        </p>
      ) : null}
      <ul className="pl-cards" data-testid="computer-cards">
        {paired.map(card)}
      </ul>
      <ListedSection
        listed={inAccount}
        target={target}
        onGone={() => {
          if (document.activeElement === document.body) place.current?.focus()
        }}
      />
      {useFailure === null ? null : (
        <p role="alert" className="pl-fact" data-testid="use-host-failure">
          {useFailure}
        </p>
      )}
      <div className="pl-pair">
        <Button
          ref={focusPairOnReturn}
          tone="primary"
          data-testid="pair-another"
          style={{ minBlockSize: target }}
          onClick={() => {
            restorePairFocus.current = true
            setPairing(true)
          }}
        >
          Pair another computer
        </Button>
      </div>
    </div>
  )
}
