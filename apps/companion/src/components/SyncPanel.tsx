/**
 * The sync service and recovery, as sections of the account panel.
 *
 * The sync service is a setting of its own: the managed service until the person picks another,
 * which is how a self-hosted one is chosen. It is shown with a way to change it, as the pairing
 * service is. Recovery keeps an encrypted bundle on it, with the account's sign-in beside this
 * device's signature, and hands the person a kit. This panel asks the backend to do each step and
 * is told where recovery stands and what stops the next one; the seed, the locator and the token
 * never reach it, and the kit is written by the backend to a file the person chose.
 *
 * Covering the host on this computer is a step of its own under recovery: the host's backups open
 * only with the kit the host was set up under, so the card sets the host up under this
 * recovery when it can, says plainly when it cannot, and offers a replacement (a new archive under
 * this recovery) only as a second, confirmed choice.
 *
 * Recovery is offered on a desktop. A phone shows the setting and no more: its save dialog cannot
 * write a file the person chooses.
 *
 * Each card has one status line, a polite live region the panel moves focus to when a step ends,
 * because the control the person pressed is disabled while the step runs and may be gone when it
 * ends. A step ends when its own card's state has been read again, so the line a person lands on
 * says where things now stand, and a card does not wait for the other card's read. Focus is moved
 * only when it is on nothing or already in the card that ran the step: a person who went on to use
 * something else keeps it. A service the backend refused as unusable has focus put in the field
 * to correct, marked invalid and described by the line; any other failure is said in the line
 * alone, because the field holds nothing to mend. The line says how the step ended, in the
 * backend's words when it refused. A read that fails is said in place of the card's state, with a
 * way to ask again, and never as an empty card. Nothing here moves of its own; the cards sit in
 * the account panel's frame.
 */

import { useCallback, useEffect, useId, useRef, useState, type ReactElement, type ReactNode } from 'react'

import {
  failureCode,
  failureMessage,
  type HostCoverView,
  type HostPort,
  type RecoveryArchive,
  type RecoveryView,
  type SettingsChoice,
  type SettingsView,
  type SyncServiceView
} from '../host/port'
import { minimumTarget, type Surface } from '../mobile/platform'
import type { AccountView } from '../model/account'
import {
  EXPORT_HELP,
  HOST_COVER_HELP,
  HOST_REPLACE_WARNING,
  KIT_FILE_NAME,
  QR_FILE_NAME,
  QR_HELP,
  RECOVERY_HELP,
  RESTORE_BUTTON,
  RESTORE_HELP,
  RESTORE_SOURCES,
  RESTORE_TITLE,
  RESTORE_WAY_SUMMARY,
  SAVE_SETTINGS_AGAIN,
  SETTLE_HELP,
  SYNC_SERVICE_HELP,
  describeArchive,
  describeBlocker,
  describeExportSaved,
  describeHostCover,
  describeListStanding,
  describeRecovery,
  describeRestoreCommand,
  describeRestored,
  describeSettingsLine,
  describeStanding,
  describeStaysAt,
  exportFileName,
  offersReplacement
} from '../model/recovery'
import {
  DEVICES_START_OWN,
  DRAFTS_SYNC_HELP,
  SETTINGS_SYNC_HELP,
  describeKeptHere,
  describeSettingsSync,
  describeWaiting
} from '../model/settings'
import { WithMark } from './HostMark'
import { sayingAddresses, ServiceAddress } from './ServiceAddress'
import { SettingsChoiceForm } from './SettingsChoice'
import { SettingsDevices } from './SettingsDevices'
import { Button, Card, Switch } from './ui'
import { Wording } from './Wording'

/** Which card a step belongs to, so the status it ends with is said in that card. */
type Place = 'service' | 'settings' | 'devices' | 'recovery' | 'restore'

/** What the last step said. */
interface Said {
  readonly place: Place
  /** Words, or a sentence with an address in it, which a screen reader is told as words. */
  readonly text: string | ReactElement
  /** Whether the backend refused what the person typed as unusable, so that the field is the one thing to mend. */
  readonly invalid: boolean
}

/** Where a step that has ended leaves focus. */
interface Finished {
  readonly place: Place
  readonly invalid: boolean
}

/**
 * What the list of offline copies says of one archive: its line, a note under an offered archive
 * that no host's checkpoint covers yet (unless the list says it once above the archives), and,
 * when a host's report keeps the archive back, the way that exists beneath it, folded under a
 * summary: the way is a second path that most people never take, and at a large text size it is
 * longer than the line it follows. A host's mark stays in groups on the line. The summary is as
 * high as the row's own button, which is the least that a control of the list may be. The note is
 * a warning and is as large as the card's other warning.
 */
function ArchiveWords({
  archive,
  target,
  saidAbove
}: {
  readonly archive: RecoveryArchive
  readonly target: number
  /** True when the list says the note once, above the archives. */
  readonly saidAbove: boolean
}): ReactElement {
  const way = describeRestoreCommand(archive)
  const standing = saidAbove ? null : describeStanding(archive)
  return (
    <>
      <p className="account-lead">
        <WithMark text={describeArchive(archive)} mark={archive.host?.mark ?? null} />
      </p>
      {standing === null ? null : (
        <p className="account-note" data-testid={`recovery-standing-${archive.archive_id}`}>
          {standing}
        </p>
      )}
      {way === null ? null : (
        <details className="archive-way-fold">
          <summary style={{ minBlockSize: target }}>{RESTORE_WAY_SUMMARY}</summary>
          <p className="small muted archive-way" data-testid={`recovery-way-${archive.archive_id}`}>
            {way}
          </p>
        </details>
      )}
    </>
  )
}

/** The sync service setting and, on a desktop, recovery. */
export function SyncPanel({
  port,
  account,
  surface,
  closing = false
}: {
  readonly port: HostPort
  readonly account: AccountView | null
  readonly surface: Surface
  /**
   * Whether a deletion of the account has just closed it. What the device cleared when it closed
   * (the recovery record) is read again when this changes, since the signed-out view comes before
   * the clearing is done.
   */
  readonly closing?: boolean
}): ReactNode {
  const desktop = surface === 'desktop'
  const target = minimumTarget(surface)
  const inputId = useId()
  const restoreTitleId = useId()
  const serviceStatusId = useId()
  const draftsHelpId = useId()
  const [service, setService] = useState<SyncServiceView | null>(null)
  const [serviceProblem, setServiceProblem] = useState<string | null>(null)
  const [settings, setSettings] = useState<SettingsView | null>(null)
  const [settingsProblem, setSettingsProblem] = useState<string | null>(null)
  const [choice, setChoice] = useState<SettingsChoice | null>(null)
  const [recovery, setRecovery] = useState<RecoveryView | null>(null)
  const [recoveryProblem, setRecoveryProblem] = useState<string | null>(null)
  const [hostCover, setHostCover] = useState<HostCoverView | null>(null)
  const [confirmingReplace, setConfirmingReplace] = useState(false)
  const [copies, setCopies] = useState<readonly RecoveryArchive[] | null>(null)
  // Whether the settings are restored from an exported bundle file and not from the account.
  const [restoreFromFile, setRestoreFromFile] = useState(false)
  const [changing, setChanging] = useState(false)
  const [draft, setDraft] = useState('')
  const [said, setSaid] = useState<Said | null>(null)
  const [busy, setBusy] = useState(false)
  const serviceStatus = useRef<HTMLDivElement | null>(null)
  const settingsStatus = useRef<HTMLDivElement | null>(null)
  const devicesStatus = useRef<HTMLDivElement | null>(null)
  const recoveryStatus = useRef<HTMLDivElement | null>(null)
  const restoreStatus = useRef<HTMLDivElement | null>(null)
  const serviceInput = useRef<HTMLInputElement | null>(null)
  const finished = useRef<Finished | null>(null)
  // How many settings the backend has told this card of, so that a read that was asked for before
  // one of them and answers after it does not put older settings over it.
  const settingsHeard = useRef(0)
  // Settles once the listener for settings is live (or could not be had), which the first read of
  // the settings waits for, so that no change falls between the two.
  const listening = useRef<Promise<void>>(Promise.resolve())
  // A sign-in that changes what the account may do changes what stops recovery, so it is read again.
  const standing = account?.state === 'signed_in' ? account.generation : (account?.state ?? null)

  // Where the card last read recovery to stand, so that a read the person did not ask for can tell
  // whether it changed.
  const recoveryStood = useRef<RecoveryView['state'] | null>(null)

  /**
   * Reads recovery again, and shows what it answers or why it could not. A read the person did not
   * ask for that finds recovery standing somewhere else takes away the line of a step that failed:
   * it was true of where recovery stood, and may not be of where it stands now.
   */
  const readRecovery = useCallback(
    (asked = true): Promise<void> =>
      desktop
        ? port
            .recoveryView()
            .then((view) => {
              const moved = recoveryStood.current !== view.state
              recoveryStood.current = view.state
              setRecovery(view)
              setRecoveryProblem(null)
              if (!asked && moved) setSaid((was) => (was?.place === 'recovery' ? null : was))
            })
            .catch((error: unknown) => {
              recoveryStood.current = null
              setRecovery(null)
              setRecoveryProblem(failureMessage(error))
            })
        : Promise.resolve(),
    [port, desktop]
  )

  /**
   * Reads both cards again. Each promise is settled once its card's read has answered or failed;
   * recovery's read waits for any other companion's step to end, so a card never waits on the other.
   */
  const refresh = useCallback((): Readonly<Record<Place, Promise<void>>> => {
    const service = port
      .syncServiceView()
      .then((view) => {
        setService(view)
        setServiceProblem(null)
      })
      .catch((error: unknown) => {
        // What was shown before may no longer be true, so it is not shown beside the problem.
        setService(null)
        setServiceProblem(failureMessage(error))
      })
    const settings = listening.current.then(() => {
      const asked = settingsHeard.current
      return port
        .settingsView()
        .then((view) => {
          if (settingsHeard.current !== asked) return
          setSettings(view)
          setSettingsProblem(null)
        })
        .catch((error: unknown) => {
          if (settingsHeard.current !== asked) return
          setSettings(null)
          setSettingsProblem(failureMessage(error))
        })
    })
    const recovery = readRecovery()
    // The devices card is read with the settings: its state is in the same view.
    return { service, settings, devices: settings, recovery, restore: recovery }
  }, [port, readRecovery])

  // A step that saves the settings ended by itself, or the settings changed: where recovery stands
  // may be different, and the person did nothing to ask. Recovery is read again.
  useEffect(() => {
    if (!desktop) return undefined
    let stop: (() => void) | null = null
    let ended = false
    port
      .onRecovery(() => {
        void readRecovery(false)
      })
      .then(
        (unlisten) => {
          if (ended) unlisten()
          else stop = unlisten
        },
        () => undefined
      )
    return () => {
      ended = true
      stop?.()
    }
  }, [port, desktop, readRecovery])

  // Another device's change, a step that ended by itself and content waiting for a choice arrive
  // here as they happen. It is registered before the first read is made.
  useEffect(() => {
    let stop: (() => void) | null = null
    let ended = false
    listening.current = port
      .onSettings((view) => {
        settingsHeard.current += 1
        setSettings(view)
        setSettingsProblem(null)
      })
      .then(
        (unlisten) => {
          if (ended) unlisten()
          else stop = unlisten
        },
        () => undefined
      )
    return () => {
      ended = true
      stop?.()
    }
  }, [port])

  useEffect(() => {
    refresh()
  }, [refresh, standing, closing])

  // The first time the settings are read with sync on, the card looks for the person's other devices
  // once: a computer that shares none finds out whether another does, and one that does sees who
  // its hosts list. With sync off nothing is sent to the service until the person asks. Asking
  // again is the person's.
  const looked = useRef(false)
  const lookFor = settings !== null && settings.sync.state === 'on'
  useEffect(() => {
    if (!lookFor || looked.current) return
    looked.current = true
    port.settingsDevicesRefresh().then(
      (view) => {
        settingsHeard.current += 1
        setSettings(view)
      },
      () => undefined
    )
  }, [lookFor, port])

  // The choice closes where it opened, and focus goes back to the control that opened it: the
  // button that was pressed to close it is gone, and a keyboard or a screen reader would be left
  // on nothing.
  const returnFocus = useRef(false)
  useEffect(() => {
    if (choice !== null || !returnFocus.current) return
    returnFocus.current = false
    settingsStatus.current
      ?.closest('[data-card]')
      ?.querySelector<HTMLElement>('[data-testid="settings-sync-choose"]')
      ?.focus()
  }, [choice])

  // When a step ends, focus goes to its card's status line: the pressed control may be disabled,
  // or gone, and a person using a keyboard or a screen reader would otherwise be left on nothing.
  // It is not taken from something the person went on to use elsewhere, and a service the backend
  // refused as unusable leaves it in the field the person has to correct.
  useEffect(() => {
    if (busy || finished.current === null) return
    const { place, invalid } = finished.current
    finished.current = null
    const status =
      place === 'service'
        ? serviceStatus
        : place === 'settings'
          ? settingsStatus
          : place === 'devices'
            ? devicesStatus
            : place === 'restore'
              ? restoreStatus
              : recoveryStatus
    const card = status.current?.closest('[data-card]') ?? null
    const active = document.activeElement
    const free = active === null || active === document.body || (card?.contains(active) ?? false)
    if (!free) return
    const field = place === 'service' && invalid ? serviceInput.current : null
    const landing = field ?? status.current
    landing?.focus()
  }, [busy])

  /**
   * Runs one step, says how it ended, and reads where things stand again; the step has ended, and
   * focus moves, once its own card has been read. A step that has another owner of focus (the
   * sign-in, which the account card follows from the browser back to its own status line) moves
   * none.
   */
  const step = (place: Place, work: () => Promise<string | ReactElement | null>, moveFocus = true) => {
    setBusy(true)
    setSaid(null)
    let invalid = false
    const end = () => {
      finished.current = moveFocus ? { place, invalid } : null
      setBusy(false)
    }
    work()
      .then((text) => {
        if (text !== null) setSaid({ place, text, invalid: false })
      })
      .catch((error: unknown) => {
        invalid = failureCode(error) === 'INVALID_ARGUMENT'
        setSaid({ place, text: failureMessage(error), invalid })
      })
      .then(() => refresh()[place])
      .then(end, end)
  }

  if (service === null && serviceProblem === null) return null

  const blocker = recovery?.blocker ?? null
  const listStanding = copies === null ? null : describeListStanding(copies)
  const offersTurnOn =
    recovery !== null &&
    (recovery.state === 'off' || recovery.state === 'unfinished') &&
    blocker === null
  const staysAt = recovery !== null ? describeStaysAt(recovery) : null

  return (
    <>
      <p className="account-section-title">Sync service</p>
      <Card data-card="service">
        <div className="account-state">
          <div
            className="account-status"
            aria-live="polite"
            tabIndex={-1}
            ref={serviceStatus}
            id={serviceStatusId}
            data-testid="sync-status"
          >
            {service !== null ? (
              <p className="account-lead">
                This device uses <ServiceAddress host={service.host} testId="sync-service" /> as its
                sync service.
              </p>
            ) : null}
            {serviceProblem !== null ? (
              <p className="account-note" data-testid="sync-problem">
                {serviceProblem}
              </p>
            ) : null}
            {said?.place === 'service' ? <p className="account-note">{said.text}</p> : null}
          </div>
          <div className="account-actions">
            {service !== null ? (
              <Button
                data-testid="change-sync-service"
                aria-expanded={changing}
                style={{ minBlockSize: target }}
                onClick={() => {
                  setDraft(service.origin)
                  setChanging((open) => !open)
                }}
              >
                Change
              </Button>
            ) : (
              <Button
                disabled={busy}
                style={{ minBlockSize: target }}
                onClick={() => {
                  step('service', () => Promise.resolve(null))
                }}
              >
                Try again
              </Button>
            )}
          </div>
          {changing && service !== null ? (
            <form
              className="form-field"
              onSubmit={(event) => {
                event.preventDefault()
                step('service', () =>
                  port.syncServiceSet(draft).then((next) => {
                    setChanging(false)
                    return (
                      <>
                        This device now uses{' '}
                        <ServiceAddress host={next.host} testId="sync-service-changed" /> as its sync
                        service.
                      </>
                    )
                  })
                )
              }}
            >
              <label htmlFor={inputId}>Sync service</label>
              <input
                id={inputId}
                ref={serviceInput}
                data-testid="sync-service-input"
                aria-invalid={said?.place === 'service' && said.invalid ? true : undefined}
                aria-describedby={serviceStatusId}
                value={draft}
                autoCapitalize="off"
                autoCorrect="off"
                spellCheck={false}
                onChange={(event) => {
                  setDraft(event.target.value)
                }}
              />
              <p className="form-hint">{SYNC_SERVICE_HELP}</p>
              <div className="row">
                <Button
                  type="submit"
                  tone="primary"
                  data-testid="save-sync-service"
                  disabled={busy}
                  style={{ minBlockSize: target }}
                >
                  Use this service
                </Button>
              </div>
            </form>
          ) : null}
        </div>
      </Card>

      {settings !== null || settingsProblem !== null ? (
        <>
          <p className="account-section-title">Your settings</p>
          <Card data-card="settings" data-testid="settings-sync" data-state={settings?.sync.state ?? 'unread'}>
            <div className="account-state">
              <div
                className="account-status"
                aria-live="polite"
                tabIndex={-1}
                ref={settingsStatus}
                data-testid="settings-sync-status"
              >
                {settings !== null ? (
                  <p className="account-lead">
                    {sayingAddresses(describeSettingsSync(settings.sync), [settings.sync.kept_at])}
                  </p>
                ) : null}
                {settings?.sync.state === 'off' ? (
                  <p className="account-note">{SETTINGS_SYNC_HELP}</p>
                ) : null}
                {settings?.sync.state === 'off' &&
                settings.sync.devices.offers.length > 0 &&
                settings.sync.devices.can_confirm ? (
                  <p className="account-note" data-testid="settings-sync-start-own">
                    {DEVICES_START_OWN}
                  </p>
                ) : null}
                {settings !== null && describeWaiting(settings.sync) !== null ? (
                  <p className="account-note" data-testid="settings-sync-waiting">
                    {describeWaiting(settings.sync)}
                  </p>
                ) : null}
                {settings !== null && settings.sync.conflicts > 0 ? (
                  <p className="account-note" data-testid="settings-sync-conflicts">
                    Another device changed a setting you changed too. Nothing has been replaced.
                  </p>
                ) : null}
                {settings?.sync.problem != null ? (
                  <p className="account-note" data-testid="settings-sync-problem">
                    {settings.sync.problem}
                  </p>
                ) : null}
                {settingsProblem !== null ? (
                  <p className="account-note" data-testid="settings-problem">
                    {settingsProblem}
                  </p>
                ) : null}
                {said?.place === 'settings' ? <p className="account-note">{said.text}</p> : null}
              </div>
              <div className="account-actions">
                {settingsProblem !== null ? (
                  <Button
                    disabled={busy}
                    style={{ minBlockSize: target }}
                    onClick={() => {
                      step('settings', () => Promise.resolve(null))
                    }}
                  >
                    Try again
                  </Button>
                ) : null}
                {settings !== null && settings.sync.state !== 'on' && settings.sync.service !== null ? (
                  <Button
                    tone={
                      settings.sync.devices.offers.length > 0 && settings.sync.devices.can_confirm
                        ? 'default'
                        : 'primary'
                    }
                    data-testid="settings-sync-turn-on"
                    disabled={busy}
                    style={{ minBlockSize: target }}
                    onClick={() => {
                      step('settings', () => port.settingsSyncTurnOn().then(() => null))
                    }}
                  >
                    {settings.sync.state === 'off' ? 'Keep settings in step' : 'Try again'}
                  </Button>
                ) : null}
                {settings !== null && settings.sync.conflicts > 0 ? (
                  <Button
                    tone="primary"
                    data-testid="settings-sync-choose"
                    aria-expanded={choice !== null}
                    disabled={busy}
                    style={{ minBlockSize: target }}
                    onClick={() => {
                      if (choice !== null) {
                        setChoice(null)
                        return
                      }
                      step(
                        'settings',
                        async () => {
                          const next = await port.settingsConflicts()
                          setChoice(next)
                          return next === null ? 'Nothing is waiting for a choice any more.' : null
                        },
                        false
                      )
                    }}
                  >
                    Choose which to keep
                  </Button>
                ) : null}
                {settings?.sync.state === 'on' ? (
                  <Button
                    data-testid="settings-sync-now"
                    disabled={busy}
                    style={{ minBlockSize: target }}
                    onClick={() => {
                      step('settings', () => port.settingsSyncNow().then(() => null))
                    }}
                  >
                    Check now
                  </Button>
                ) : null}
              </div>
              {settings?.sync.state === 'on' ? (
                <div
                  className="account-switch"
                  data-testid="drafts-sync"
                  data-state={settings.sync.drafts.enabled ? 'on' : 'off'}
                >
                  <div className="account-switch-head">
                    <p className="account-lead">Keep drafts in step</p>
                    <Switch
                      checked={settings.sync.drafts.enabled}
                      label="Keep drafts in step"
                      describedBy={draftsHelpId}
                      disabled={busy}
                      onChange={(next) => {
                        step('settings', () => port.settingsDraftsSet(next).then(() => null))
                      }}
                    />
                  </div>
                  <p className="account-note" id={draftsHelpId}>
                    {DRAFTS_SYNC_HELP}
                  </p>
                  {settings.sync.drafts.enabled
                    ? settings.sync.drafts.kept_here.map((kept) => (
                        <p
                          className="account-note"
                          data-testid="drafts-kept-here"
                          key={`${kept.host ?? ''}/${kept.why}`}
                        >
                          {describeKeptHere(kept)}
                        </p>
                      ))
                    : null}
                  {settings.sync.drafts.enabled && settings.sync.drafts.problem !== null ? (
                    <p className="account-note" data-testid="drafts-problem">
                      {settings.sync.drafts.problem}
                    </p>
                  ) : null}
                </div>
              ) : null}
              {choice !== null && (settings?.sync.conflicts ?? 0) > 0 ? (
                <SettingsChoiceForm
                  choice={choice}
                  busy={busy}
                  target={target}
                  onKeep={(keep) => {
                    step('settings', () =>
                      port.settingsConflictResolve(keep).then(() => {
                        setChoice(null)
                        return 'Kept. Your other devices take it from here.'
                      })
                    )
                  }}
                  onCancel={() => {
                    returnFocus.current = true
                    setChoice(null)
                  }}
                />
              ) : null}
            </div>
          </Card>
          {settings !== null &&
          (settings.sync.state !== 'off' ||
            settings.sync.service !== null ||
            settings.sync.devices.offers.length > 0) ? (
            <>
              <p className="account-section-title">Your other devices</p>
              <Card data-card="devices" data-testid="settings-devices">
                <div className="account-state">
                  <SettingsDevices
                    devices={settings.sync.devices}
                    busy={busy}
                    target={target}
                    said={said?.place === 'devices' ? said.text : null}
                    statusRef={devicesStatus}
                    onLook={() => {
                      step('devices', () => port.settingsDevicesRefresh().then(() => null))
                    }}
                    onShare={(reference) => {
                      step('devices', () => port.settingsDeviceShare(reference).then(() => null))
                    }}
                    onRemove={(reference) => {
                      step('devices', () =>
                        port
                          .settingsDeviceRemove(reference)
                          .then(() => 'Taken out. It reads nothing written from now on.')
                      )
                    }}
                    onJoin={(reference) => {
                      step('devices', () =>
                        port.settingsJoin(reference).then(() => 'Joined. Your settings follow.')
                      )
                    }}
                    onDismiss={() => {
                      step('devices', () => port.settingsDevicesDismiss().then(() => null))
                    }}
                  />
                </div>
              </Card>
            </>
          ) : null}
        </>
      ) : null}

      {desktop && (recovery !== null || recoveryProblem !== null) ? (
        <>
          <p className="account-section-title">Recovery</p>
          <Card data-card="recovery" data-testid="recovery" data-state={recovery?.state ?? 'unread'}>
            <div className="account-state">
              <div
                className="account-status"
                aria-live="polite"
                tabIndex={-1}
                ref={recoveryStatus}
                data-testid="recovery-status"
              >
                {recovery !== null ? (
                  <p className="account-lead">
                    {sayingAddresses(describeRecovery(recovery), [recovery.kept_at])}
                  </p>
                ) : null}
                {recovery?.state === 'unsettled' ? (
                  <p className="account-note">{SETTLE_HELP}</p>
                ) : null}
                {staysAt !== null ? (
                  <p className="account-note" data-testid="recovery-stays-at">
                    {sayingAddresses(staysAt, [recovery?.kept_at])}
                  </p>
                ) : null}
                {blocker !== null ? (
                  <p
                    className="account-note"
                    data-testid="recovery-blocker"
                    data-reason={blocker.reason}
                  >
                    {sayingAddresses(
                      describeBlocker(blocker, recovery?.kept_at ?? null),
                      blocker.reason === 'wrong_service' ? [blocker.sync_service, blocker.account] : []
                    )}
                  </p>
                ) : null}
                {recovery?.state === 'off' ? (
                  <p className="account-note">{RECOVERY_HELP}</p>
                ) : null}
                {recovery?.state === 'on' && recovery.settings !== undefined ? (
                  <p
                    className="account-note"
                    data-testid="recovery-settings"
                    data-state={recovery.settings.state}
                  >
                    {describeSettingsLine(recovery.settings)}
                  </p>
                ) : null}
                {recovery?.state === 'on' && hostCover === null ? (
                  <p className="account-note" data-testid="recovery-host-help">
                    {HOST_COVER_HELP}
                  </p>
                ) : null}
                {hostCover !== null ? (
                  <p
                    className="account-note"
                    data-testid="recovery-host"
                    data-state={hostCover.state}
                  >
                    <Wording of={describeHostCover(hostCover)} />
                  </p>
                ) : null}
                {confirmingReplace ? (
                  <p className="account-note" data-testid="recovery-replace-warning">
                    {HOST_REPLACE_WARNING}
                  </p>
                ) : null}
                {copies !== null ? (
                  <p className="account-note" data-testid="recovery-export-help">
                    {EXPORT_HELP}
                  </p>
                ) : null}
                {recoveryProblem !== null ? (
                  <p className="account-note" data-testid="recovery-problem">
                    {recoveryProblem}
                  </p>
                ) : null}
                {said?.place === 'recovery' ? (
                  <p className="account-note" data-testid="recovery-said">
                    {said.text}
                  </p>
                ) : null}
              </div>
              <div className="account-actions">
                {recoveryProblem !== null ? (
                  <Button
                    disabled={busy}
                    style={{ minBlockSize: target }}
                    onClick={() => {
                      step('recovery', () => Promise.resolve(null))
                    }}
                  >
                    Try again
                  </Button>
                ) : null}
                {offersTurnOn ? (
                  <Button
                    tone="primary"
                    data-testid="recovery-turn-on"
                    disabled={busy}
                    style={{ minBlockSize: target }}
                    onClick={() => {
                      step('recovery', () => port.recoveryTurnOn().then(() => null))
                    }}
                  >
                    Turn on recovery
                  </Button>
                ) : null}
                {blocker?.reason === 'needs_sign_in' ? (
                  <Button
                    tone="primary"
                    data-testid="recovery-sign-in"
                    disabled={busy}
                    style={{ minBlockSize: target }}
                    onClick={() => {
                      step('recovery', () => port.accountSignInForRecovery().then(() => null), false)
                    }}
                  >
                    Sign in again
                  </Button>
                ) : null}
                {recovery?.state === 'on' && recovery.settings?.state === 'stopped' ? (
                  <Button
                    data-testid="recovery-resume-settings"
                    disabled={busy}
                    style={{ minBlockSize: target }}
                    onClick={() => {
                      step('recovery', () => port.recoveryResumeSettings().then(() => null))
                    }}
                  >
                    {SAVE_SETTINGS_AGAIN}
                  </Button>
                ) : null}
                {recovery?.state === 'unsettled' && blocker === null ? (
                  <Button
                    tone="primary"
                    data-testid="recovery-settle"
                    disabled={busy}
                    style={{ minBlockSize: target }}
                    onClick={() => {
                      step('recovery', () => port.recoverySettle().then(() => null))
                    }}
                  >
                    Settle it
                  </Button>
                ) : null}
                {recovery?.state === 'on' && blocker === null && hostCover?.state !== 'covered' ? (
                  <Button
                    data-testid="recovery-cover-host"
                    disabled={busy}
                    style={{ minBlockSize: target }}
                    onClick={() => {
                      setConfirmingReplace(false)
                      step('recovery', async () => {
                        setHostCover(await port.recoveryCoverHost(false))
                        return null
                      })
                    }}
                  >
                    Cover the backups of this host
                  </Button>
                ) : null}
                {recovery?.state === 'on' && offersReplacement(hostCover) && !confirmingReplace ? (
                  <Button
                    data-testid="recovery-replace-host"
                    disabled={busy}
                    style={{ minBlockSize: target }}
                    onClick={() => {
                      setConfirmingReplace(true)
                    }}
                  >
                    Start new backups under this recovery
                  </Button>
                ) : null}
                {confirmingReplace ? (
                  <>
                    <Button
                      tone="primary"
                      data-testid="recovery-replace-confirm"
                      disabled={busy}
                      style={{ minBlockSize: target }}
                      onClick={() => {
                        setConfirmingReplace(false)
                        step('recovery', async () => {
                          setHostCover(await port.recoveryCoverHost(true))
                          return null
                        })
                      }}
                    >
                      Start new backups
                    </Button>
                    <Button
                      data-testid="recovery-replace-cancel"
                      disabled={busy}
                      style={{ minBlockSize: target }}
                      onClick={() => {
                        setConfirmingReplace(false)
                      }}
                    >
                      Leave them as they are
                    </Button>
                  </>
                ) : null}
                {recovery?.state === 'on' ? (
                  <Button
                    data-testid="recovery-save-kit"
                    disabled={busy}
                    style={{ minBlockSize: target }}
                    onClick={() => {
                      step('recovery', async () => {
                        // The platform's dialog answers, and the backend writes the kit only there.
                        const path = await port.chooseExportPath(KIT_FILE_NAME)
                        if (path === null) return null
                        await port.recoverySaveKit(path)
                        return 'Recovery kit saved. Keep it where only you can reach it.'
                      })
                    }}
                  >
                    Save the recovery kit
                  </Button>
                ) : null}
                {recovery?.state === 'on' ? (
                  <Button
                    data-testid="recovery-save-qr"
                    disabled={busy}
                    style={{ minBlockSize: target }}
                    onClick={() => {
                      step('recovery', async () => {
                        const path = await port.chooseExportPath(QR_FILE_NAME)
                        if (path === null) return null
                        await port.recoverySaveKitQr(path)
                        return `Recovery kit saved as a QR code. ${QR_HELP}`
                      })
                    }}
                  >
                    Save the kit as a QR code
                  </Button>
                ) : null}
                {recovery?.state === 'on' && blocker === null && copies === null ? (
                  <Button
                    data-testid="recovery-export-offline"
                    disabled={busy}
                    style={{ minBlockSize: target }}
                    onClick={() => {
                      step('recovery', async () => {
                        try {
                          setCopies(await port.recoveryArchives())
                        } catch (refused) {
                          // The copy of the bundle alone needs no list of archives, so it stays
                          // within reach beside the refusal that the step says.
                          setCopies([])
                          throw refused
                        }
                        return null
                      })
                    }}
                  >
                    Make an offline copy
                  </Button>
                ) : null}
              </div>
              {listStanding === null ? null : (
                <p className="account-note" data-testid="recovery-standing">
                  {listStanding}
                </p>
              )}
              {copies !== null ? (
                <ul className="device-list" data-testid="recovery-copies">
                  {[null, ...copies].map((archive) => (
                    <li key={archive?.archive_id ?? 'bundle'} className="device-row copy-row">
                      <div className="device-words">
                        {archive === null ? (
                          <p className="account-lead">The recovery bundle alone.</p>
                        ) : (
                          <ArchiveWords
                            archive={archive}
                            target={target}
                            saidAbove={listStanding !== null}
                          />
                        )}
                      </div>
                      <Button
                        data-testid={`recovery-copy-${archive?.archive_id ?? 'bundle'}`}
                        disabled={busy || (archive !== null && archive.generation === null)}
                        style={{ minBlockSize: target }}
                        onClick={() => {
                          step('recovery', async () => {
                            const path = await port.chooseExportPath(exportFileName(archive))
                            if (path === null) return null
                            const saved = await port.recoveryExportOffline(
                              path,
                              archive?.archive_id ?? null
                            )
                            return describeExportSaved(saved)
                          })
                        }}
                      >
                        Save a copy
                      </Button>
                    </li>
                  ))}
                  <li className="device-row">
                    <Button
                      data-testid="recovery-copies-close"
                      disabled={busy}
                      style={{ minBlockSize: target }}
                      onClick={() => {
                        setCopies(null)
                      }}
                    >
                      Done
                    </Button>
                  </li>
                </ul>
              ) : null}
            </div>
          </Card>
          {recovery?.state === 'off' ? (
            <>
              <p className="account-section-title" id={restoreTitleId}>
                {RESTORE_TITLE}
              </p>
              <Card data-card="restore" data-testid="recovery-restore">
                <div className="account-state">
                  <div
                    className="account-status"
                    aria-live="polite"
                    tabIndex={-1}
                    ref={restoreStatus}
                    data-testid="recovery-restore-status"
                  >
                    <p className="account-note">{RESTORE_HELP}</p>
                    {said?.place === 'restore' ? (
                      <p className="account-note" data-testid="recovery-restore-said">
                        {said.text}
                      </p>
                    ) : null}
                  </div>
                  <div role="radiogroup" aria-labelledby={restoreTitleId}>
                    {RESTORE_SOURCES.map((source) => (
                      <label key={source.label} className="account-note">
                        <input
                          type="radio"
                          name="restore-source"
                          data-testid={
                            source.fromFile ? 'recovery-restore-file' : 'recovery-restore-account'
                          }
                          checked={restoreFromFile === source.fromFile}
                          disabled={busy}
                          onChange={() => {
                            setRestoreFromFile(source.fromFile)
                          }}
                        />{' '}
                        {source.label}
                      </label>
                    ))}
                  </div>
                  <div className="account-actions">
                    <Button
                      tone="primary"
                      data-testid="recovery-restore-choose"
                      disabled={busy}
                      style={{ minBlockSize: target }}
                      onClick={() => {
                        step('restore', async () =>
                          describeRestored(await port.recoveryRestoreSettings(restoreFromFile))
                        )
                      }}
                    >
                      {RESTORE_BUTTON}
                    </Button>
                  </div>
                </div>
              </Card>
            </>
          ) : null}
        </>
      ) : null}
    </>
  )
}
