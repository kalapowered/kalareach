/**
 * The computers place: one card for each computer this phone is paired with.
 *
 * A card says the computer's name, its system, its sessions and how it stands, in plain words. A tap
 * makes it the computer in use. What else is known of it, and the way to forget it, stands one tap
 * away behind the card's details, and forgetting is asked once before anything is removed. The way
 * to pair another computer opens the pairing flow as it is.
 */

import { useEffect, useRef, useState, type ReactNode } from 'react'

import type { EnvironmentListResult } from '@kalareach/protocol'

import { useApp } from '../../app/state'
import { failureMessage, watch, type HostRow, type Watch } from '../../host/port'
import { Banner, Button } from '../../components/ui'
import { HostMark } from '../../components/HostMark'
import { PairingFlow } from '../../pairing/PairingFlow'
import { accountName } from '../../views/account-name'
import { ask } from '../model/call'
import { useOtherHosts } from '../model/hosts-inbox'
import { useNotifications } from '../model/push'
import { minimumTarget, type Surface } from '../platform'
import { useNow, usePairedComputers } from './data'
import { accessWords, computerState, sessionCount, systemName } from './model'
import { ComputerGlyph, StatusPill } from './parts'

type Environment = EnvironmentListResult['environments'][number]

/**
 * The connection a list was read under, as one value: whether a host is reached, and which one.
 * Two hosts are two values, so what one listed is never taken for the other's.
 */
function connectionKey(connected: boolean | null | undefined, environmentId: string | null | undefined): string {
  return connected === true ? `host:${environmentId ?? ''}` : String(connected)
}

/** What the computer in use listed of its environments, and the connection it was read under. */
interface Held {
  readonly at: string
  readonly environments: readonly Environment[]
}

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
  const computers = usePairedComputers()
  const notifications = useNotifications()
  const others = useOtherHosts()
  const now = useNow()
  const target = minimumTarget(surface)
  const place = useRef<HTMLDivElement | null>(null)

  // What was read is kept with the connection it was read under, and shown only while that is the
  // connection there is: a list one host gave is never shown as another's.
  const [held, setHeld] = useState<Held | null>(null)
  const key = connectionKey(connected, environmentId)
  const environments = held !== null && held.at === key ? held.environments : null
  const [problem, setProblem] = useState<{ readonly at: string; readonly message: string } | null>(null)
  const error = problem !== null && problem.at === key ? problem.message : null

  const [pairing, setPairing] = useState(false)
  const [open, setOpen] = useState<string | null>(null)
  const [using, setUsing] = useState<string | null>(null)
  const [useFailure, setUseFailure] = useState<string | null>(null)
  // The computer being asked about, and the one being forgotten. Forgetting is asked twice: this
  // phone cannot pair with the computer again from here, so the first press only asks.
  const [asking, setAsking] = useState<string | null>(null)
  const [forgetting, setForgetting] = useState<string | null>(null)
  const [forgetFailure, setForgetFailure] = useState<string | null>(null)
  const keep = useRef<HTMLButtonElement>(null)
  const forgetButtons = useRef(new Map<string, HTMLButtonElement>())
  const restore = useRef<string | null>(null)

  // Read as the session list is: only the newest read shows, and nothing once the list has gone.
  useEffect(() => {
    if (connected === false) return undefined
    const reads: Watch = watch([], () => {
      const current = reads.read()
      if (current === null) return
      ask(() => port.environmentList())
        .then((answer: EnvironmentListResult) => {
          if (!current()) return
          setHeld({ at: key, environments: answer.environments })
          setProblem(null)
        })
        .catch((failure: unknown) => {
          if (!current()) return
          setProblem({ at: key, message: failureMessage(failure) })
        })
    })
    return reads.stop
  }, [port, connected, key])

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
      <div className="pl-place">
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
        />
      </div>
    )
  }

  const own =
    environments === null
      ? undefined
      : (environments.find((each) => each.environment_id === environmentId) ??
        (environments.length === 1 ? environments[0] : undefined))

  const card = (host: HostRow): ReactNode => {
    const contact = host.in_use
      ? others.latest?.contact
      : others.contacts.find((each) => each.reference === host.reference)?.contact
    const status = computerState({
      inUse: host.in_use,
      connected,
      inContact: host.in_contact,
      contact,
      nowMs: now
    })
    const environment = host.in_use ? own : undefined
    const sessions = host.in_use
      ? environment?.live_sessions
      : others.hosts?.find((each) => each.reference === host.reference)?.sessions.length
    const line = [
      environment === undefined ? null : systemName(environment.os),
      sessions === undefined ? null : sessionCount(sessions),
      host.in_use ? 'In use' : null
    ]
      .filter((part) => part !== null)
      .join(' · ')
    const opened = open === host.reference
    const details = `computer-details-${host.reference}`
    const body = (
      <>
        <span className="pl-tile" aria-hidden="true">
          <ComputerGlyph />
        </span>
        <span className="pl-body">
          <span className="pl-line">
            <span className="pl-title">{host.name}</span>
            {status === null ? null : <StatusPill status={status} />}
          </span>
          {line === '' ? null : <span className="pl-second">{line}</span>}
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
              <span className="visually-hidden">
                {using === host.reference ? 'Reaching the host' : 'Use this computer'}
              </span>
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
        {opened ? (
          <div className="pl-details" id={details} data-testid="computer-details">
            {environment === undefined ? null : (
              <p className="pl-fact" data-testid="host-label">
                {environment.label}
              </p>
            )}
            <p className="pl-fact">{accessWords(host)}</p>
            <p className="pl-fact" data-testid="host-mark">
              Mark <HostMark mark={host.mark} />
            </p>
            {environment === undefined ? null : (
              <p className="pl-fact" data-testid="host-system">
                {environment.os} · {environment.arch} · {accountName(environment)}
              </p>
            )}
            {host.refusal === undefined ? null : (
              <p className="pl-fact" data-testid="host-refusal">
                {host.refusal}
              </p>
            )}
            {asking === host.reference ? (
              <div
                className="pl-ask"
                role="group"
                aria-label={`Forget ${host.name}`}
                data-testid="forget-host-ask"
              >
                <p className="pl-fact">
                  Forget {host.name}? This phone stops listing it and stops reaching it. The host keeps
                  any access it still gives this phone until you remove the phone there.
                  {host.owner ? ' This phone also stops confirming requests from it.' : ''}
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
                    aria-disabled={forgetting !== null}
                    onClick={() => {
                      // Not disabled while it works: a button that is disabled loses the focus
                      // the person's keyboard or screen reader is on, and keeps it nowhere after a
                      // refusal.
                      if (forgetting !== null) return
                      setForgetting(host.reference)
                      setForgetFailure(null)
                      forgetHost(host.reference)
                        .then(() => {
                          setAsking(null)
                          setOpen(null)
                          say(`${host.name} is forgotten. This phone no longer lists it.`)
                          // The card the person was on is gone: the place is where they are.
                          place.current?.focus()
                        })
                        .catch((failure: unknown) => {
                          setForgetFailure(failureMessage(failure))
                        })
                        .finally(() => {
                          setForgetting(null)
                        })
                    }}
                  >
                    {forgetting === host.reference ? 'Forgetting' : 'Forget'}
                  </Button>
                </div>
              </div>
            ) : (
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
                  setForgetFailure(null)
                  setAsking(host.reference)
                }}
              >
                Forget
              </Button>
            )}
            {forgetFailure === null || asking !== host.reference ? null : (
              <p role="alert" className="pl-fact danger-text" data-testid="forget-host-failure">
                {forgetFailure}
              </p>
            )}
          </div>
        ) : null}
      </li>
    )
  }

  return (
    <div className="pl-place" ref={place} tabIndex={-1}>
      {error ? <Banner tone="warning" title="The computers could not be read" detail={error} /> : null}
      <ul className="pl-cards" data-testid="computer-cards">
        {computers.map(card)}
      </ul>
      {useFailure === null ? null : (
        <p role="alert" className="pl-fact" data-testid="use-host-failure">
          {useFailure}
        </p>
      )}
      <div className="pl-pair">
        <Button
          tone="primary"
          data-testid="pair-another"
          style={{ minBlockSize: target }}
          onClick={() => {
            setPairing(true)
          }}
        >
          Pair another computer
        </Button>
      </div>
    </div>
  )
}
