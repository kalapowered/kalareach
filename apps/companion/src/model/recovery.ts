/**
 * Recovery and the sync service, in the words the page uses for them.
 *
 * Recovery keeps an encrypted bundle with the account and gives the person a kit. The page is told
 * where recovery stands and what stops the next step, and never holds the seed, the locator or a
 * token: those are native code's, and a kit is written by native code to a file the person chose.
 * Like the account's words, these say nothing about money.
 */

import type {
  ExportSaved,
  HostCoverView,
  HostLeft,
  NotSavedWhy,
  RecoveryArchive,
  RecoveryBlocker,
  RecoveryHost,
  RecoveryView,
  SettingsLine,
  SettingsRestored
} from '../host/port'
import { technical, type Wording } from './wording'

/** What recovery is for, and what the kit is. */
export const RECOVERY_HELP =
  'Recovery keeps an encrypted bundle with your account and gives you a kit to keep. Without the kit, ' +
  'KalaReach cannot bring your data back for you.'

/** What the sync service setting is. */
export const SYNC_SERVICE_HELP = 'An https address, like https://reach.kala.to.'

/** The name a kit is offered under in the save dialog. */
export const KIT_FILE_NAME = 'kalareach-recovery-kit.txt'

/** The name a kit drawn as a QR code is offered under in the save dialog. */
export const QR_FILE_NAME = 'kalareach-recovery-kit.svg'

/** What a printed code is, said where the person chooses to make one. */
export const QR_HELP =
  'The code carries the whole kit, the seed included. Print it and keep it where only you can ' +
  'reach it.'

/** What an offline copy is, and what it is not. */
export const EXPORT_HELP =
  'An offline copy is the encrypted recovery bundle and one archive as the service holds them. It ' +
  'opens only with the kit, and it adds no protection of its own: keep it somewhere the service ' +
  'is not.'

/** The sentence a person reads first, for where recovery stands. */
export function describeRecovery(view: RecoveryView): string {
  switch (view.state) {
    case 'off':
      return 'Recovery is off.'
    case 'unfinished':
      return 'Turning recovery on did not finish.'
    case 'on':
      return `Recovery is on. The bundle is kept at ${view.kept_at ?? 'the sync service'}.`
    case 'unsettled':
      return 'A write to the recovery bundle got no answer, so it is not known whether it landed.'
  }
}

/**
 * What a sync service setting that is not where the bundle is kept does to recovery: nothing yet.
 * The bundle stays where it was made, because the kit names that service and that locator, and
 * moving it is a step of its own. Null when the setting and the bundle agree, or there is no bundle.
 */
export function describeStaysAt(view: RecoveryView): string | null {
  if (view.kept_at === null || view.kept_at === view.sync_service.host) return null
  return (
    `Recovery stays at ${view.kept_at}, where its kit points. Choosing another sync service does ` +
    'not move it.'
  )
}

/** What to do about a write that got no answer. */
export const SETTLE_HELP = 'Nothing else is written until it is settled.'

/**
 * What stops the next step, and what to do about it. `keptAt` is the service the record names, once
 * this computer has a record of a bundle: the service is then the record's, and choosing another
 * sync service does not move it, so the person is not asked to.
 */
export function describeBlocker(blocker: RecoveryBlocker, keptAt: string | null): string {
  switch (blocker.reason) {
    case 'signed_out':
      return 'Sign in to use recovery. It keeps its bundle with your account.'
    case 'needs_sign_in':
      return 'This sign-in cannot keep recovery data. Sign in again to allow it.'
    case 'wrong_service':
      if (keptAt !== null) {
        return (
          `This computer's recovery record names ${blocker.sync_service} as the service for its ` +
          `bundle, but this device is signed in to ${blocker.account}, and your sign-in is not ` +
          'sent to another service. Recovery waits until this device is signed in to ' +
          `${blocker.sync_service}. Choosing another sync service does not move the bundle.`
        )
      }
      return (
        `The sync service setting names ${blocker.sync_service}, which is not the service this ` +
        `device is signed in to (${blocker.account}), so your sign-in is not sent there. Change ` +
        `the setting to ${blocker.account} to use recovery.`
      )
  }
}

/** What covering the host's backups does, and why it is a step of its own. */
export const HOST_COVER_HELP =
  'The host on this computer backs up with the kit it was set up under, and only that kit opens ' +
  'those backups. Cover them to make this recovery the one that opens what the host backs up.'

/** What starting new backups under this recovery does, said before the person confirms it. */
export const HOST_REPLACE_WARNING =
  'The host starts a new archive under this recovery. What it backed up before stays at the ' +
  'service and opens only with the kit it was set up under. The host stops adding to it and does ' +
  'not remove its old backups. Backups from now on open with this recovery.'

/** Whether the host can be set up again under this recovery, on the person's word. */
export function offersReplacement(view: HostCoverView | null): boolean {
  return (
    view !== null &&
    view.state === 'left' &&
    (view.why.reason === 'other_kit' || view.why.reason === 'unusable')
  )
}

function describeLeft(why: HostLeft): Wording {
  switch (why.reason) {
    case 'no_service':
      return ['The host on this computer uses no storage service, so it has no backups to cover. Nothing was changed.']
    case 'other_service':
      return [
        'The host stores its backups at ',
        technical(why.host),
        ', which is not the service this recovery is kept at. Nothing was changed.'
      ]
    case 'sign_in':
      return [
        'The host is not signed in in a way that lets it keep backups. Sign the host in, then ' +
          'cover its backups. Nothing was changed.'
      ]
    case 'setup_under_way':
      return [
        'A setup of the host\'s backups has not ended. Wait for it, then cover them. Nothing ' +
          'was changed.'
      ]
    case 'other_kit':
      return [
        `The host's backups are set up under another kit (${why.host_fingerprint}), so this ` +
          'recovery does not open them. Keep the kit printed when they were set up: it still opens ' +
          'them. Nothing was changed.'
      ]
    case 'unusable':
      return [
        'The host\'s backups are set up under this recovery, but the host cannot make backups ' +
          'now. Nothing was changed.'
      ]
    case 'declined':
      return [`${DECLINED_BECAUSE[why.cause.kind] ?? DECLINED_BY_DEFAULT} The host's backups were not changed.`]
  }
}

/** What the host said when it declined to set its backups up under this recovery, by its cause. */
const DECLINED_BECAUSE: Readonly<Record<string, string>> = {
  no_service: 'The host uses no storage service.',
  sign_in: 'The host is not signed in in a way that lets it keep backups.',
  another_account:
    'The host is signed in as another account than the one this recovery is kept under.',
  keys_changed: 'A key the host holds is not the one this setup named. Cover its backups again.',
  bundle_too_large: 'The recovery bundle is larger than the service keeps.',
  already_set_up:
    'The host is set up for another archive, and replacing it was not asked for.',
  archive_in_use: 'The host already holds generations of that archive.',
  no_allowance: 'The account has no allowance for backup storage.',
  token_not_accepted: 'The service did not accept the account\'s sign-in.',
  bundle_conflict: 'Another device changed the recovery bundle meanwhile. Try again.',
  service_refused: 'The service refused the host\'s setup.'
}

const DECLINED_BY_DEFAULT = 'The host did not set its backups up under this recovery.'

/** The sentence that says where covering the host's backups ended; a service's host name in it is a technical word. */
export function describeHostCover(view: HostCoverView): Wording {
  if (view.state === 'left') return describeLeft(view.why)
  if (view.already) {
    return [`The host's backups are set up under this recovery (kit ${view.kit_fingerprint}).`]
  }
  const replaced =
    view.replaced === null
      ? ''
      : ` What it backed up under the kit ${view.replaced} stays readable with that kit, and the host no longer adds to it.`
  return [
    `The host's backups are set up under this recovery (kit ${view.kit_fingerprint}): this ` +
      `recovery's kit opens what the host backs up from now on.${replaced}`
  ]
}

/** The name an offline copy is offered under in the save dialog. */
export function exportFileName(archive: RecoveryArchive | null): string {
  return archive === null
    ? 'kalareach-recovery-bundle.krexport'
    : `kalareach-archive-${archive.archive_id.slice(0, 8)}.krexport`
}

/** What the page says once an offline copy has been saved. */
const COPY_SAVED = 'Offline copy saved. It opens only with the kit.'

/**
 * What the page says of an archive that no host's checkpoint covers yet: a host this device owns
 * has not given a checkpoint. The backend counts the hosts that owe one over every owner pairing,
 * not for the host that produced this archive, so the words join the archive to no particular host.
 */
export const OWED_WORDS =
  'This device does not yet hold a backup checkpoint from a host it owns, because the host has not answered, its answer could not be checked or saved, or the host runs a version that cannot answer. It asks that host again while the host is in contact. Until a checkpoint arrives, this device cannot tell whether the service offers an older backup of this archive than a host published.'

/**
 * What the page adds once a copy of an archive is saved while the archive's standing is owed. A
 * later answer does not change a saved copy, and restoring from it reads no checkpoint of a host,
 * so the words say only what was not checked.
 */
const EXPORT_OWED_WORDS =
  "This device holds no backup checkpoint from a host it owns for this archive, so it did not check the copy's generation against one."

/**
 * What the list says under an offered archive whose standing is owed, or null when it says
 * nothing: a withheld archive has its own words, and held and none need none.
 */
export function describeStanding(archive: RecoveryArchive): string | null {
  return archive.withheld === null && archive.pairing === 'owed' ? OWED_WORDS : null
}

/**
 * What the list says once, above the archives, when every archive it offers is owed: the same
 * words under each would repeat. Null when it offers none, or when one of them is not owed, and
 * each owed archive then carries the words itself.
 */
export function describeListStanding(archives: readonly RecoveryArchive[]): string | null {
  const offered = archives.filter((archive) => archive.withheld === null)
  return offered.length > 0 && offered.every((archive) => describeStanding(archive) !== null)
    ? OWED_WORDS
    : null
}

/**
 * What the page says once an offline copy has been saved. The standing is the one the copy was made
 * with, which the backend read when it made the copy: null is the recovery bundle alone, for which
 * nothing is read, and `none` is a reading that found no standing; neither has anything to say.
 */
export function describeExportSaved(saved: ExportSaved): string {
  return saved.pairing === 'owed' ? `${COPY_SAVED} ${EXPORT_OWED_WORDS}` : COPY_SAVED
}

/**
 * How a host is said in a sentence, in the three forms there are. The name is the host's own text,
 * set into the sentence as it is.
 */
interface HostWords {
  /** The host as the subject or object of a clause, with its mark. */
  readonly full: string
  /** The host without its mark, where a sentence only needs to point at it. */
  readonly short: string
  /** The sentence that sends the person to the host's own backup status. */
  readonly look: string
}

function hostWords(host: RecoveryHost): HostWords {
  const mark = `(mark ${host.mark})`
  if (!host.listed) {
    return {
      full: `a host that this device no longer lists ${mark}`,
      short: 'that host',
      look: "Look at that host's own backup status first."
    }
  }
  if (host.name === null) {
    return {
      full: `your host ${mark}`,
      short: 'your host',
      look: 'Look at the backup status on your host first.'
    }
  }
  return {
    full: `${host.name} ${mark}`,
    short: host.name,
    look: `Look at the backup status on ${host.name} first.`
  }
}

/** How one archive is named in the list of what can be copied. */
export function describeArchive(archive: RecoveryArchive): string {
  const name = `Archive ${archive.archive_id.slice(0, 8)}`
  if (archive.generation === null || archive.published_at_ms === null) {
    if (archive.withheld === 'refused') {
      return `${name}: what the service holds is not an archive this kit trusts.`
    }
    if (
      archive.withheld === 'held_back' &&
      archive.held_generation !== null &&
      archive.checkpoint_generation !== null
    ) {
      if (archive.host !== null) {
        const { full, look } = hostWords(archive.host)
        return `${name}: the service offers generation ${archive.held_generation}, but ${full} reported generation ${archive.checkpoint_generation} of this archive when this device asked, so generation ${archive.held_generation} is not offered. Either the service does not show the newest backup, or ${full} reported a generation that it did not publish. ${look}`
      }
      return `${name}: the service holds generation ${archive.held_generation}, older than generation ${archive.checkpoint_generation} that the recovery bundle verified, so it is not offered.`
    }
    if (
      archive.withheld === 'disagree' &&
      archive.host !== null &&
      archive.checkpoint_generation !== null
    ) {
      const { full, look } = hostWords(archive.host)
      return `${name}: ${full} and the recovery bundle name different backups for generation ${archive.checkpoint_generation}, so generation ${archive.checkpoint_generation} is not offered. ${look}`
    }
    if (archive.withheld === 'bundle_disagree' && archive.checkpoint_generation !== null) {
      return `${name}: the recovery bundle holds two checkpoints that name different backups for generation ${archive.checkpoint_generation}, so it is not offered.`
    }
    if (
      archive.withheld === 'host_contradicts' &&
      archive.host !== null &&
      archive.checkpoint_generation !== null
    ) {
      const { full, look } = hostWords(archive.host)
      return `${name}: the service offers generation ${archive.checkpoint_generation}, but ${full} reported another backup as generation ${archive.checkpoint_generation} when this device asked, so it is not offered. ${look}`
    }
    return `${name}: the service holds no generation of it.`
  }
  const day = new Date(archive.published_at_ms).toISOString().slice(0, 10)
  return `${name}, generation ${archive.generation}, backed up ${day}.`
}

/**
 * The way that exists when a host's report keeps an archive back: the command on a host computer,
 * which restores under the recovery bundle's own record and does not use what a host reported.
 * Null when no host's report is the reason.
 */
export function describeRestoreCommand(archive: RecoveryArchive): string | null {
  if (
    archive.host === null ||
    archive.generation !== null ||
    (archive.withheld !== 'held_back' &&
      archive.withheld !== 'disagree' &&
      archive.withheld !== 'host_contradicts')
  ) {
    return null
  }
  const { short } = hostWords(archive.host)
  return `On a host computer, kr backup restore restores under the recovery bundle's own record only, and it does not use what ${short} reported. It checks the publication's writer and signature, the hashes of the manifest and of every object, and the bundle's record; with --accept-older N it restores that one older generation if the recovery bundle records a checkpoint for the archive, and refuses, saying there is nothing to accept past, if it records none. When you confirm its plan it writes the files. It then records the generation it restored as the recovery bundle's checkpoint for the archive, unless the bundle already holds a higher one (as after an older generation that you accepted) or the restore read an offline copy, which records nothing; if the checkpoint cannot be saved it says so and leaves the restored files in place.`
}

/** The summary of the fold that holds the way beneath an archive: it says what the way is for. */
export const RESTORE_WAY_SUMMARY = 'Restore on a host computer'

/* ---- The settings saved with the recovery bundle ---------------------------------------------- */

/** Why the settings are not in the bundle yet, said after "Settings are not saved yet:". */
const NOT_SAVED_BECAUSE: Readonly<Record<Exclude<NotSavedWhy, 'no_room'>, string>> = {
  service: 'the sync service could not be reached',
  moved: 'your recovery bundle changed during the save, so KalaReach will try again',
  settings_file: "this device's settings file cannot be read",
  seed: "this device's recovery seed could not be read",
  bundle: "the recovery bundle at the service does not open with this device's seed",
  records: "this device's recovery records could not be read"
}

/** The button that turns the saving of settings back on, after the person removed them. */
export const SAVE_SETTINGS_AGAIN = 'Save them again'

/** Where the settings stand in the bundle, in one sentence. */
export function describeSettingsLine(line: SettingsLine): string {
  switch (line.state) {
    case 'saved':
      return 'Settings are saved with your recovery bundle.'
    case 'not_saved':
      return line.why === 'no_room'
        ? 'Your recovery bundle has no room for your settings.'
        : `Settings are not saved yet: ${NOT_SAVED_BECAUSE[line.why]}.`
    case 'stopped':
      return 'Saving settings with your recovery bundle is off.'
  }
}

/** The reference the settings saved with the recovery bundle are listed under. */
export const SAVED_SETTINGS_REFERENCE = 'settings-saved'

/** The button that removes the settings saved with the recovery bundle. */
export const REMOVE_SAVED_SETTINGS = 'Remove from the bundle'

/** What the page says once the service confirmed the removal. */
export const SAVED_SETTINGS_REMOVED = 'Removed. The service confirmed it.'

/** Where the removal of the saved settings stands on the page. */
export type RemovalStep = 'idle' | 'waiting' | 'deleting' | 'unconfirmed'

/** What the page says of the saved settings and of their removal, by where the removal stands. */
export function describeSavedSettingsRemoval(step: RemovalStep): string {
  switch (step) {
    case 'idle':
      return (
        'This removes the settings from your recovery bundle. A confirmation dialog comes first, ' +
        'and saving settings stays off until you turn it on again.'
      )
    case 'waiting':
      return 'Waiting for your answer in the dialog.'
    case 'deleting':
      return 'Asking the service to remove them…'
    case 'unconfirmed':
      return (
        'You asked for the removal, and the service has not confirmed it yet. The settings stay ' +
        'listed until it does.'
      )
  }
}

/* ---- Restoring the settings with the kit ------------------------------------------------------- */

/** The title of the card that restores the settings on a device that has not turned recovery on. */
export const RESTORE_TITLE = 'Restore your settings'

/** What the card does, and what it does not bring back. */
export const RESTORE_HELP =
  'Choose the recovery kit you saved. KalaReach opens your recovery bundle with it and puts your ' +
  'settings back on this device. It does not bring back your hosts or your pairings: pair this ' +
  'device with a host again.'

/** Where the bundle is read from: the service the account is signed in to, or a file. */
export const RESTORE_SOURCES = [
  { fromFile: false, label: 'From my account' },
  { fromFile: true, label: 'From an exported bundle file' }
] as const

/** The button that opens the panels and restores. */
export const RESTORE_BUTTON = 'Choose kit and restore'

/**
 * What a restore came to, in words; nothing for a panel the person closed. The day the bundle was
 * last written is shown as the page shows the day a device was paired: in the person's own time
 * zone and locale.
 */
export function describeRestored(restored: SettingsRestored): string | null {
  switch (restored.state) {
    case 'restored':
      return (
        'Your settings are back on this device. Your recovery bundle was last written on ' +
        `${new Date(restored.bundle_written_at_ms).toLocaleDateString()}; changes you made ` +
        'after that are not in it. To sync them, pair this device with your host again and ' +
        'confirm the pairing as the owner. Then join the settings that another of your devices ' +
        'shares, or start syncing them from this device.'
      )
    case 'already_chosen':
      return (
        'This device already has settings of its own, so nothing was replaced. Restore on a ' +
        'device you have not set up, or change the settings yourself.'
      )
    case 'file_unreadable':
      return "This device's settings file cannot be read, so nothing was changed."
    case 'none_saved':
      return 'Your recovery bundle holds no saved settings, so nothing was changed on this device.'
    case 'unusable':
      return (
        'The settings saved with your recovery bundle cannot be used on this device, so nothing ' +
        'was changed.'
      )
    case 'needs_newer':
      return (
        'Your recovery bundle opened, but this version of KalaReach cannot read it. A later ' +
        'version may have written it. Update KalaReach, then try again.'
      )
    case 'cancelled':
      return null
  }
}
