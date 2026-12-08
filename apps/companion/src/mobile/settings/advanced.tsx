/**
 * Advanced: the settings a person seldom needs. A closed row in the settings sheet opens a list of
 * rows of one line each, and each row opens its own page. The pages draw what the model already
 * knows and say nothing about what an account or a service is for.
 */

import { useEffect, useId, useState, type ReactNode } from 'react'

// The text the installers carry as companion-third-party-notices.txt; it is read only when a person
// opens the page.
import noticeUrl from '../../../../../docs/releases/companion-third-party-notices.txt?url'

import { useHeldConnection } from '../../app/rights'
import { useSavedCommands } from '../../app/launch-commands'
import { useApp } from '../../app/state'
import { Button, Switch } from '../../components/ui'
import { ServiceAddress } from '../../components/ServiceAddress'
import { failureMessage, follow, type SettingsView } from '../../host/port'
import { PHONE_WORDS } from '../../model/launch-commands'
import { NOTICES_READING, NOTICES_TITLE, PHONE_NOTICES_FAILED } from '../../model/notices'
import { minimumTarget, type Surface } from '../platform'
import { ControlRow, Group, PressRow } from './rows'

/** The pages the rows of Advanced open. */
export type AdvancedPage = 'sync' | 'pairing' | 'settings-sync' | 'commands' | 'licences'

/** Each page's name, which is its row's title and its sheet's title. */
export const PAGE_TITLES: Readonly<Record<AdvancedPage, string>> = {
  sync: 'Sync service',
  pairing: 'Pairing service',
  'settings-sync': 'Settings sync',
  commands: 'Saved commands',
  licences: 'Licences'
}

const PAGES: readonly AdvancedPage[] = ['sync', 'pairing', 'settings-sync', 'commands', 'licences']

/** The row that opens Advanced, and under it, once open, the rows that open the pages. */
export function AdvancedGroup({
  surface,
  open,
  onToggle,
  onOpenPage
}: {
  readonly surface: Surface
  readonly open: boolean
  readonly onToggle: () => void
  readonly onOpenPage: (page: AdvancedPage) => void
}): ReactNode {
  return (
    <Group>
      <PressRow
        surface={surface}
        title="Advanced"
        expanded={open}
        testId="settings-advanced"
        onPress={onToggle}
      />
      {open
        ? PAGES.map((page) => (
            <PressRow
              key={page}
              surface={surface}
              title={PAGE_TITLES[page]}
              testId={`settings-advanced-${page}`}
              onPress={() => {
                onOpenPage(page)
              }}
            />
          ))
        : null}
    </Group>
  )
}

/** What one of the pages draws. */
export function AdvancedPageBody({
  page,
  surface
}: {
  readonly page: AdvancedPage
  readonly surface: Surface
}): ReactNode {
  switch (page) {
    case 'sync':
      return <SyncServicePage surface={surface} />
    case 'pairing':
      return <PairingServicePage surface={surface} />
    case 'settings-sync':
      return <SettingsSyncPage surface={surface} />
    case 'commands':
      return <SavedCommandsPage surface={surface} />
    case 'licences':
      return <LicencesPage />
  }
}

/** An address a service answers at, with the form that changes it. */
function ServicePage({
  surface,
  label,
  testId,
  read,
  write
}: {
  readonly surface: Surface
  readonly label: string
  readonly testId: string
  readonly read: () => Promise<{ readonly origin: string; readonly host: string }>
  readonly write: (origin: string) => Promise<{ readonly origin: string; readonly host: string }>
}): ReactNode {
  const inputId = useId()
  const [current, setCurrent] = useState<{ readonly origin: string; readonly host: string } | null>(null)
  const [draft, setDraft] = useState('')
  const [changing, setChanging] = useState(false)
  const [busy, setBusy] = useState(false)
  const [problem, setProblem] = useState<string | null>(null)

  useEffect(() => {
    let here = true
    read().then(
      (value) => {
        if (!here) return
        setCurrent(value)
        setDraft(value.origin)
      },
      (failure: unknown) => {
        if (here) setProblem(failureMessage(failure))
      }
    )
    return () => {
      here = false
    }
    // The page reads once, when it opens.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [])

  return (
    <div className="ms-page" data-testid={testId}>
      <Group>
        <ControlRow surface={surface} title={label}>
          {current === null ? null : (
            <span className="ms-row-value">
              <ServiceAddress host={current.host} testId={`${testId}-address`} />
            </span>
          )}
        </ControlRow>
        {current === null ? null : (
          <PressRow
            surface={surface}
            title="Change"
            expanded={changing}
            testId={`${testId}-change`}
            onPress={() => {
              setDraft(current.origin)
              setChanging((now) => !now)
            }}
          />
        )}
        {changing ? (
          <form
            className="ms-form"
            onSubmit={(event) => {
              event.preventDefault()
              setBusy(true)
              write(draft)
                .then((next) => {
                  setCurrent(next)
                  setProblem(null)
                  setChanging(false)
                })
                .catch((failure: unknown) => {
                  setProblem(failureMessage(failure))
                })
                .finally(() => {
                  setBusy(false)
                })
            }}
          >
            <label htmlFor={inputId}>{label}</label>
            <input
              id={inputId}
              data-testid={`${testId}-input`}
              value={draft}
              placeholder="https://reach.kala.to"
              inputMode="url"
              autoCapitalize="off"
              autoCorrect="off"
              spellCheck={false}
              style={{ minBlockSize: minimumTarget(surface) }}
              onChange={(event) => {
                setDraft(event.target.value)
              }}
            />
            <Button
              type="submit"
              tone="primary"
              disabled={busy}
              data-testid={`${testId}-save`}
              style={{ minBlockSize: minimumTarget(surface) }}
            >
              Use this service
            </Button>
          </form>
        ) : null}
      </Group>
      {problem === null ? null : (
        <p className="ms-note" role="status" data-testid={`${testId}-problem`}>
          {problem}
        </p>
      )}
    </div>
  )
}

function SyncServicePage({ surface }: { readonly surface: Surface }): ReactNode {
  const { port } = useApp()
  return (
    <ServicePage
      surface={surface}
      label="Sync service"
      testId="sync-service"
      read={() => port.syncServiceView()}
      write={(origin) => port.syncServiceSet(origin)}
    />
  )
}

function PairingServicePage({ surface }: { readonly surface: Surface }): ReactNode {
  const { port } = useApp()
  return (
    <ServicePage
      surface={surface}
      label="Pairing service"
      testId="pairing-service"
      read={() => port.pairingView().then((view) => view.origin)}
      write={(origin) => port.pairingSetOrigin(origin)}
    />
  )
}

/** The colour mode and the drafts, and whether each follows the person to their other devices. */
function SettingsSyncPage({ surface }: { readonly surface: Surface }): ReactNode {
  const { port } = useApp()
  const [view, setView] = useState<SettingsView | null>(null)
  const [problem, setProblem] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)

  useEffect(
    () =>
      follow(
        (listener) => port.onSettings(listener),
        () => port.settingsView(),
        (next) => {
          setView(next)
          setProblem(null)
        },
        (failure) => {
          setProblem(failureMessage(failure))
        }
      ),
    [port]
  )

  const step = (action: () => Promise<unknown>): void => {
    setBusy(true)
    action()
      .then(() => {
        setProblem(null)
      })
      .catch((failure: unknown) => {
        setProblem(failureMessage(failure))
      })
      .finally(() => {
        setBusy(false)
      })
  }

  const sync = view?.sync ?? null
  const failed = sync?.problem ?? sync?.drafts.problem ?? problem
  return (
    <div className="ms-page" data-testid="settings-sync-page">
      {sync === null ? null : (
        <Group>
          <ControlRow surface={surface} title="Colour mode" testId="settings-sync-colour">
            {sync.state === 'off' ? (
              <Switch
                checked={false}
                label="Colour mode"
                disabled={busy || sync.service === null}
                onChange={() => {
                  step(() => port.settingsSyncTurnOn())
                }}
              />
            ) : (
              <span className="ms-row-value">{sync.state === 'on' ? 'On' : 'Starting'}</span>
            )}
          </ControlRow>
          {/* Drafts are kept in settings sync's collection, so the host takes the switch only once sync is on. */}
          {sync.state === 'on' ? (
            <ControlRow surface={surface} title="Drafts" testId="drafts-sync">
              <Switch
                checked={sync.drafts.enabled}
                label="Drafts"
                disabled={busy}
                onChange={(next) => {
                  step(() => port.settingsDraftsSet(next))
                }}
              />
            </ControlRow>
          ) : null}
        </Group>
      )}
      {failed === null ? null : (
        <p className="ms-note" role="status" data-testid="settings-sync-problem">
          {failed}
        </p>
      )}
    </div>
  )
}

/** The commands saved on the computer, read only, with the one warning about a secret. */
function SavedCommandsPage({ surface }: { readonly surface: Surface }): ReactNode {
  const { port } = useApp()
  const { rights } = useHeldConnection()
  const mayRead = rights?.includes('host.manage') === true
  const { saved } = useSavedCommands(port, mayRead)
  const refused = saved.state === 'refused' || (rights !== null && !mayRead)
  return (
    <div className="ms-page" data-testid="saved-commands">
      <p className="ms-note">{PHONE_WORDS.secret}</p>
      {saved.state === 'not_served' ? <p className="ms-note">{PHONE_WORDS.notServed}</p> : null}
      {refused ? <p className="ms-note">{PHONE_WORDS.refused}</p> : null}
      {saved.state === 'failed' ? <p className="ms-note">{PHONE_WORDS.unread}</p> : null}
      {saved.state === 'served' && !refused ? (
        saved.list.commands.length === 0 ? (
          <p className="ms-note" data-testid="launch-commands-none">
            {PHONE_WORDS.none}
          </p>
        ) : (
          <Group>
            <ul className="ms-list" data-testid="launch-commands-list">
              {saved.list.commands.map((command) => (
                <li
                  key={command.label}
                  className="ms-command"
                  data-label={command.label}
                  style={{ minBlockSize: minimumTarget(surface) }}
                >
                  <span className="ms-row-title">{command.label}</span>
                  <code>{[command.program, ...command.arguments].map((word) => `"${word}"`).join(' ')}</code>
                </li>
              ))}
            </ul>
          </Group>
        )
      ) : null}
    </div>
  )
}

/** The licence texts of the software the application is built from. */
function LicencesPage(): ReactNode {
  const [reading, setReading] = useState<
    | { readonly state: 'reading' }
    | { readonly state: 'read'; readonly text: string }
    | { readonly state: 'failed' }
  >({ state: 'reading' })

  useEffect(() => {
    let here = true
    fetch(noticeUrl)
      .then((response) => {
        if (!response.ok) throw new Error(`the notices answered ${String(response.status)}`)
        return response.text()
      })
      .then((text) => {
        if (here) setReading({ state: 'read', text })
      })
      .catch(() => {
        if (here) setReading({ state: 'failed' })
      })
    return () => {
      here = false
    }
  }, [])

  return (
    <div className="ms-page" data-testid="licences">
      {reading.state === 'reading' ? (
        <p className="ms-note" role="status">
          {NOTICES_READING}
        </p>
      ) : null}
      {reading.state === 'failed' ? (
        <p className="ms-note" role="status">
          {PHONE_NOTICES_FAILED}
        </p>
      ) : null}
      {reading.state === 'read' ? (
        <pre className="account-notices" role="region" aria-label={NOTICES_TITLE} tabIndex={0}>
          {reading.text}
        </pre>
      ) : null}
    </div>
  )
}
