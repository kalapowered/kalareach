/**
 * A host that answers, without a host.
 *
 * The interface reads protocol values. This produces protocol values. That is the whole of it: the
 * screens under test are the screens that ship, and nothing about them knows whether the answers
 * came from a paired machine or from here.
 *
 * It is a host, not a mock: it keeps state, it refuses what a real host refuses, and a test that
 * drives it through the interface exercises the same code paths. Its one deliberate difference is
 * that time is a number it is told rather than a clock it reads, so a test never waits.
 *
 * This file is reachable only from the test harness entry. The production bundle has one entry and
 * it does not import this.
 */

import type { DocumentNode } from '@kalareach/plugin-sdk'
import type {
  ActionRight,
  AttachmentSummary,
  AttachmentHandle,
  CapabilityChecks,
  CapabilityRecord,
  DescriptionConfigureParams,
  DescriptionDownloadParams,
  DescriptionSetup,
  EnvironmentCapabilitiesParams,
  EnvironmentCapabilitiesResult,
  EnvironmentListResult,
  HostInfoResult,
  LaunchShell,
  PresentationReason,
  Receipt,
  SessionCreateParams,
  SessionCloseResult,
  SessionCreateResult,
  AgentPromptParams,
  SessionDescribeResult,
  SessionImage,
  SessionImagesParams,
  SessionListResult,
  SessionReadResult,
  ShellLaunchResult,
  VoiceAction,
  VoiceContextResult,
  VoiceGrantResult,
  VoiceManagedTerms,
  VoicePrepareResult,
  VoiceRate,
  TerminalPresentationMode,
  VoiceSessionDescriptor,
  VoiceStopResult
} from '@kalareach/protocol'

import type {
  AccountView,
  MachinesView,
  RemovalView,
  ServiceLine,
  UsageView
} from '../model/account'
import type {
  DeletionConfirmAnswer,
  DeletionPreview,
  DeletionSendAnswer,
  DeletionStatusAnswer,
  DeletionViewAnswer
} from '../model/deletion'
import type {
  ApprovedLink,
  CameraAccess,
  ConnectionSince,
  ConnectionState,
  DroppedFile,
  HostContact,
  HostEvent,
  HostInbox,
  HostLabel,
  HostError,
  HandedFile,
  HostPort,
  Keyed,
  ReadKey,
  ImportedImage,
  KeyAction,
  KeypadCode,
  ExportSaved,
  HostCoverView,
  KitSaved,
  RecoveryArchive,
  OpenRequest,
  OtherHost,
  SetupList,
  SetupFinish,
  OwnerView,
  PairingUnavailable,
  PairingSources,
  PairingView,
  HostRow,
  PushHostView,
  PushView,
  IntakeView,
  RecoveryView,
  SettingsRestored,
  RevocationStanding,
  RevocationView,
  SettingsChoice,
  SettingsKeep,
  SettingsSyncView,
  SettingsView,
  ReviewOutcome,
  Settled,
  SessionStanding,
  SettingsPane,
  SetupHelper,
  SetupIdentity,
  StandingEvent,
  StillReaching,
  SyncServiceView,
  TerminalControl,
  TerminalAnchor,
  TerminalGrid,
  TerminalInput,
  TerminalLine,
  TerminalMove,
  TerminalNote,
  TerminalRoom,
  TerminalScreen,
  TerminalView,
  TerminalViewState,
  TerminalWheel,
  VoiceAllowed,
  VoiceAllowRequest,
  LaunchPress,
  PhoneShortcut,
  LaunchSurfaceReading,
  VoiceCallState,
  VoiceDelegationRow,
  VoiceEnded,
  VoiceFence,
  VoiceOwed,
  VoiceProblem,
  VoiceScope,
  VoiceScopeAction,
  VoiceStartRequest,
  VersionFit,
  Written
} from './port'
import { createConnectionFeed } from './connection-feed'
import {
  MAX_HANDED_BYTES,
  MAX_HANDED_BYTES_ANDROID,
  handedLength,
  receivedConnection,
  supersededRead,
  viewMoveArguments,
  viewSizeArguments
} from './port'
import { codeComplete } from '../pairing/words'
import { openedMode } from '../theme-init'
import { scriptedHostDrafts, type BindParams, type FakeHostDrafts } from './fake-host-drafts'
import { fakeRetryOf } from './fake-retry'
import { receivedFailure } from './tauri'
import { AGENT_DRAFT_ADD_ATTACHMENT_PARAMS, DRAFT_CREATE_PARAMS, decodeParams } from './fake-decode'
import { FakeChannelMessageStore } from './fake-channel-messages'
import { FakeDraftStore } from './fake-drafts'
import { FakeUploads } from './fake-uploads'
import { answeredState } from '../model/receipts'
import { SIGN_IN_AGAIN } from '../model/transfer-words'
import {
  ScriptedLaunchCommands,
  ScriptedLaunching,
  type InstalledLaunch,
  type LaunchScenario,
  type LinkState
} from './fake-launch'
import { EVERY_RIGHT, ScriptedRecords } from './fake-state'
import { ScriptedLinkItems, type FakeLinkItems } from './fake-link-items'
import { ScriptedQuestions, type FakeQuestions } from './fake-questions'
import { ScriptedRetained, type FakeRetained } from './fake-retained'
import { ScriptedSharing, type FakeSharing } from './fake-sharing'

const ENVIRONMENT = '3f1a2c40-11aa-4b2c-9d3e-000000000001'
const VOICE_SESSION = '6c5d4e30-33cc-4d4e-9f5a-000000000201'
const VOICE_GRANT = '5b4c3d20-44dd-4e5f-8a6b-000000000202'
const VOICE_NOW_MS = 1_763_000_000_000
const SESSION_MAIN = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const SESSION_BUILD = '8a7b6c50-22bb-4c3d-8e4f-000000000102'
const SESSION_OFFLINE = '8a7b6c50-22bb-4c3d-8e4f-000000000103'

/** The moment every timestamp in this host is measured from, so a run is reproducible. */
export const FAKE_NOW_MS = 1_763_000_000_000

/** What native code says when this host cannot be reached, unless a test gives other words. */
const UNREACHABLE = 'this host cannot be contacted right now'

/**
 * What native code says of an answer that the host gave and this application could not read: the
 * words hold nothing of the answer. A shape that this build does not know says so; any other failure
 * to read says only that the answer could not be read.
 */
const UNKNOWN_SHAPE_WORDS = "the host's answer holds something that this application does not know"
const UNREAD_WORDS = "the host's answer could not be read"

/**
 * A failure shaped the way a command's failure arrives: native code's, which this stand-in plays,
 * handed through the conversion the real commands go through.
 */
export class FakeHostError extends Error {
  constructor(
    readonly code: string,
    message: string,
    readonly user_action = 'nothing',
    readonly startAgainFor?: string,
    readonly versionFit?: VersionFit
  ) {
    super(message)
    this.name = 'FakeHostError'
  }

  /** The object a rejected command actually carries, which is data rather than an Error. */
  toPayload(): HostError {
    return receivedFailure({
      code: this.code,
      message: this.message,
      user_action: this.user_action,
      retry: fakeRetryOf(this.code),
      ...(this.startAgainFor === undefined ? {} : { start_again_for: this.startAgainFor }),
      ...(this.versionFit === undefined ? {} : { version_fit: this.versionFit })
    })
  }
}

/**
 * Refuses parameters that name anything but the fields a method's shape declares.
 *
 * The host reads every voice method's parameters strictly and refuses an unknown field, so a
 * scripted host that ignored one would let a page pass tests with a request no real host accepts.
 */
function requireFields(params: unknown, fields: readonly string[]): Record<string, unknown> {
  if (typeof params !== 'object' || params === null || Array.isArray(params)) {
    refuse('INVALID_ARGUMENT', 'The parameters are not an object.')
  }
  const named = params as Record<string, unknown>
  const unknown = Object.keys(named).find((key) => !fields.includes(key))
  if (unknown !== undefined) refuse('INVALID_ARGUMENT', `unknown field \`${unknown}\``)
  const missing = fields.find((key) => !(key in named))
  if (missing !== undefined) refuse('INVALID_ARGUMENT', `missing field \`${missing}\``)
  return named
}

/**
 * Native code names a mutation's subject the way the target requires: a session comes with its
 * epoch, and a subject that names one without the other is refused before anything is sent.
 */
function requireWholeSubject(subject: { readonly sessionId?: string; readonly sessionEpoch?: string }): void {
  if (subject.sessionId !== undefined && subject.sessionEpoch === undefined) {
    refuse('INVALID_ARGUMENT', 'a session is named with its epoch')
  }
}

function refuse(code: string, message: string): never {
  // A command's failure arrives as data rather than as an Error, because that is what crosses the
  // boundary from the native backend. A test that saw an Error here would be testing a shape the
  // application never receives.
  // eslint-disable-next-line @typescript-eslint/only-throw-error -- see above
  throw new FakeHostError(code, message).toPayload()
}

/**
 * What native code says to a request for a run of the checks that would take the file held while a
 * run is going (`refuse_a_file_for_a_run_going`).
 */
const RUN_GOING_WORDS =
  'A run of the checks is already going, so the file you chose has not been read. It stays ' +
  'chosen: run the checks again once that run ends.'

/**
 * What native code says when the pairing records could not be opened (`AppState::device`): what
 * does not work, the cause, and what to do. The cause is a real one: a phone's cache directory
 * that cannot be written, with its long path.
 */
const RECORDS_UNAVAILABLE_WORDS =
  'This device cannot pair with a host or use the hosts it is paired with, because its pairing ' +
  "records could not be opened. The cause: this device's boot could not be recorded: write the boot " +
  'record /var/mobile/Containers/Data/Application/6F1D2C0E-5B1A-4C57-9A3E-0D5E1B7C42AA/Library/Caches/' +
  'to.kala.reach/pairing-boot: No space left on device (os error 28). Close KalaReach and open it ' +
  'again to try once more.'

/**
 * What native code says when the pairing records are not open because the device is locked
 * (`AppState::device`): a phone that was started before its first unlock opens them when the person
 * unlocks it, so the words say that and ask for nothing else.
 */
const RECORDS_LOCKED_WORDS =
  'This device cannot pair with a host or use the hosts it is paired with yet, because it is ' +
  'locked. KalaReach opens its pairing records when you unlock it.'

function receipt(actionId: string, state: Receipt['state'], method: string): Receipt {
  return {
    accepted_deadline_ms: String(FAKE_NOW_MS + 60_000),
    action_id: actionId,
    actor_id: 'device-1',
    error: null,
    method,
    method_version: 1,
    payload_digest: 'f'.repeat(64),
    reason: null,
    revision: '1',
    state,
    updated_at_ms: String(FAKE_NOW_MS)
  }
}

let actionCounter = 0

/** The action identifiers this host has issued, so a test can name one in a later receipt. */
const issuedActions: string[] = []

/** The bounded thumbnail the host makes of an image: here a one-pixel PNG, as unpadded base64url. */
const ONE_PIXEL_PREVIEW: AttachmentHandle['preview'] = {
  source_format: 'png',
  source_width: '1',
  source_height: '1',
  width: '1',
  height: '1',
  thumbnail:
    'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg'
}

let transferCounter = 0

/** The most native code takes of a handed file: less on Android, where the file arrives as text. */
function handedBound(file: HandedFile): number {
  return 'base64' in file ? MAX_HANDED_BYTES_ANDROID : MAX_HANDED_BYTES
}

/** What native code says of a handed file over its bound, as `transfers.rs` writes it. */
function handedBoundWords(file: HandedFile): string {
  const mebibytes = handedBound(file) / (1024 * 1024)
  return `a pasted or picked file is at most ${String(mebibytes)} MiB${'base64' in file ? '' : '; drop a larger one on the window'}`
}

function nextTransferId(): string {
  transferCounter += 1
  return `99999999-9999-4999-8999-${String(transferCounter).padStart(12, '0')}`
}

function nextActionId(): string {
  actionCounter += 1
  const actionId = `00000000-0000-4000-8000-${String(actionCounter).padStart(12, '0')}`
  issuedActions.push(actionId)
  return actionId
}

/**
 * The account, as the backend reports it: where the device stands, its usage, and the sign-in the
 * page started, which a test settles with the view the attempt ended in. Nothing here opens a link:
 * the backend hands the ceremony to the system browser, and the page never sees the address.
 */
export interface FakeAccount {
  /** How many sign-ins the page asked for. */
  readonly signIns: number
  /** Sets where the device stands and tells the page, as the backend's event does. */
  set(view: AccountView): void
  /** Settles the sign-in that is waiting for the browser. */
  finishSignIn(view: AccountView): void
  /** Sets what a usage read answers. */
  setUsage(usage: UsageView): void
  /** Sets the managed services the application reports a client of. */
  setServices(lines: readonly ServiceLine[]): void
  /** Makes every read of the managed services fail from now on. */
  failServices(): void
  /** Holds every usage read from now on until the test answers it. */
  holdUsage(): void
  /** Answers the held usage read at `index`, counting from the first one held. */
  answerUsage(index: number, usage: UsageView): void
  /** How many times the page read the account's computers. */
  readonly machineReads: number
  /** The references the page asked to remove, in order. */
  readonly machineRemovals: readonly string[]
  /** Sets what a read of the account's computers answers. */
  setMachines(machines: MachinesView): void
  /** Makes every read of the account's computers fail from now on, as a rejected call. */
  failMachines(): void
  /** Holds every read of the account's computers from now on until the test answers it. */
  holdMachines(): void
  /** Answers the held read of the computers at `index`, counting from the first one held. */
  answerMachines(index: number, machines: MachinesView): void
  /** Sets what a remove of a listed computer answers. */
  setRemoval(removal: RemovalView): void
  /** Makes every remove fail from now on, as a rejected call. */
  failRemoval(): void
  /** Holds every remove from now on until the test answers it. */
  holdRemoval(): void
  /** Answers the held remove at `index`, counting from the first one held. */
  answerRemoval(index: number, removal: RemovalView): void
  /** Makes the next sign-outs fail the way the backend reports it: still signed in. */
  failSignOut(): void
  /** Deleting the account. */
  readonly deletion: FakeDeletion
}

/** What deleting the account would do, for an account with nothing owed and nothing owned. */
export const PLAIN_DELETION_PREVIEW: DeletionPreview = {
  address: 's***@example.com',
  warnings: [],
  deleted: [
    'sign_ins',
    'passkeys_and_address',
    'backup_records',
    'recovery_bundle',
    'relay_and_voice_ended',
    'payment_record',
    'organisation_memberships',
    'device_registrations'
  ],
  kept: [
    'billing_records',
    'relay_records',
    'call_records',
    'reasoning_records',
    'backup_index_rows',
    'organisation_records',
    'device_records',
    'recovery_copies',
    'other_services'
  ],
  unlisted: false,
  kept_records_years: 7,
  backup_file_days: 7,
  code_lifetime_minutes: 5
}

/**
 * The backend's deletion of the account, as a test scripts it. Each step answers what it was last
 * told to; a confirmation answers the next one queued, and a closed account is signed out before
 * the answer comes back, as the backend does it.
 */
export interface FakeDeletion {
  /** How many times the page asked what deleting would do. */
  readonly views: number
  /** How many codes the page asked for. */
  readonly codesSent: number
  /** Every confirmation, as the page made it. */
  readonly confirms: readonly { readonly code: string; readonly acknowledged: readonly string[] }[]
  /** How many times the page asked how the removal goes. */
  readonly statusReads: number
  /** Whether each of those asks said the page was following a deletion, in order. */
  readonly statusFollowing: readonly boolean[]
  /** How many times the page closed the step of a confirmation that had no answer. */
  readonly hides: number
  /** How many times the page said it had shown the result. */
  readonly resultsShown: number
  /** What reading what deleting would do answers. */
  answerView(answer: DeletionViewAnswer): void
  /** What asking for the code answers. */
  answerSendCode(answer: DeletionSendAnswer): void
  /** The answers the next confirmations give, in order; the last one repeats. */
  answerConfirm(...answers: readonly DeletionConfirmAnswer[]): void
  /** The answers the next looks at how the removal goes give, in order; the last one repeats. */
  answerStatus(...answers: readonly DeletionStatusAnswer[]): void
  /** What closing the step of a confirmation that has no answer answers. */
  answerHide(answer: DeletionStatusAnswer): void
  /** The next confirmation waits until the test releases it. */
  holdConfirm(): void
  /** Answers the confirmation that waits. */
  releaseConfirm(): void
  /** The next look at how the removal goes waits until the test releases it. */
  holdStatus(): void
  /** Answers the look that waits, with the answer it was given when it was asked. */
  releaseStatus(): void
}

/** What the host says of the sessions screens open, and what a test can make it say. */
export interface FakeStandings {
  /** Every open a screen asked for, in order, as it asked. */
  readonly opens: readonly OpenRequest[]
  /** Every opening a screen left, in order. */
  readonly leaves: readonly { readonly sessionId: string; readonly opening: string }[]
  /** Every call about a session, and the opening it carried. */
  readonly carried: readonly {
    readonly command: string
    readonly sessionId: string
    readonly opening: string | undefined
  }[]
  /**
   * What opens of `sessionId` answer from now on: a standing, or the host's refusal. Without it the
   * host opens the session as its owner does, with every right the connection holds.
   */
  answerOpens(
    sessionId: string,
    answer: SessionStanding | { readonly code: string; readonly message: string }
  ): void
  /**
   * Says a new standing for the newest opening of `sessionId`, as native code's event does. From
   * then on the host serves the opening's calls as the standing allows: an ended, closed or refused
   * opening is refused.
   */
  say(sessionId: string, standing: SessionStanding): void
  /** Says `standing` for the opening `opening`, which may be one that was replaced. */
  sayTo(sessionId: string, opening: string, standing: SessionStanding): void
  /** The newest opening's token for `sessionId`, if a screen holds one. */
  tokenOf(sessionId: string): string | undefined
}

/**
 * Recovery, as the backend reports it: where it stands and what stops the next step, and what the
 * page asked for. The seed, the locator and the kit's text are native code's, so nothing here holds
 * them.
 */
export interface FakeRecovery {
  /** How many times the page asked to turn recovery on. */
  readonly turnedOn: number
  /** How many times the page asked to settle a write that was not answered. */
  readonly settled: number
  /** How many times the page signed in again for recovery. */
  readonly signedInForRecovery: number
  /** The destinations the page asked to have the kit written to. */
  readonly kitsSaved: readonly string[]
  /** What the page asked when it asked to cover the host on this computer, in order. */
  readonly hostCovers: readonly { readonly replace: boolean }[]
  /** How many times the page asked to save the settings again. */
  readonly settingsResumed: number
  /** What the page asked when it asked to restore the settings, in order. */
  readonly restoresAsked: readonly { readonly fromFile: boolean }[]
  /** Sets what the backend answers to the next requests to restore the settings. */
  restoreAnswers(answer: SettingsRestored): void
  /** Sets what the backend answers to the next requests to cover the host. */
  coverHostAnswers(answer: HostCoverView): void
  /** The destinations the page asked to have the kit drawn as a QR code to. */
  readonly qrSaved: readonly string[]
  /**
   * Sets the archives the backend lists for an offline copy. A copy of an archive reports the
   * standing that the archive has when the copy is made, so a later call changes it.
   */
  setArchives(archives: readonly RecoveryArchive[]): void
  /** Makes the backend refuse the list of archives with these words, or answer it again with null. */
  refuseArchives(message: string | null): void
  /** What the page asked to have exported, in order. */
  readonly exportsMade: readonly { readonly path: string; readonly archive: string | null }[]
  /** Sets where recovery stands, as the backend would report it. */
  set(view: Partial<Omit<RecoveryView, 'sync_service'>>): void
  /**
   * Sets where recovery stands and tells the page, as the backend does when a step it ran by
   * itself ended: the page reads recovery again with no action of the person's.
   */
  changeByItself(view: Partial<Omit<RecoveryView, 'sync_service'>>): void
  /** Makes every read of recovery refuse with these words until it is given none. */
  failReads(message: string | null): void
  /**
   * Holds the answer of the next turn-on until the returned function is called, as a backend
   * does that is still talking to the service.
   */
  holdTurnOn(): () => void
  /**
   * Has the next turn-on write the bundle and get no answer: it refuses with `OUTCOME_UNKNOWN` and
   * these words, and recovery stands at `unsettled` from then on, as the backend leaves it.
   */
  loseNextTurnOn(message: string): void
  /**
   * Holds the answer of the next read of recovery until the returned function is called, as a
   * backend does that waits for another companion's step to end.
   */
  holdNextRead(): () => void
}

/**
 * The person's settings, as the backend reports them: the colour mode it keeps, where settings sync
 * stands, and what the page asked for.
 */
export interface FakeSettings {
  /** The colour modes the page asked to keep, in order. */
  readonly colourModesSet: readonly string[]
  /** What the page asked drafts sync to be, in order. */
  readonly draftsSetTo: readonly boolean[]
  /** What the page asked of the devices that share the settings, in order. */
  readonly devicesAsked: readonly string[]
  /** How many times the page asked to turn settings sync on. */
  readonly syncTurnedOn: number
  /** How many times the page asked sync to run now. */
  readonly syncRuns: number
  /**
   * Sets the settings as the backend would report them, and tells every listener, as it does when
   * another device's change was followed.
   */
  change(view: Partial<Omit<SettingsView, 'sync'>> & { readonly sync?: Partial<SettingsSyncView> }): void
  /** Makes every change of the colour mode fail as one does that could not be kept on disk. */
  failKeeping(message: string | null): void
  /** Sets the versions the person is asked to choose between, or none. */
  waitingForAChoice(choice: SettingsChoice | null): void
  /** The choices the page recorded, in order. */
  readonly kept: readonly SettingsKeep[]
}

/** The devices of the hosts this computer owns, and the revocations asked for, as the backend reports them. */
export interface FakeRevocation {
  /** What the page asked to revoke, as "host device", in order. */
  readonly asked: readonly string[]
  /** Sets what the backend reports of the hosts, as it does when it reads them again. */
  change(view: RevocationView): void
  /** Sets where one device's revocation stands, as the host's acknowledgement would. */
  stand(host: string, device: string, standing: RevocationStanding): void
  /** Makes every revocation fail with this code and these words, or stops that. */
  failWith(message: string | null, code?: string): void
  /**
   * Makes every revocation reach its host and then lose the reply, so that it fails with these
   * words though the request was sent, or stops that.
   */
  loseTheReply(message: string | null): void
  /**
   * Makes the next look at the hosts wait, answering with the view as it is when the look is made
   * and only once `release` is called: a host that is slow to answer.
   */
  holdNextView(): { release(): void }
  /** Makes the next revocation wait, as one does while the person is at the ceremony, until `release`. */
  holdNextRevocation(): { release(): void }
}

/** The sync service setting, as the backend reports it. */
export interface FakeSyncService {
  /**
   * Makes every change of the service fail as one does that could not be kept on disk, with these
   * words, until it is given none. An origin that is not one is still refused as such.
   */
  failKeeping(message: string | null): void
  /** Holds the answer of the next read of the setting until the returned function is called. */
  holdNextRead(): () => void
}

/** The desktops the fake host can stand on; macOS is where it starts. */
export type FakeDesktop = 'macos' | 'x11' | 'wayland' | 'windows'

/** The pictures the fake host lists for a session, and how it lists them. */
export interface FakeImageList {
  /** What the host lists for `sessionId`, newest first. */
  set(sessionId: string, images: readonly SessionImage[]): void
  /** How many images one page holds. A page holds two to begin with. */
  pageSize(count: number): void
  /** Refuses every read of the list in these words, until `lift`. */
  refuse(code: string, message: string): void
  /** Takes the refusal away. */
  lift(): void
  /** Answers every read as a host of a release that does not list the pictures does. */
  notServed(on: boolean): void
  /** The reads the host has been asked, in order. */
  readonly asked: readonly SessionImagesParams[]
}

/** What the fake host can be told to do before a test drives the interface. */
export interface FakeHostControls {
  /** The account. */
  readonly account: FakeAccount
  /** Recovery. */
  readonly recovery: FakeRecovery
  /** The person's settings. */
  readonly settings: FakeSettings
  /** The devices of the hosts this computer owns. */
  readonly revocation: FakeRevocation
  /** The pictures the host lists for each session. */
  readonly images: FakeImageList
  /** The sync service setting. */
  readonly syncService: FakeSyncService
  /** Pushes one event to every subscriber. */
  emit(event: HostEvent): void
  /**
   * Hands the page one node of a package's declarative presentation, on the host-event stream.
   *
   * No published method carries a package's document, so the conversation's own content is the
   * agent's snapshot and this is the one way a document node reaches a page.
   */
  appendNode(node: DocumentNode, sessionId?: string): void
  /** The records behind the published methods: each session's agent, attention and the rest. */
  readonly records: ScriptedRecords
  /** The questions the agents asked, and what can happen to them while a person decides. */
  readonly questions: FakeQuestions
  /** The quiet items that ask this phone to open a web address, and what the phone opened for them. */
  readonly linkItems: FakeLinkItems
  /** The grants the host holds, the attempts native code keeps, and what can happen to them. */
  readonly sharing: FakeSharing
  /** What has left the host and this computer's sync, and the person's and the service's part in deleting it. */
  readonly retained: FakeRetained
  /** The openings screens made of sessions, and what the host says of them. */
  readonly standings: FakeStandings
  /** The drafts this device keeps, which another window can write to. */
  readonly drafts: FakeDraftStore
  /** The messages this device kept apart from the drafts, and the records of sends under way. */
  readonly channelMessages: FakeChannelMessageStore
  /**
   * Moves the prompt on to a new generation, as the reader draws a new prompt: a button drawn at the
   * old one is disabled, and a launch that quotes it is refused.
   */
  changePromptGeneration(): void
  /**
   * What the host answers to a read of the launch surface: the state a view's own link would read,
   * following what the view does (the default); one of the states a worker was recorded in; or that
   * the host does not serve the read.
   */
  launchScenario(scenario: LaunchScenario): void
  /**
   * Has the computer's own window hold the session's input until a view of the phone takes it: a link that does not
   * control the program reads the input as held elsewhere, with a verified prompt or, where `verified` is false, with
   * one the reader has proved no fence for. The take ends the hold: after the phone gives control back nobody holds the
   * input, until this is called again. False has nobody hold it, which is the default.
   */
  computerHoldsInput(on: boolean, verified?: boolean): void
  /**
   * Has the session's own link read the input as held elsewhere while a view of the phone holds it and has not closed,
   * as the host does: the lease stands until the view's close ends, and a close that fails leaves it. False, the
   * default, has that link read the view's lease as free.
   */
  namesViewAsHolder(on: boolean): void
  /**
   * Has a view that holds the input read no verified prompt (the recorded answer for no fence, with the input held
   * here) until it is set false. Without it, the first reading after each take says so and the readings after it are
   * verified, as the reader answers for a moment after a take.
   */
  holdFence(on: boolean): void
  /** How many readings of the host said that a view holds the input and has no verified prompt. */
  readonly launchUnprovedReads: number
  /**
   * Has the host refuse every launch a view holding the input presses, as the reader does when it
   * could not hold the launch (`EDITOR_BUSY`) or could not say what became of it
   * (`OUTCOME_UNKNOWN`); null has it take them again.
   */
  refuseLaunches(code: string | null, message: string): void
  /** Offers the first `count` of the agents the host has a package for; null offers all of them. */
  offerAgents(count: number | null): void
  /** The launches the host installed, oldest first. */
  readonly launches: readonly InstalledLaunch[]
  /**
   * The launch commands the host saves: what it holds, what it answers to a read of the list, how
   * many reads it has had and every save and remove it was asked for.
   */
  readonly launchCommands: ScriptedLaunchCommands
  /**
   * Opens the pairing records the address said were not open, as native code does at the unlock of
   * a phone that was started before it: the page is told the pairing view it would have read.
   */
  openPairingRecords(): void
  /**
   * Says the pairing records are still not open at a try made after the start, and that the cause
   * is not the lock, as native code does at an unlock that does not open them: the page is told the
   * words that now stand where the pairing screen would be.
   */
  failPairingRecords(): void
  /**
   * Holds the answer to each read of the pairing view until the returned function is called. What
   * a read answers is what was true when it was asked.
   */
  holdPairingView(): () => void
  /**
   * Marks the host as unreachable, or reachable again, and says so as native code does. `reason`
   * is native code's words for the loss, which can be blank; without it, the host cannot be
   * contacted right now.
   */
  setConnected(connected: boolean, reason?: string): void
  /**
   * Sets how contact with the host in use stands, as native code does: a refusal is the host's own
   * words, and `null` leaves it to the connection (in contact while it is live, out of contact when
   * it is not). The change is told as a revision of its own.
   */
  setContact(contact: HostContact | null): void
  /**
   * Gives the result of an open of the host in use whose answer the host gave and this application
   * could not read, whole and in one revision, as native code says it: not connected, the reason in
   * native code's words, the contact `unread` and the fit. The fit stands in the contact and in the
   * state alike where the two releases differ and that explains the failure (`versionFit`), and in
   * neither otherwise. `null` ends it: the host is reached again and its contact is the
   * connection's own. A case for an open that could not be read uses this. It leaves the epoch where
   * it is, as `setUnreadContact` does: native code moves the epoch when a contact first becomes
   * unread, so a case for that sequence also calls `setInboxEpoch`.
   */
  setOpenUnread(unread: { readonly versionFit?: VersionFit } | null): void
  /**
   * Sets contact with the host in use as the host having answered a read in a way this application
   * could not read, as native code says it after a read on a live connection: the connection stays
   * live, and the state holds no fit (it rides only while no connection is held). The contact carries
   * the fit where the two releases differ and that explains it (`versionFit`), and none otherwise. A
   * case for a read that could not be read uses this, with the failure of that read. It leaves the
   * epoch where it is: native code moves the epoch when a contact first becomes unread, so a case for
   * that sequence also calls `setInboxEpoch`, and the page reads again under the new epoch.
   */
  setUnreadContact(versionFit?: VersionFit): void
  /**
   * Sets how the host in use's release compares with this application's in the connection's state,
   * as native code does after a try that failed in a way the difference explains, or `null` for none.
   * It is kept as given: native code says none while a connection is held, and a test may set it
   * over a live one, or beside a contact that says another fit, to see that the page ignores it. A
   * guard uses it, and so does the one case of an open that the host refused with the fit in the
   * state; every other case uses `setOpenUnread`.
   */
  setVersionFit(versionFit: VersionFit | null): void
  /**
   * Says which host a slow try is still trying to reach, as native code does a few seconds into a
   * try, or `null` when no try is slow. It is told as a revision of its own that moves nothing else,
   * and it is kept as given: native code sets it only while no connection is live, and a test may
   * set it over a live one to see that the page ignores it.
   */
  setStillReaching(reaching: StillReaching | null): void
  /**
   * Delivers `state` to everything listening to native code's raw events, as it is: its revision is
   * its own and nothing is recorded. Native code can tell a page a state twice, late, or after a
   * newer one, and this is how a test does the same.
   */
  tellConnection(state: ConnectionState): void
  /**
   * Has the next change of the connection's state be recorded and not told, as when the page misses
   * an event: the page learns of it from the replay.
   */
  loseNextConnectionEvent(): void
  /** Every state the connection went through that is still kept for a replay, oldest first. */
  connectionHistory(): readonly ConnectionState[]
  /** Deliver a platform pause, or repeat an older notification. */
  pauseShortcut(generation?: number): number
  readonly shortcutPresses: readonly (number | null)[]
  /**
   * The host withdrew the connection and the application replaced it with one the host admits: the
   * connection state counts one more replacement, and says so to everything listening.
   */
  replaceConnection(): void
  /**
   * Names the host the connection is to, as native code's state does: a paired host by its
   * reference, the host on this computer, or none. The state tells it as a revision of its own.
   * Once set, taking a host into use (`hostsUse`) names that host here and moves the epoch.
   */
  setHostInUse(host: HostLabel | null): void
  /** Sets the epoch the host in use's inbox is valid under, and tells it as a revision of its own. */
  setInboxEpoch(epoch: number): void
  /**
   * Holds back every change of the connection's state from now on, as native code does that has
   * made a change and not yet published it: the host answers reads as it is now, the page is told
   * nothing and a replay holds nothing newer than what it was told. Returns the function that
   * tells the page each held change, in order.
   */
  holdPublications(): () => void
  /**
   * Has the host fail every read of the connection's state with `words` until it is called with
   * null, as a host does that cannot say: the replay and the events go on as they were.
   */
  failConnectionReads(words: string | null): void
  /**
   * Has the next `count` reads of the inbox answer that the choice, the connection or the host's
   * record moved while the host was asked, as native code does: the failure carries no data.
   */
  supersedeNextInboxReads(count: number): void
  /** Has the host answer the inbox `items` at a time, so a read of it takes more than one page; null for as many as asked. */
  pageInboxBy(items: number | null): void
  /**
   * Has the connection go to another host, as choosing one does: the environment the connection
   * belongs to changes and is told, the host lists no sessions of the earlier one, and reads of its
   * sessions or of its environments are refused when `refuseSessionList` or `refuseEnvironmentList`
   * is set.
   */
  switchHost(
    environmentId: string,
    options?: { readonly refuseSessionList?: boolean; readonly refuseEnvironmentList?: boolean }
  ): void
  /** The actions the page released from the connection's book of unresolved ones, in order. */
  readonly releasedActions: readonly string[]
  /** The actions whose receipt the page asked the host for, in order. */
  readonly readActions: readonly string[]
  /** Fail one read of this prompt without changing its receipt or using a scripted answer. */
  failNextReceiptRead(actionId: string): void
  /**
   * Sets what the next reads of a receipt the worker holds say, in order: a receipt still with the
   * host reads `received`, `accepted` or `dispatching` until it settles, and then unknown.
   */
  readReceiptsAs(...states: readonly Receipt['state'][]): void
  /** How many releases the page has asked the connection for, taken, held or failed. */
  readonly releaseAttempts: number
  /** Holds the next release until the returned function is called, as a slow link does. */
  holdNextRelease(): () => void
  /**
   * Makes the next `count` releases fail before one is taken, as a link that cannot be reached does
   * (a failure that is worth trying again), or with the host's refusal `code` where one is named.
   */
  failReleases(count: number, code?: string): void
  /** Sets what the connection may do, and says so as native code does. */
  setRights(rights: readonly ActionRight[]): void
  /**
   * Takes this host's qualified shell packages away, so a managed creation is refused the way the
   * host refuses one it cannot qualify: with the reason, and never a stock shell in its place.
   */
  withoutQualifiedShell(): void
  /**
   * Changes the shell mode this host says it creates a session in when the request names none, and
   * the rung of its order that said so: the host's configuration, or the product default.
   */
  withDefaultShell(mode: SessionCreateParams['shell_mode'], source: 'host_configuration' | 'default'): void
  /**
   * Changes what the host answers to a session creation: `applied` makes the session; `refused` is a
   * receipt that refuses and says why; `unknown` is an answer that settles nothing; `window_failed`
   * makes the session and says that its terminal window did not open; `held` makes it only when
   * `answerHeldCreates` is called. `different_folder` reports a different start path. Every
   * creation records the original request.
   */
  withCreateAnswer(answer: 'applied' | 'refused' | 'unknown' | 'window_failed' | 'held' | 'different_folder'): void
  /** Makes the sessions of the held creations and answers them, as a host that was slow would. */
  answerHeldCreates(): void
  /** A held request returns a final result when released. */
  withCloseAnswer(answer: 'closing' | 'closed' | 'held'): void
  /** Closes the sessions of the held closes and answers them, as a host that was slow would. */
  answerHeldCloses(): void
  /** Every session creation the interface asked for, as it asked. */
  readonly sessionCreates: readonly SessionCreateParams[]
  /**
   * Changes what the host says one session is called and doing: any of the fields of the answer,
   * as a generated description being published, going stale or being pinned over would.
   */
  describe(sessionId: string, change: Partial<SessionDescribeResult>): void
  /** The sessions the interface asked the host to describe, in order. */
  readonly described: readonly string[]
  /**
   * Adds `count` sessions to the host's list, each in a directory of its own, so a list can be
   * longer than a screen.
   */
  addSessions(count: number): void
  /**
   * Adds one session to the host's list in which an agent works, as its own signals say, while no
   * agent is bound to it: the listing says `agent_busy`, and the session's worker holds no agent.
   * Answers the session's identifier.
   */
  addWorkingSession(): string
  /** A program takes the foreground in a created session, or returns it to the shell at a new prompt. */
  setForeground(sessionId: string, application: string | null): void
  /**
   * Adds one session to the host's list that holds a shell and no agent: nothing in the listing says that an
   * agent is in front of it or busy. Answers the session's identifier.
   */
  addShellSession(): string
  /**
   * Reaches the host as a paired device does: every read answers as before, and the host refuses
   * the two writes of description setup, which only its own socket may make.
   */
  reachAsPairedDevice(): void
  /**
   * The next read of the host's sessions fails for a reason that is not a refusal. The next read is
   * whichever of the page's readers asks first (the place's own list and the reader that counts
   * sessions both ask), so a case that must fail the place's own read uses `failSessionListsWith`.
   */
  failNextSessionList(message: string): void
  /**
   * From now on every read of the host's sessions fails for a reason that is not a refusal and that
   * no fit explains, whichever reader asks. Null ends it, and the reads answer as before.
   */
  failSessionListsWith(message: string | null): void
  /**
   * From now on every read of the host's sessions fails as an answer of a shape this build cannot
   * read, which the two versions explain: the failure carries the fit, as native code marks it. Null
   * ends it, and the reads answer as before.
   */
  failSessionListsByVersion(versionFit: VersionFit | null): void
  /** The next read of what this machine can do fails for a reason that is not a refusal. */
  failNextCapabilities(message: string): void
  /**
   * Reaches the host as a phone paired with it under the name `host`, holding `rights` (none by
   * default, as a guest does). The host tells what the phone is offered and holds, refuses the list
   * of sessions to a pairing with no view of one, and answers it an inbox with nothing in it.
   */
  reachAsPhone(options?: {
    readonly rights?: readonly ActionRight[]
    readonly host?: string
    /** Whether the host's grant answers to an organisation: what a phone keeps then belongs to the account. */
    readonly organisation?: boolean
  }): void
  /** Reaches the host on this computer: the window is no longer connected to a host it is paired with. */
  reachAsOwner(): void
  /**
   * Changes what description setup says, as the host would after something outside this device
   * changed it: its offer, its settings or how a fetch is going.
   */
  changeDescriptionSetup(change: Partial<DescriptionSetup>): void
  /** The settings the interface asked the host to change, in order, as it asked. */
  readonly descriptionConfigures: readonly DescriptionConfigureParams[]
  /** The fetches the interface asked the host to start or cancel, in order, as it asked. */
  readonly descriptionDownloads: readonly DescriptionDownloadParams[]
  /**
   * Holds every answer to `read` from now on, as a slow backend would, until the test answers it.
   * Each answer is what the host held when the read was made, a refusal included, so a test can
   * change the host while a read is on its way and answer reads in any order.
   */
  hold(read: HeldRead): HeldReads
  /**
   * Holds the answer to every composer send and every answer to a question from now on, as a host
   * does that has the request and has not answered it: the host has acted on each the moment it
   * arrives, and the page hears nothing until the test releases it.
   */
  holdMutation(): HeldMutations
  /**
   * Has the host answer every composer send from now on with a receipt that says it received the
   * action, as a host does that has the request and is still working on it, until the test settles
   * them: a read of each action's record says received until then, and applied after.
   */
  holdSendsAsReceived(): ReceivedSends
  /**
   * Has the host answer the next composer send, or interrupt, with only the action's identity, as
   * a host does that took the request and lost the receipt: nobody knows what became of the action.
   */
  leaveNextSendUnconfirmed(): void
  /**
   * Has the host answer the next approval of a package that confirms answers as a typed upstream
   * does that took it and cannot tell what became of it: the request is held as uncertain, and the
   * host's word is only the action's identity.
   */
  leaveNextApprovalUnconfirmed(): void
  /** How many composer sends the host has received, answered or held. */
  readonly submissions: number
  /** How many composer stops the host has received. */
  readonly interrupts: number
  /** Hands the window a set of dropped files. */
  dropFiles(files: readonly DroppedFile[]): void
  /** What the interface asked the platform to save, in order. */
  readonly savedExports: Written[]
  /** Every semantic archive the interface asked native code to write, as it asked. */
  readonly exportedArchives: readonly Parameters<HostPort['exportSemanticJson']>[0][]
  /** Every recording the interface asked native code to write, as it asked. */
  readonly exportedCasts: readonly Parameters<HostPort['exportAsciicast']>[0][]
  /** What the interface asked the platform to open, in order. */
  readonly openedLinks: string[]
  /** What the interface explicitly imported, in order. */
  readonly importedImages: string[]
  /** Holds every image import from now on until the returned function is called, as a slow link does. */
  holdImageImports(): () => void
  /** The files the interface sent to the host, in order. */
  readonly uploaded: string[]
  /**
   * What the application does with the files a phone sends as a paired device: the upload stays open
   * until a test moves it on, and the drafts are the device's own. See `FakeUploads`.
   */
  readonly pairedUploads: FakeUploads
  /** The prompts the interface sent, in order, as it sent them. */
  readonly promptParams: readonly AgentPromptParams[]
  /** The prompts the interface queued behind a turn, in order, as it queued them. */
  readonly queuedParams: readonly AgentPromptParams[]
  /** The drafts the host holds for files, and what the interface bound to them. */
  readonly hostDrafts: FakeHostDrafts
  /** The action identifiers this host has issued, in order. */
  readonly actions: string[]
  /**
   * Grants one capability's permission, the way a person granting it in System Settings would.
   *
   * The record's state changes, its evidence becomes a probe that performed the operation, and the
   * revision advances, because a record whose evidence changed under the old revision would let a
   * reader take a superseded answer for a current one.
   */
  grantPermission(capability: string): void
  /**
   * Where the disclosed checks stand on the host, as it would say after something outside this
   * device changed it: a run ending, the findings going stale, a run that found nothing. The
   * records are the ones the page is already shown.
   */
  setChecks(change: Partial<CapabilityChecks>): void
  /** The runs of the disclosed checks the interface asked for, in order, as it asked. */
  readonly checkRuns: readonly EnvironmentCapabilitiesParams[]
  /**
   * The name of the file each of those runs was sent to read, in the same order, or null for a run
   * that was sent none. A choice serves one run, as it does in the application.
   */
  readonly checkFiles: readonly (string | null)[]
  /**
   * What the platform's file dialog answers the next time the interface opens it: the name of the
   * file the person chose, or null for a dialog closed with no choice. It starts as a file named
   * `notes.txt`.
   */
  answerFileDialog(name: string | null): void
  /** Takes one capability's permission away again. */
  revokePermission(capability: string): void
  /**
   * Says whether a file was nominated for the read of an authorised file, as the host would find
   * it. One that was not leaves the check unstarted, and its record says so. A file is nominated
   * to begin with.
   */
  setFileNominated(nominated: boolean): void
  /** Makes this build's identity an unstable one, or a stable one again. */
  setIdentityStable(stable: boolean): void
  /** Names this build's application and the path it runs from, as a host with longer names would. */
  setIdentityNames(names: { readonly application_id?: string; readonly executable?: string }): void
  /**
   * Moves the host to another desktop: the platform setup reads, the desktop's own context and the
   * records for what it can do. macOS is where the host starts.
   */
  setDesktop(desktop: FakeDesktop): void
  /** The settings panes the interface asked the platform to open, in order. */
  readonly openedPanes: string[]
  /**
   * Marks the running call's control channel to the voice service as answering, or not.
   *
   * Separate from the host's own reachability on purpose: they are different connections, and
   * what depends on each has to fail separately (section 15 ¶10). Only the call's own state says
   * what the voice service is doing; a host read never does.
   */
  setVoiceBrokerReachable(reachable: boolean): void
  /**
   * Changes what a call started now would reach or do, as a grant change on the host would.
   *
   * A preparation read afterwards describes the new scope, and a start that names the old one is
   * refused, as the host refuses it.
   */
  changeVoiceScope(): void
  /** Sets what the standing voice grant permits, and the sessions it covers when they are given. */
  standingVoiceGrant(actions: readonly VoiceAction[], sessions?: readonly string[]): void
  /**
   * Makes a spoken request reach the host or not, as the device's build decides. With it, the
   * scope the person is shown offers the actions they may add to the default grant.
   */
  speechReachesTheHost(reaches: boolean): void
  /** Makes the next start answer `unavailable` with this reason, or clears that with null. */
  refuseVoiceStart(reason: string | null): void
  /** Has the host answer the next start with a typed `creation_unknown`, which the device keeps as a notice. */
  makeVoiceStartUnconfirmed(): void
  /**
   * Has the host hold this device for the earlier start `actionId`: a start that does not name it is
   * refused at the hold in the host's words, with that start offered for "Start again", and one
   * that names it is admitted and ends the hold.
   */
  holdTheDeviceForStart(actionId: string): void
  /**
   * Moves the managed rate on, as an operator deploying a new one does.
   *
   * A preparation read afterwards quotes the new rate, and a start that names the old version is
   * refused with the new one, as the service refuses it.
   */
  changeVoiceRate(version: string, minorUnitsPerSecond: string): void
  /**
   * What the managed service tells this host about its terms: published, published with the
   * operator's circuit breaker shut, or not read at all.
   */
  setVoiceTerms(state: VoiceTermsState): void
  /** Every start the page asked for, in order, as it asked for it. */
  readonly voiceStarts: VoiceStartRequest[]
  /** Puts the running call's microphone into one of the states a platform reports. */
  setVoiceCapture(state: string): void
  /**
   * Records one delegation the provider announced to the running call, as the call's owner does:
   * this version acts on none, so the row says so, and says whether the model was told. A call
   * that hands spoken requests to the host says another `state`, and a `cause` for some.
   */
  announceVoiceDelegation(
    delegationId: string,
    told?: boolean,
    outcome?: { readonly state: string; readonly cause?: string }
  ): void
  /**
   * Ends the running call without the page asking, as the notification's stop, a failed connection
   * or the voice service would: the call is gone, and `ended` is what it left.
   */
  endVoiceCall(ended?: Partial<VoiceEnded>): void
  /**
   * Starts a call that no screen asked for, as a screen that is loaded again finds one. It reaches
   * `sessionIds`, or the main session when none are named.
   */
  holdAVoiceCall(sessionIds?: readonly string[]): void
  /**
   * Makes the device busy setting a call up with no call to name yet, as it is while the
   * microphone question is asked or the host has not said whether it made the call. A stop that
   * names nothing begins the end, and the setup stays until `endVoiceCall` finishes it.
   */
  settingUpAVoiceCall(): void
  /**
   * Holds the answer to the next start, with the device busy making the call, until the returned
   * function is called: a host that is slow to say whether it made the call. A stop that names
   * nothing meanwhile begins the end. When the answer comes a start that was given up is refused
   * as a call given up before it began, and one that was not goes on as it would have.
   */
  holdVoiceStart(): () => void
  /** Sets what the voice service did about the call that last ended, once it has said. */
  settleVoiceBroker(broker: string): void
  /**
   * Says that a call that ended has still to say what the voice service did about it, with no
   * pending word in the record the screen holds: an earlier call's answer, after a later call
   * replaced its record.
   */
  finaliseVoice(finalising: boolean): void
  /** Sets whether the host the call belongs to is reached: `reachable` or `lost`. */
  setVoiceHost(host: 'reachable' | 'lost'): void
  /** Sets the problems the call met, which the screen shows on the call and after it. */
  setVoiceProblems(problems: readonly VoiceProblem[]): void
  /** Leaves something owed at the host, until the moment the call would have closed. */
  oweVoice(owed: Partial<VoiceOwed>): void
  /** Settles every revocation owed, as the device does when the host it owed it revokes the grant. */
  settleOwedVoice(): void
  /** Changes what the pairing screen shows, as native code would publish it. */
  setPairing(change: Partial<PairingView>): void
  /**
   * Holds every stop of the pairing screen from now on, as native code does while the owner of a
   * stop waits for an attempt to end. `answer` ends the hold and publishes the idle screen, as the
   * owner's reset does, and answers each held stop. `refuse` ends the hold and rejects each held
   * stop with `words`, and publishes nothing: a stop that was refused changed no screen.
   */
  holdStop(): { answer(): void; refuse(words: string): void }
  /** How many stops the pairing screen has asked native code for. */
  readonly stops: { count: number }
  /** Changes where notifications stand, as native code would publish it. */
  setPush(view: Omit<PushView, 'revision'>): void
  /** The references the person turned notifications on for, in order. */
  readonly pushEnabled: string[]
  /**
   * The registration each of those requests named as the one the person was shown with no known
   * outcome, in the same order: undefined for a request that named none.
   */
  readonly pushEnabledAfter: (string | undefined)[]
  /** The choices the person made about the text of the notifications, in order. */
  readonly pushPreviewChoices: { readonly reference: string; readonly on: boolean }[]
  /** How many times the page asked native code to look again at where notifications stand. */
  readonly pushLooks: { count: number }
  /** The screen the next tap on a notification will have opened the application on, or none. */
  routeNextTapTo(route: string | null): void
  /** How many times the page asked which screen a tap opened the application on. */
  readonly routeAsks: { count: number }
  /**
   * Sets what a visit to each paired host that is not in use finds of its inbox, as native code
   * would tell it. A host the pairing screen lists as in use is not visited, whatever is set.
   */
  setInboxHosts(hosts: readonly HostInbox[]): void
  /**
   * Sets how contact with each of the other hosts stands, as native code's state tells it, and
   * tells the page when that changes the state. A host not listed here holds no outcome.
   */
  setOtherHosts(others: readonly OtherHost[]): void
  /** The references the page asked to use as the host its commands go to, in order. */
  readonly usedHosts: string[]
  /** The references the person forgot, in order. */
  readonly forgottenHosts: string[]
  /**
   * Has the host refuse the voice preparation until the person has allowed voice, as a host that
   * holds no voice grant for this device does; allowing it lifts the refusal. `reason` is the
   * host's own words.
   */
  requireVoiceGrant(reason?: string): void
  /** Every allowance of voice the page asked for, as it asked. */
  readonly voiceAllows: VoiceAllowRequest[]
  /** Makes the next allowance of voice fail with `message`, as a host that refused it would. */
  failNextVoiceAllow(message: string): void
  /**
   * Has the next allowance of voice leave out `actions`, as a host does for actions this device's
   * own access to it does not include, and say so.
   */
  holdBackOnNextVoiceAllow(actions: readonly VoiceAction[]): void
  /** Has the next allowance of voice end without the host confirming it, as a lost answer does. */
  leaveNextVoiceAllowUnconfirmed(): void
  /**
   * Has the next allowance of voice, or the next end of a call, come back with the fence it owed
   * not yet held by the workers of `sessionIds`, as a host does while those workers have not
   * answered. `cut` workers more were affected and left out of the answer, as a host does when
   * more workers were affected than one answer carries.
   */
  leaveNextVoiceChangePendingAt(sessionIds: readonly string[], cut?: number): void
  /**
   * Has the next end of a call be answered with a barrier for its fence that the page's build
   * cannot read, as a host that has changed the barrier's shape does.
   */
  leaveNextVoiceStopFenceUnreadable(): void
  /**
   * Has the next allowance of voice be answered with no status for its fence that the page's build
   * can read, as a host older than the one that added it does.
   */
  leaveNextVoiceAllowFenceUnreadable(): void
  /** What the next intake from `source` finds. */
  setIntake(source: IntakeSource, result: IntakeView): void
  /**
   * The next intake from `source` waits, as a scanner the person has not closed does, until the
   * returned function is called.
   */
  holdIntake(source: IntakeSource): () => void
  /** The sources the page took an invitation in from, in order. */
  readonly intakes: IntakeSource[]
  /** How many times the page asked to open this application's page in the system's settings. */
  readonly settingsOpened: { count: number }
  /** Delivers the platform's Back to the page, as the framework does on Android. */
  pressBack(): void
  /** How many times the page asked the application to move to the background. */
  readonly appLeft: { count: number }
  /** What the system says of the camera from now on, which the page reads when it asks. */
  setCameraAccess(access: CameraAccess): void
  /** How many times the page asked what the system says of the camera. */
  readonly cameraAsked: { count: number }
  /** Whether the screen is being kept on. */
  readonly keptAwake: { on: boolean }
  /** The codes the page started pairing with, in order. */
  readonly startedCodes: string[]
  /** Attempts to pair with an invitation read from the clipboard, camera or photo. */
  readonly startedReads: { count: number }
  /** Service addresses submitted for validation, including refusals. */
  readonly requestedOrigins: string[]
  /**
   * Sets the confirmations the hosts ask for, as native code would publish them. The list of hosts
   * is read unless `hosts_known` says it is not.
   */
  setConfirmations(view: Omit<OwnerView, 'hosts_known'> & { readonly hosts_known?: boolean }): void
  /** What the next review answers. */
  setReviewOutcome(outcome: ReviewOutcome): void
  setSetup(list: SetupList, review: OwnerView, result: SetupFinish): void
  readonly setupCalls: string[]
  /** The references the page asked to review, in order. */
  readonly reviewed: string[]
  /**
   * Holds every listener the page registers from now on (the connection, host events, the
   * account, pairing, confirmations and dropped files), as the desktop shell's registration does
   * until it completes: nothing published meanwhile reaches it. Returns the function that completes
   * the registrations.
   */
  holdRegistrations(): () => void
  /**
   * Holds every visit to the other hosts' inboxes from now on, as a host that takes the connection
   * and answers nothing does until its bound. Returns the function that lets them answer.
   */
  holdInboxHosts(): () => void
  /**
   * Sets how the host presents raw terminal views opened from now on: directly, as a viewport for
   * `reason`, as a viewport with no reason (which is how a worker built before reasons reports every
   * viewport), or with null, not as a terminal at all. A view declares a terminal profile of its own,
   * which no host has qualified, so a host presents it as a viewport for that reason unless a test
   * says otherwise.
   */
  presentTerminal(presentation: TerminalPresentationMode | null, reason?: PresentationReason): void
  /**
   * Sets whether the program of the raw terminal views opened from now on reads the wheel: it
   * reports the mouse in an encoding a view writes (as it does unless a test says otherwise), not at
   * all, or in one a view does not write.
   */
  terminalWheel(wheel: TerminalWheel): void
  /**
   * Sets whether the raw terminal views opened from now on may go above the live screen: they may
   * unless a test says otherwise. A view that may not has no room up at the live top, as the host
   * sends it for a device that is not given the rows above: the window moves down its live screen
   * and back, and never into the history.
   */
  terminalRowsAbove(allowed: boolean): void
  /**
   * Holds the control requests of every raw terminal view opened from now on: a take waits, taking
   * control, until the test grants or refuses it on the view.
   */
  holdTerminalControl(): void
  /** Holds every raw terminal view opened from now on: nothing is published until the test says. */
  holdTerminalViews(): void
  /**
   * Holds the moves of every raw terminal view opened from now on: each is recorded and nothing is
   * published for it until the test says, as native code waits for the screen the host names.
   */
  holdTerminalMoves(): void
  /**
   * Holds the answer to every raw terminal view opened from now on until the returned function is
   * called, so the page holds no handle for a view that is still opening.
   */
  holdTerminalOpens(): () => void
  /** The raw terminal views the page has opened, oldest first. */
  readonly terminalViews: readonly FakeTerminalView[]
}

/**
 * One raw terminal view the page opened, as native code holds it: the test publishes its states.
 * Nothing is published once the page has closed it, as native code publishes nothing after a close.
 */
export interface FakeTerminalView {
  readonly sessionId: string
  /** The grid it opened at, then each one the page reported. */
  readonly grids: readonly TerminalGrid[]
  /** Whether the page has closed it. */
  readonly closed: boolean
  /** Whether it has ended, as a view whose session or control ended does: it shows nothing more. */
  readonly ended: boolean
  /** The summary it attached with. */
  readonly attachment: AttachmentSummary
  /** The place it was opened to restore, or null when it was opened with none. */
  readonly anchor: TerminalAnchor | null
  /** Every move the page made, in the order it made them. */
  readonly moves: readonly TerminalMove[]
  /** Every input the page sent that the view took, in the order it sent them. */
  readonly inputs: readonly TerminalInput[]
  /** Whether the view controls the program, as native code would say. */
  readonly control: TerminalControl
  /** How many reads of the launch surface the page made on this view's link. */
  readonly launchReads: number
  /** How many of them it made before the view had published its first state. */
  readonly launchReadsWhileOpening: number
  /** Grants the take in force, as the session would. */
  grantControl(): void
  /** Refuses the take in force, for `reason`, as the session would. */
  refuseControl(reason: string): void
  /**
   * Sets whether another connection holds the session's input. Each change moves the lease's epoch, so a
   * take that is only where the lease is free and read it before the change is refused as the host
   * refuses a stale epoch: grant it after the change and the host's refusal is what it answers.
   */
  anotherHolds(holds: boolean): void
  /**
   * Ends control as a refused write would: another view took it, or the program changed how it reads
   * keys, unless `reason` says otherwise.
   */
  loseControl(reason?: string): void
  /** Publishes that it attached, with no screen yet. */
  attach(): void
  /**
   * Publishes the session's screen at the view's newest grid and where its window now is, with any
   * of its fields replaced by those `screen` gives, as settling the page's moves up to `settled`
   * (the newest move the view has applied, unless the test says otherwise). The first screen of a
   * view opened with a place lands on it and ends the restore; `note` says that it did not: the
   * window is then at home for `unavailable` and at the oldest row for `gone`, and the pans made
   * while the restore waited are settled and not made. States carry the anchor of the window and
   * the place a return to the live screen leaves.
   */
  show(screen?: Partial<TerminalScreen>, settled?: number, note?: TerminalNote): void
  /** Publishes that it waits for a screen, as after the host's reset. */
  wait(settled?: number): void
  /**
   * Changes how the program reads the wheel on this view while it is open, as a program does that
   * starts or stops reporting the mouse: the screen it shows is published again with the change, and
   * every screen after it carries it.
   */
  readWheel(wheel: TerminalWheel): void
  /** Publishes that it ended, for `reason`. */
  end(reason: string): void
  /** Publishes `state` as it is, a malformed one included. */
  publish(state: TerminalViewState): void
  /**
   * Delivers `state` although the page has closed the view: a state native code published before
   * the close reached it, still on its way to the page.
   */
  deliverInFlight(state: TerminalViewState): void
}

/** A read, or a launch, the fake host can hold, named as the port names it. */
export type HeldRead =
  | 'connectionState'
  | 'ownerConfirmationReview'
  | 'accountStatus'
  | 'attentionRead'
  | 'sessionNumbers'
  | 'questionRead'
  | 'sessionRead'
  | 'launchSurface'
  | 'launchCommands'
  | 'launch'
  | 'openSession'
  | 'sessionAgents'
  | 'sessionConversation'
  | 'agentCapabilities'
  | 'agentSnapshot'
  | 'agentTerminalCommands'
  | 'approvalInspect'
  | 'historyPage'
  | 'sessionImages'
  | 'reviewRead'
  | 'sessionList'
  | 'sessionDescribe'
  | 'descriptionSetup'
  | 'hostInfo'
  | 'environmentList'
  | 'changesetRead'
  | 'privacyStatus'
  | 'pluginList'
  | 'catalogueList'
  | 'deviceList'
  | 'grantList'
  | 'voiceAllow'
  | 'voicePrepare'

/** The reads of one kind a test is holding. */
export interface HeldReads {
  /** How many reads have been held so far. */
  readonly count: number
  /**
   * Answers the read at `index`, counting from the first one held, with what it read. A read that
   * has not been made yet, or has been answered, is left alone.
   */
  answer(index: number): void
  /** Answers every read still held, oldest first, and holds no more. */
  release(): void
}

/** The sends of one kind a test is holding: the host has each, and has not answered it. */
export interface HeldMutations {
  /** How many sends, composer sends and answers to questions, have been held so far. */
  readonly count: number
  /** Answers every send still held, with what the host did with it, and holds no more. */
  release(): void
}

/** The sends a test holds as received: the host has each, and has not said it did it. */
export interface ReceivedSends {
  /** How many sends the host has answered as received so far. */
  readonly count: number
  /** Has the host say that it did each of them, and answer later sends as it does without a hold. */
  settle(): void
}

/** The shells a fake stock session can run. */
const STOCK_SHELLS: readonly LaunchShell[] = ['sh', 'zsh', 'bash', 'fish', 'powershell']

/** Where each of them lives on the fake host. */
const STOCK_SHELL_PATHS: Readonly<Record<LaunchShell, string>> = {
  sh: '/bin/sh',
  zsh: '/bin/zsh',
  bash: '/bin/bash',
  fish: '/opt/homebrew/bin/fish',
  powershell: '/usr/local/bin/pwsh'
}

/** Where an invitation is taken in from. */
export type IntakeSource = 'pasteboard' | 'camera' | 'photo'

/** The fake host, and the controls a test drives it with. */
export function fakeHost(
  options: {
    readonly drafts?: FakeDraftStore
    readonly channelMessages?: FakeChannelMessageStore
    readonly stockShell?: LaunchShell
  } = {}
): {
  port: HostPort
  controls: FakeHostControls
} {
  /**
   * The shell a stock session runs: the option, else what the address asks for
   * (`stock_shell=powershell`), else Zsh.
   */
  const stockShell: LaunchShell =
    options.stockShell ??
    ((): LaunchShell => {
      if (typeof window === 'undefined') return 'zsh'
      const asked = new URLSearchParams(window.location.search).get('stock_shell')
      return STOCK_SHELLS.find((shell) => shell === asked) ?? 'zsh'
    })()
  // The device's drafts outlive a host: a test that starts the application again hands the next
  // host the store the last one wrote to, as a device's disk would be.
  const drafts = options.drafts ?? new FakeDraftStore()
  const channelMessages = options.channelMessages ?? new FakeChannelMessageStore()
  let connected = true
  /** Native code's words for the loss of the connection, while it is lost. */
  let lostBecause = UNREACHABLE
  const launching = new ScriptedLaunching(refuse)
  const savedCommands = new ScriptedLaunchCommands(refuse)
  let pairing: PairingView = {
    origin: { origin: 'https://reach.kala.to', host: 'reach.kala.to', is_default: true },
    device_name: 'studio-mbp',
    state: { state: 'idle' },
    invitation: null,
    sources: ((): PairingSources => {
      // What the address asks this host to offer: `scan=camera`, `scan=photo` or `scan=both`.
      if (typeof window === 'undefined') return { camera: false, photo: false }
      const asked = new URLSearchParams(window.location.search).get('scan')
      return { camera: asked === 'camera' || asked === 'both', photo: asked === 'photo' || asked === 'both' }
    })(),
    // `paired=studio` has the phone paired with one host, so the screens a pairing makes appear.
    hosts: ((): HostRow[] => {
      if (typeof window === 'undefined') return []
      if (new URLSearchParams(window.location.search).get('paired') !== 'studio') return []
      return [
        {
          reference: 'studio-reference',
          in_use: true,
          name: 'studio',
          mark: '3fa9-1c07-b2e4-77ab',
          owner: false,
          authority: 'answer questions',
          grant_expires_at_ms: null,
          in_contact: true
        }
      ]
    })(),
    hosts_known: true,
    in_use_known: true,
    in_use_settled: true
  }
  /**
   * What the address asks this host to say about the pairing records: that they could not be opened
   * (`pairing_records=unavailable`) or that the device is locked and opens them at its unlock
   * (`pairing_records=locked`). Null when they are open.
   */
  let recordsNotOpen: string | null = ((): string | null => {
    if (typeof window === 'undefined') return null
    switch (new URLSearchParams(window.location.search).get('pairing_records')) {
      case 'unavailable':
        return RECORDS_UNAVAILABLE_WORDS
      case 'locked':
        return RECORDS_LOCKED_WORDS
      default:
        return null
    }
  })()
  /** Where notifications stand: a phone has them, and nothing is on until the person asks. */
  let push: PushView = ((): PushView => {
    // What the address asks this host to say of the one paired host's notifications: `push=on`,
    // `push=working`, `push=stopped` (the system's setting is off) or `push=unreachable`.
    const asked =
      typeof window === 'undefined' ? null : new URLSearchParams(window.location.search).get('push')
    const row = (state: PushHostView['state'], words: string, settings = false): PushView => ({
      available: true,
      hosts: [{ reference: 'studio-reference', state, words, settings, previews: true }],
      revision: 1
    })
    switch (asked) {
      case 'on':
        return row('on', '')
      case 'working':
        return row('working', 'Waiting for the notification service.')
      case 'stopped':
        return row(
          'needs_attention',
          'Notifications are off for this app. Turn them on in the system\u2019s settings, then come back to this screen.',
          true
        )
      case 'unreachable':
        return row(
          'needs_attention',
          'The notification service could not be reached. Try again in a moment.'
        )
      default:
        return { available: true, hosts: [], revision: 1 }
    }
  })()
  const pushEnabled: string[] = []
  const pushEnabledAfter: (string | undefined)[] = []
  const pushPreviewChoices: { reference: string; on: boolean }[] = []
  const pushLooks = { count: 0 }
  const pushListeners = new Set<(view: PushView) => void>()
  let routeNext: string | null = null
  const routeAsks = { count: 0 }
  /** Publishes where notifications stand, numbered as native code numbers the views it reads. */
  const publishPush = (view: Omit<PushView, 'revision'>) => {
    push = { ...view, revision: push.revision + 1 }
    for (const listener of pushListeners) listener(push)
  }
  /** While set, the pairing view's answers wait for it. */
  let pairingViewGate: Promise<void> | null = null
  const pairingListeners = new Set<(view: PairingView | PairingUnavailable) => void>()
  const publishPairing = (change: Partial<PairingView>) => {
    pairing = { ...pairing, ...change }
    for (const listener of pairingListeners) listener(pairing)
  }
  const NOTHING_TO_PASTE: IntakeView = {
    invitation: null,
    failure: 'nothing_to_paste',
    cleared: false,
    declined: false,
    cancelled: false
  }
  const intakeResults: Record<IntakeSource, IntakeView> = {
    pasteboard: NOTHING_TO_PASTE,
    camera: { ...NOTHING_TO_PASTE, failure: null, cancelled: true },
    photo: { ...NOTHING_TO_PASTE, failure: null, cancelled: true }
  }
  const intakes: IntakeSource[] = []
  const settingsOpened = { count: 0 }
  const appLeft = { count: 0 }
  const backListeners = new Set<() => void>()
  const stops = { count: 0 }
  /** While set, a stop waits here for `holdStop`'s answer or refusal. */
  let heldStops: { resolve: () => void; reject: (failure: unknown) => void }[] | null = null
  const cameraAccessNow: { access: CameraAccess } = { access: 'prompt' }
  const cameraAsked = { count: 0 }
  const keptAwake = { on: false }
  const intakeHolds = new Map<IntakeSource, Promise<void>>()
  const takeIn = (source: IntakeSource): Promise<IntakeView> => {
    intakes.push(source)
    const finish = (): IntakeView => {
      const result = intakeResults[source]
      if (result.invitation !== null) publishPairing({ invitation: result.invitation })
      return result
    }
    const held = intakeHolds.get(source)
    if (held === undefined) return Promise.resolve(finish())
    intakeHolds.delete(source)
    return held.then(finish)
  }
  const startedCodes: string[] = []
  const startedReads = { count: 0 }
  const requestedOrigins: string[] = []
  // As native code starts it: no visit has read the list of hosts yet, so the view says nothing of
  // what the hosts wait for until a test publishes one that does.
  let owner: OwnerView = { ceremony: 'touch_id', requests: [], hosts_known: false }
  let revocation: RevocationView = {
    ceremony: 'touch_id',
    feed_origin: 'reach.kala.to',
    mailbox: { last_read_ms: null, announcements: 0, stopped: null, alternatives: [] },
    hosts: [],
    hosts_known: true
  }
  const revocationAsked: string[] = []
  let revocationFailure: { readonly code: string; readonly message: string } | null = null
  let revocationHold: ((release: () => void) => void) | null = null
  let revocationReplyLost: string | null = null
  let revocationRevokeHold: ((release: () => void) => void) | null = null
  const ownerListeners = new Set<(view: OwnerView) => void>()
  const publishOwner = (next: OwnerView) => {
    owner = next
    for (const listener of ownerListeners) listener(owner)
  }
  let reviewOutcome: ReviewOutcome = 'confirmed'
  const setupCalls: string[] = []
  let setup: SetupList = { visit: 'empty', host_device_id: 'studio', environment_id: 'local', rows: [] }
  let setupReview: OwnerView = { ceremony: 'none', requests: [], hosts_known: false }
  let setupResult: SetupFinish = 'refused'
  const reviewed: string[] = []
  let registering: Promise<void> = Promise.resolve()
  /** Adds `listener` to `set` once registration completes, and resolves then with its stop. */
  const register = <T,>(
    set: Set<(value: T) => void>,
    listener: (value: T) => void
  ): Promise<() => void> =>
    registering.then(() => {
      set.add(listener)
      return () => {
        set.delete(listener)
      }
    })
  const listeners = new Set<(event: HostEvent) => void>()
  const dropListeners = new Set<(files: readonly DroppedFile[]) => void>()
  const savedExports: Written[] = []
  // The sessions created here, after the ones the host starts with, and what each creation asked.
  const created: SessionSummaryOf[] = []
  const sessionCreates: SessionCreateParams[] = []
  let createAnswer: 'applied' | 'refused' | 'unknown' | 'window_failed' | 'held' | 'different_folder' = 'applied'
  const heldCreates: (() => void)[] = []
  let closeAnswer: 'closing' | 'closed' | 'held' = 'closed'
  const heldCloses: (() => void)[] = []
  let qualifiedShell = true
  let defaultShell: NonNullable<HostInfoResult['default_shell_mode']> = {
    mode: 'managed',
    source: 'default'
  }
  // A session ID can appear on two computers. A held close belongs to the original computer.
  const endings = new Map<string, SessionCloseResult>()
  const sessionKey = (id: string) => {
    const { host, environment_id } = connectionBody()
    return JSON.stringify([host?.kind === 'paired' ? host.reference : null, environment_id, id])
  }
  const listed = (): SessionSummaryOf[] => [...sessions().sessions, ...created].map((row) => {
    const ending = endings.get(sessionKey(row.session_id))
    if (!ending) return row
    const summary = { ...row, state: ending.state, closure: ending.closure }
    if (ending.state === 'closed') {
      delete summary.application
      summary.application_state = null
      summary.root_process = null
      summary.attachment_count = '0'
    }
    return summary
  })
  /** The shell a session runs when it runs a stock one, or null for a managed session. */
  const stockShellOf = (sessionId: string): LaunchShell | null =>
    listed().some((each) => each.session_id === sessionId && each.shell_mode === 'native_compat')
      ? stockShell
      : null
  const exportedArchives: Parameters<HostPort['exportSemanticJson']>[0][] = []
  const exportedCasts: Parameters<HostPort['exportAsciicast']>[0][] = []
  const openedLinks: string[] = []
  const importedImages: string[] = []
  // Set while the host holds image imports: each import waits for it.
  let heldImports: Promise<void> | null = null
  const uploaded: string[] = []
  // How many presentation nodes the host has published.
  let presentation = 0
  // The host's records for every method whose shape the protocol publishes: each session's agent,
  // the attention inbox, review and change sets, sharing, packages and retained output. They are
  // written against the time the host starts, because a screen says how long ago each one was
  // against the time it reads them.
  const records = new ScriptedRecords({
    environment: ENVIRONMENT,
    sessions: { main: SESSION_MAIN, build: SESSION_BUILD, offline: SESSION_OFFLINE },
    nowMs: Date.now()
  })
  const questions = new ScriptedQuestions({
    environment: ENVIRONMENT,
    sessions: { main: SESSION_MAIN, build: SESSION_BUILD, offline: SESSION_OFFLINE },
    nowMs: Date.now()
  })
  const linkItems = new ScriptedLinkItems()
  const sharing = new ScriptedSharing(
    {
      environment: ENVIRONMENT,
      session: SESSION_MAIN,
      nowMs: Date.now(),
      issuer: 'e8e8e8e8-0000-4000-8000-000000000001'
    },
    () => records.deviceList({ include_revoked: true }).devices,
    (sessionId) => {
      // A session the host does not have is refused as the host refuses it.
      records.agentOf(sessionId)
    }
  )
  // What has left the host: the generation privacy mode stands at is the one the report says.
  const retained = new ScriptedRetained(
    FAKE_NOW_MS,
    () => 3,
    () => connected && !pairedDevice
  )
  /** The raw terminal views the page has opened, oldest first. */
  const terminalViews: FakeTerminalView[] = []
  let holdingTerminalViews = false
  let holdingTerminalMoves = false
  let terminalOpensAnswer: Promise<void> = Promise.resolve()
  let terminalPresentation: {
    readonly presentation: TerminalPresentationMode | null
    readonly reason: PresentationReason | undefined
  } = { presentation: 'viewport', reason: 'unqualified_terminal_profile' }
  let terminalWheel: TerminalWheel = 'reaches'
  let terminalRowsAbove = true
  let holdingTerminalControl = false
  const openedPanes: string[] = []
  let capabilityRevision = 4
  // The checks ran a while ago, in a session, and nothing has ended what they found.
  let checks: CapabilityChecks = {
    state: 'current',
    started_at_ms: '1700000000000',
    finished_at_ms: '1700000060000',
    session_id: '0f0f0f0f-0f0f-4f0f-8f0f-0f0f0f0f0f0f',
    failure: null
  }
  const checkRuns: EnvironmentCapabilitiesParams[] = []
  const checkFiles: (string | null)[] = []
  // The file the person chose, which the next run reads and uses up, and what the dialog answers.
  let chosenFile: string | null = null
  let dialogAnswer: string | null = 'notes.txt'
  let identityStable = true
  let identityNames: { readonly application_id?: string; readonly executable?: string } = {}
  let standingOn: FakeDesktop = 'macos'
  const granted = new Set<string>([
    'desktop.application_launch',
    'desktop.authorised_file_read',
    'desktop.display_server'
  ])
  let fileNominated = true

  const seed = voiceSeed()
  const voice: VoiceState = {
    call: null,
    delegations: [],
    host: 'reachable',
    settingUp: false,
    ending: false,
    ended: null,
    problems: [],
    owed: [],
    finalising: false,
    brokerReachable: seed.brokerReachable,
    startRefusal: null,
    startUnconfirmed: false,
    startHeldFor: null,
    rate: { ...VOICE_TERMS.rate },
    terms: seed.terms,
    scope: 1,
    startCapture: seed.capture
  }
  /** What the device owes when the voice service did not confirm that it closed a call. */
  const oweServiceClose = (): void => {
    voice.owed.push({
      kind: 'service_close',
      words: 'The voice service has not confirmed that it closed the call that Your Mac started.',
      action_id: null,
      voice_session_id: VOICE_SESSION,
      until_ms: Date.now() + 1_800_000,
      host_reference: 'a-host',
      host_name: 'Your Mac'
    })
  }
  /** What the device owes when it could not finish ending a call, as it records it. */
  const oweRevocation = (owed: Partial<VoiceOwed> = {}): void => {
    voice.owed.push({
      kind: 'revocation',
      words: 'The host did not confirm that it withdrew the grant.',
      action_id: null,
      voice_session_id: VOICE_SESSION,
      until_ms: Date.now() + 1_800_000,
      host_reference: 'a-host',
      host_name: 'Your Mac',
      ...owed
    })
  }
  const voiceStarts: VoiceStartRequest[] = []
  const voiceAllows: VoiceAllowRequest[] = []
  const usedHosts: string[] = []
  const forgottenHosts: string[] = []
  /** What a visit to each other paired host finds of its inbox, until a test sets another. */
  let inboxHosts: readonly HostInbox[] = []
  let otherHosts: readonly OtherHost[] = []
  let holdingInboxHosts: Promise<void> = Promise.resolve()
  /** The words the host refuses a preparation with while no voice grant stands, or none. */
  let voiceGrantMissing: string | null = null
  /** Whether a spoken request reaches the host, which decides what a person may add to the grant. */
  let speechReachesHost = false
  /** What the standing grant permits, which a preparation states and an allowance replaces. */
  let voiceStanding: VoiceAction[] = VOICE_SCOPE.statement.actions.map((action) => action)
  /** The sessions the standing grant covers, which a preparation answers with those it was asked about. */
  let voiceStandingSessions: string[] = [...VOICE_SCOPE.session_ids]
  let voiceAllowFailure: string | null = null
  let voiceHeldBack: readonly VoiceAction[] = []
  let voiceAllowUnconfirmed = false
  /** Whether the next end of a call is answered with a barrier this build cannot read. */
  let voiceStopFenceUnreadable = false
  /** The answer the next start waits for, until a test lets it go. */
  let heldStart: Promise<void> | null = null
  let allowFenceUnreadable = false
  /** The sessions whose workers the next voice change leaves pending, and how many it cuts. */
  let voiceFencePendingAt: { sessionIds: readonly string[]; cut: number } | null = null
  /** The barrier the next voice change carries: none, or workers that have not held. */
  const voiceBarrier = (): VoiceStopResult['barrier'] => {
    const pending = voiceFencePendingAt
    voiceFencePendingAt = null
    if (pending === null) return null
    return {
      authority_revision: '2',
      workers: pending.sessionIds.map((sessionId) => ({
        session_id: sessionId,
        state: 'pending' as const,
        acknowledged_revision: null,
        rejected_actions: [],
        rejected_actions_total: '0',
        possibly_executed: [],
        possibly_executed_total: '0',
        omitted_actions: '0',
        names_pending: '0',
        detail: 'the worker has not acknowledged the revision'
      })),
      workers_total: String(pending.sessionIds.length + pending.cut)
    }
  }

  let accountView: AccountView = { state: 'signed_out', outcome: null }
  let accountUsage: UsageView = { state: 'signed_out' }
  let accountServices: readonly ServiceLine[] = []
  let servicesFail = false
  let usageHeld = false
  const heldUsage: ((usage: UsageView) => void)[] = []
  // What a read of the account's computers answers once a test has set it; until then the answer
  // follows the account: an empty list for a signed-in view that may read it, no scope for a
  // signed-in view that may not (as a sign-in without the scope is answered), and signed out for
  // any other.
  let setMachinesView: MachinesView | null = null
  const accountMachines = (): MachinesView => {
    if (setMachinesView !== null) return setMachinesView
    if (accountView.state !== 'signed_in') return { state: 'signed_out' }
    return accountView.machines_readable
      ? { state: 'listed', generation: accountView.generation, rows: [] }
      : { state: 'no_scope' }
  }
  /** A remove that was answered `removed` takes the row out of what the next read gives. */
  const forgetRemoved = (reference: string, removal: RemovalView): RemovalView => {
    const current = accountMachines()
    if (removal.state === 'removed' && current.state === 'listed') {
      setMachinesView = { ...current, rows: current.rows.filter((row) => row.reference !== reference) }
    }
    return removal
  }
  let machineReads = 0
  let machinesFail = false
  let machinesHeld = false
  const heldMachines: ((machines: MachinesView) => void)[] = []
  let accountRemoval: RemovalView = { state: 'removed' }
  const machineRemovals: string[] = []
  let removalFails = false
  let removalHeld = false
  const heldRemovals: ((removal: RemovalView) => void)[] = []
  let signOutFails = false
  let signIns = 0
  let pendingSignIn: ((view: AccountView) => void) | null = null
  let deletionViews = 0
  let deletionCodes = 0
  let deletionStatusReads = 0
  const deletionStatusFollowing: boolean[] = []
  let deletionHides = 0
  let deletionResultsShown = 0
  const deletionConfirms: { readonly code: string; readonly acknowledged: readonly string[] }[] = []
  let deletionView: DeletionViewAnswer = { state: 'ready', preview: PLAIN_DELETION_PREVIEW }
  let deletionSend: DeletionSendAnswer = { state: 'sent' }
  let deletionStatusAnswers: readonly DeletionStatusAnswer[] = [{ state: 'none' }]
  // The next look's answer: each takes the first of what was given, and the last one repeats.
  const takeDeletionStatus = (): DeletionStatusAnswer => {
    const answer = deletionStatusAnswers[0] ?? ({ state: 'none' } as const)
    if (deletionStatusAnswers.length > 1) deletionStatusAnswers = deletionStatusAnswers.slice(1)
    return answer
  }
  let deletionHideAnswer: DeletionStatusAnswer = { state: 'none' }
  let deletionConfirmAnswers: readonly DeletionConfirmAnswer[] = [{ state: 'closed', finished: false }]
  let deletionConfirmHeld = false
  let releaseDeletionConfirm: (() => void) | null = null
  let deletionStatusHeld = false
  let releaseDeletionStatus: (() => void) | null = null
  const accountListeners = new Set<(view: AccountView) => void>()
  const setAccount = (view: AccountView) => {
    const before = uploadOwner()
    accountView = view
    if (uploadOwner() !== before) pairedUploads.invalidateReviews()
    for (const listener of accountListeners) listener(view)
  }
  const settleSignIn = (view: AccountView) => {
    const settle = pendingSignIn
    pendingSignIn = null
    settle?.(view)
  }

  let syncService: SyncServiceView = {
    origin: 'https://reach.kala.to',
    host: 'reach.kala.to',
    is_default: true
  }
  let recovery: Omit<RecoveryView, 'sync_service'> = { state: 'off', kept_at: null, blocker: null }
  let recoveryTurnOns = 0
  let recoverySettles = 0
  let settingsResumes = 0
  const restoresAsked: { readonly fromFile: boolean }[] = []
  let restoreAnswer: SettingsRestored = { state: 'cancelled' }
  let recoverySignIns = 0
  let recoveryReadFails: string | null = null
  let hostCoverAnswer: HostCoverView = {
    state: 'covered',
    kit_fingerprint: 'ABCD-EFGH',
    replaced: null,
    already: false
  }
  const hostCovers: { readonly replace: boolean }[] = []
  const qrSaved: string[] = []
  let archives: readonly RecoveryArchive[] = []
  const exportsMade: { readonly path: string; readonly archive: string | null }[] = []
  let archivesRefused: string | null = null
  let heldTurnOn: Promise<void> | null = null
  let lostTurnOn: string | null = null
  let heldRecoveryRead: Promise<void> | null = null
  let heldSyncServiceRead: Promise<void> | null = null
  let syncServiceKeepFails: string | null = null
  const kitsSaved: string[] = []
  const recoveryView = (): RecoveryView => ({ sync_service: syncService, ...recovery })

  let settings: SettingsView = {
    colour_mode: openedMode(),
    sync: {
      state: 'off',
      service: null,
      kept_at: null,
      outstanding: 0,
      conflicts: 0,
      paused: false,
      problem: null,
      drafts: { enabled: false, kept_here: [], problem: null, arrivals: 0 },
      devices: {
        can_confirm: true,
        out: false,
        waiting: false,
        members: [],
        candidates: [],
        held_out: [],
        offers: [],
        outcomes: [],
        hosts_not_asked: false
      }
    }
  }
  const colourModesSet: string[] = []
  const draftsSetTo: boolean[] = []
  const devicesAsked: string[] = []
  let choice: SettingsChoice | null = null
  const settingsKept: SettingsKeep[] = []
  let settingsSyncTurnOns = 0
  let settingsSyncRuns = 0
  let settingsKeepFails: string | null = null
  const settingsListeners = new Set<(view: SettingsView) => void>()
  const recoveryListeners = new Set<() => void>()
  const setSettings = (view: SettingsView) => {
    settings = view
    for (const listener of settingsListeners) listener(view)
  }
  /** The view with the service the settings would be kept at filled in. */
  const settingsOf = (): SettingsView => ({
    ...settings,
    sync: { ...settings.sync, service: settings.sync.service ?? syncService }
  })

  const requireConnection = () => {
    if (!connected) {
      refuse('RESOURCE_UNAVAILABLE', 'This host cannot be contacted right now.')
    }
  }

  /** Runs one command's work and answers with what it gave, or refuses as the command does. */
  const attempting = <T,>(work: () => T): Promise<T> => {
    try {
      return Promise.resolve(work())
    } catch (failure) {
      // eslint-disable-next-line @typescript-eslint/prefer-promise-reject-errors -- a command's failure crosses as data
      return Promise.reject(failure)
    }
  }

  const emit = (event: HostEvent) => {
    for (const listener of listeners) listener(event)
  }
  // What native code says, taken in the way the desktop port takes it in: a blank reason is none.
  // What the connection may do: the host's owner holds every right, unless a test says otherwise.
  let rights: readonly ActionRight[] = EVERY_RIGHT
  let hostEnvironment: string = ENVIRONMENT
  let anotherHost = false
  let sessionListRefused = false
  let attentionReadEmpty = false
  let sessionListFailure: string | null = null
  let sessionListsFailWith: string | null = null
  let sessionListVersionFit: VersionFit | null = null
  let capabilitiesFailure: string | null = null
  let environmentListRefused = false
  /** Whether the host is one this device is paired with, not the one on its own computer. */
  let pairedDevice = false
  let organisationHost = false
  /** How many times a connection the host withdrew has been replaced. */
  let replacements = 0
  /** The number of the installed connection: it moves at every connection installed, as native code's does. */
  let links = 1
  const hostDrafts = scriptedHostDrafts()
  /** How contact with the host in use stands when a test said so: otherwise the connection says. */
  let statedContact: HostContact | null = null
  /** How the release of the host in use fits this application's when a test said so; otherwise none. */
  let statedFit: VersionFit | null = null
  /** Which host a slow try is still trying to reach when a test said so: otherwise no try is slow. */
  let statedReaching: StillReaching | null = null
  /** The revision of the newest state, and how many states are kept for a replay. */
  let connectionRevision = 1
  let hostEpoch = 1
  let pairingEpoch = 1
  const KEPT_STATES = 256
  let loseNext = false
  /** The host the connection is to when a test named it; otherwise the pairing of the device says. */
  let namedHost: HostLabel | null | undefined
  /** The epoch of the host in use's inbox when a test set it; otherwise it is 1 for a paired device. */
  let namedEpoch: number | undefined
  /** Whether changes of the connection are kept from the page, and the newest revision it was told. */
  let publicationsHeld = false
  let toldThrough = 1
  /** When the host in use was last heard to stop answering, by this device's clock; null while it answers. */
  let lostAt: number | null = null
  /** How many reads of the inbox are still to be answered as superseded, and how many items a page holds. */
  let supersededInboxReads = 0
  let connectionReadFailure: string | null = null
  let inboxPageItems: number | null = null
  /** How long a loss lasts before it reaches its next level, as the host's rules say. */
  const ESCALATION_MS = 60_000
  /** Whether a paired host is listed by the pairing screen and is not the one in use. */
  const listedAsOther = (reference: string): boolean =>
    pairing.hosts.some((host) => host.reference === reference && !host.in_use)
  const connectionBody = (): Omit<ConnectionState, 'revision'> => ({
    connected,
    environment_id: connected ? hostEnvironment : null,
    reason: connected ? null : lostBecause,
    still_reaching: statedReaching,
    rights: connected ? rights : null,
    paired: connected && pairedDevice,
    organisation: connected && pairedDevice && organisationHost,
    replaced: replacements,
    link: links,
    host:
      namedHost !== undefined
        ? namedHost
        : pairedDevice
          ? { kind: 'paired', reference: 'studio-reference', name: 'Studio' }
          : { kind: 'local' },
    contact:
      statedContact ??
      (connected
        ? { state: 'in_contact' }
        : {
            state: 'out_of_contact',
            since_ms: lostAt ?? 0,
            escalates_at_ms: (lostAt ?? 0) + ESCALATION_MS
          }),
    ...(statedFit === null ? {} : { version_fit: statedFit }),
    inbox_epoch: namedEpoch ?? (pairedDevice ? 1 : 0),
    others: namedHost === undefined ? otherHosts : otherHosts.filter((each) => listedAsOther(each.reference))
  })
  const promptParams: AgentPromptParams[] = []
  const queuedParams: AgentPromptParams[] = []
  const uploadOwner = () => {
    if (!pairedDevice || !organisationHost) return undefined
    return accountView.state === 'signed_in' ? accountView.mark : null
  }
  const checkUploadMark = (mark: string | undefined) => {
    const owner = uploadOwner()
    if (owner !== undefined && (mark ?? null) !== owner) refuse('PERMISSION_DENIED', SIGN_IN_AGAIN)
  }
  const pairedUploads = new FakeUploads(
    (file) => {
      const name = file.name.split(/[\\/]/).pop()?.trim() || 'attachment'
      return {
        transfer_id: nextTransferId(),
        environment_id: ENVIRONMENT,
        byte_len: String(handedLength(file)),
        content_digest: 'b'.repeat(64),
        declared_media_type: /\.png$/i.test(name) ? 'image/png' : 'application/octet-stream',
        original_file_name: name,
        presented_as_image: /\.png$/i.test(name),
        session_id: null,
        preview: null,
        published_at_ms: '1',
        expires_at_ms: '2',
        submitted: false
      }
    },
    (failure) => refuse(failure.code, failure.message),
    uploadOwner
  )
  const connectionNow = (): ConnectionState =>
    receivedConnection({ ...connectionBody(), revision: connectionRevision })
  const connectionLog: ConnectionState[] = [connectionNow()]
  // The raw events: what native code tells the page, before the feed puts it in order.
  const connectionListeners = new Set<(state: ConnectionState) => void>()
  /** Tells everything listening what the connection is now, if it is not what was last told. */
  const publishConnection = (): void => {
    const last = connectionLog[connectionLog.length - 1]
    const unchanged = { ...receivedConnection({ ...connectionBody(), revision: 0 }) }
    // Nothing the page sees changed: native code takes no revision for it.
    if (last !== undefined && JSON.stringify({ ...last, revision: 0 }) === JSON.stringify(unchanged)) return
    connectionRevision += 1
    const state = connectionNow()
    const replaced = last.environment_id !== state.environment_id || last.host?.kind !== state.host?.kind ||
      (last.host?.kind === 'paired' && state.host?.kind === 'paired' && last.host.reference !== state.host.reference)
    if (replaced || last.link !== state.link || last.connected !== state.connected ||
        (last.contact.state === 'out_of_contact') !== (state.contact.state === 'out_of_contact')) {
      hostEpoch = connectionRevision
      pairingEpoch = connectionRevision
    } else if (last.rights?.includes('terminal.input') !== state.rights?.includes('terminal.input')) {
      pairingEpoch = connectionRevision
    }
    connectionLog.push(state)
    if (connectionLog.length > KEPT_STATES) connectionLog.shift()
    if (loseNext) {
      loseNext = false
      toldThrough = state.revision
      return
    }
    if (publicationsHeld) return
    toldThrough = state.revision
    for (const listener of connectionListeners) listener(state)
  }
  /** The newest state the page may be told: the host's own, or what was told before a hold. */
  const publishedState = (): ConnectionState =>
    publicationsHeld
      ? (connectionLog.find((state) => state.revision === toldThrough) ?? connectionNow())
      : connectionNow()
  /** What a read of the connection's state answers: the newest state the page may be told. */
  const publishedNow = (): ConnectionState => {
    if (connectionReadFailure !== null) refuse('PERMISSION_DENIED', connectionReadFailure)
    return publishedState()
  }
  const connectionSinceNow = (after: number): ConnectionSince => {
    const oldest = connectionLog[0]?.revision ?? connectionRevision
    const through = publicationsHeld ? toldThrough : connectionRevision
    if (after + 1 < oldest || after > through) {
      return { revision: through, states: [publishedState()], resync: true }
    }
    return {
      revision: through,
      states: connectionLog.filter((state) => state.revision > after && state.revision <= through),
      resync: false
    }
  }

  // The openings screens made: the newest of each session, what the host says of it, and what a
  // test scripted for the next opens.
  interface Opening {
    readonly token: string
    readonly grantId: string | null
    standing: SessionStanding
    revision: number
    epoch: number
    /** Whether a test chose the standing, so a change of the connection's rights leaves it alone. */
    readonly scripted: boolean
    /** Whether the host could not be reached when it was asked: it is asked again when it can. */
    waiting: boolean
  }
  const openings = new Map<string, Opening>()
  let nextOpeningEpoch = 0
  const eligible = (standing: SessionStanding) => standing.state === 'open' &&
    standing.includes_live_screen && standing.actions.includes('terminal.input')
  const contactOf = (sessionId: string, opening: string | undefined): string | undefined => {
    const record = opening === undefined ? undefined : openings.get(sessionId)
    if (!connected || statedContact?.state === 'out_of_contact') return undefined
    if (opening !== undefined && (record?.token !== opening || !eligible(record.standing))) return undefined
    const shared = record?.standing.state === 'open' && record.standing.via === 'share'
    if (!shared && !rights.includes('terminal.input')) return undefined
    const host = shared ? hostEpoch : pairingEpoch
    return String(record?.epoch ?? 0).padStart(8, '0') + '-0000-4000-8000-' + String(host).padStart(12, '0')
  }
  const withContact = (read: LaunchSurfaceReading, sessionId: string, opening: string | undefined): LaunchSurfaceReading => {
    const contact = contactOf(sessionId, opening)
    return read.state === 'served' && contact
      ? { ...read, contact, host_revision: connectionRevision, session_revision: openings.get(sessionId)?.revision ?? 0 }
      : read
  }
  const scriptedOpens = new Map<
    string,
    SessionStanding | { readonly code: string; readonly message: string }
  >()
  const opens: OpenRequest[] = []
  const leaves: { sessionId: string; opening: string }[] = []
  const carried: { command: string; sessionId: string; opening: string | undefined }[] = []
  const shortcutPresses: (number | null)[] = []
  const shortcutPauses = new Set<(generation: number) => void>()
  const standingListeners = new Set<(event: StandingEvent) => void>()
  /** Local owners have no grant. A paired device uses its pairing unless it names a share. */
  const defaultStanding = (grantId: string | null): SessionStanding => ({
    state: 'open',
    via: pairedDevice ? (grantId === null ? 'pairing' : 'share') : 'owner',
    grant_id: pairedDevice ? grantId ?? '5d0e2a40-77aa-4b2c-9d3e-000000000902' : '',
    actions: rights,
    includes_live_screen: true,
    history_from_ms: null,
    ends_at_ms: null
  })
  const tellStanding = (sessionId: string, opening: string, standing: SessionStanding) => {
    const record = openings.get(sessionId)
    if (record?.token === opening) {
      if (standing.state !== 'open') pairedUploads.invalidateReviews(sessionId)
      if (eligible(record.standing) !== eligible(standing)) record.epoch = ++nextOpeningEpoch
      record.standing = standing
      record.revision += 1
    }
    for (const listener of standingListeners) {
      listener({ session_id: sessionId, opening, standing, session_revision: record?.revision ?? 1 })
    }
  }
  /** What the host does with a call that names an opening: serves it, or refuses it as it does. */
  const checkOpening = (command: string, sessionId: string, opening: string | undefined) => {
    carried.push({ command, sessionId, opening })
    if (opening === undefined) return
    const held = openings.get(sessionId)
    // As the native side's `opened_link` does (`src-tauri/src/standing.rs`), which is the law: a token that is not the
    // session's current opening is stale; an open or a closed session is served; a reconnecting one has no link to
    // use now; an ended one is a share that has ended; a refused one answers with its own code and words; a
    // superseded one is stale.
    if (held?.token !== opening) {
      refuse(
        'STALE_SESSION',
        'This screen was replaced by another opening of the session. Go back and open it again.'
      )
    }
    const standing = held.standing
    switch (standing.state) {
      case 'open':
      case 'closed':
        return
      case 'reconnecting':
        return refuse('RESOURCE_UNAVAILABLE', 'Contact with this session was lost. It is being reached again.')
      case 'ended':
        return refuse('PERMISSION_DENIED', 'This share has ended.')
      case 'refused':
        return refuse(standing.code, standing.message)
      case 'superseded':
        return refuse('STALE_SESSION', 'This screen was replaced by another opening of the session.')
    }
  }

  /** The answers each held kind of read is waiting to give, in the order the reads were made. */
  const holds = new Map<HeldRead, (() => void)[]>()
  /** The composer sends the host has received, and the ones whose answer a test is holding. */
  let submissions = 0
  let interrupts = 0
  let heldSends: (() => void)[] | null = null
  let nextSendUnconfirmed = false
  let nextApprovalUnconfirmed = false
  /** Whether the host answers a composer send as received, and what a read of each such action says. */
  let holdingAsReceived = false
  const receivedActions = new Map<string, {
    session: string; draftId: string | null; method: string; state: Receipt['state']; owner: ReturnType<typeof uploadOwner>
  }>()
  const readActions: string[] = []
  /** What the next reads of a receipt the worker holds say, in order, before it reads unknown. */
  const scriptedReceiptStates: Receipt['state'][] = []
  let releaseAttempts = 0
  let unavailableReceipt: string | null = null
  let heldRelease: Promise<void> | null = null
  /** The actions the page released from the connection's book, in order. */
  const releasedActions: string[] = []
  /** How many of the next releases fail before one is taken. */
  let settleActionFails = 0
  let settleActionFailure = 'RESOURCE_UNAVAILABLE'
  const answeredWhenReleased = <T>(answer: T): Promise<T> => {
    const waiting = heldSends
    return waiting === null
      ? Promise.resolve(answer)
      : new Promise<T>((resolve) => {
          waiting.push(() => {
            resolve(answer)
          })
        })
  }
  /**
   * The answer to a composer send: the host's own, or, while a test holds sends as received, a
   * receipt that says the host has the action and has not done it.
   */
  type Prompt = Parameters<HostPort['composerSubmit']>[0] & { readonly localId?: string }
  const answerPrompt = (params: AgentPromptParams, queued: boolean, localId?: string) => {
    const session = params.target.subject.session_id
    const draftId = pairedDevice ? params.draft_id : null
    const lost = nextSendUnconfirmed
    nextSendUnconfirmed = false
    const pending = lost || holdingAsReceived
    const action = pending || draftId !== null ? nextActionId() : null
    const method = queued ? 'agent.prompt.queue' : 'agent.prompt.submit'
    const finish = !draftId || !action ? null
      : queued ? pairedUploads.capturePrompt(session, draftId, action, localId, method)
      : localId === undefined ? pairedUploads.capturePrompt(session, draftId, action)
      : pairedUploads.capturePrompt(session, draftId, action, localId)
    const outcome = draftId === null ? null : pairedUploads.takePromptOutcome()
    if (outcome === 'interrupted') {
      return answeredWhenReleased({ action_id: action, value: null, receipt: null, answer_lost: true })
    }
    if ((outcome === 'invalid' || outcome === 'channel') && draftId !== null && finish) {
      pairedUploads.recordRejectedPrompt(session, draftId)
      finish(false)
      const failure = receivedFailure({
        code: outcome === 'channel' ? 'UNSUPPORTED_CAPABILITY' : 'INVALID_ARGUMENT',
        message: outcome === 'channel'
          ? 'UNSUPPORTED_CAPABILITY: This channel accepts text only. It cannot send a draft or attachments.'
          : 'INVALID_ARGUMENT: the host could not complete this request (the request was refused); the detail is not sent to a paired device',
        retry: 'configuration_change',
        user_action: 'update'
      })
      // eslint-disable-next-line @typescript-eslint/prefer-promise-reject-errors -- native commands reject with data
      return Promise.reject(failure)
    }
    const refused = outcome === 'refused'
    let answer
    try {
      answer = refused ? { action_id: action, value: null, receipt: null, answer_lost: false } : records.prompt(params, queued)
    } catch (failure) {
      finish?.(false)
      throw failure
    }
    if (lost && draftId === null) return answeredWhenReleased({ ...answer, value: null, receipt: null })
    if (draftId !== null) pairedUploads.recordPrompt(draftId)
    if (action !== null) {
      const state = refused ? 'refused' : lost ? 'unknown' : pending ? 'received' : 'applied'
      receivedActions.set(action, { session, draftId, method, state, owner: uploadOwner() })
    }
    const reply = action === null ? answer : refused && !pending
      ? { ...answer, receipt: receipt(action, 'refused', method) }
      : pending
      ? { ...answer, receipt: lost ? null : receipt(action, 'received', method), action_id: action, value: null }
      : { ...answer, receipt: receipt(action, 'applied', method), action_id: action }
    return answeredWhenReleased(reply).then((result) => {
      const state = answeredState(result)
      if (!result.answer_lost && state === 'applied') finish?.(true)
      else if (state === 'refused' || state === 'rejected') finish?.(false)
      return result
    })
  }
  /**
   * Answers a read with what the host holds now: at once, or when the test answers it while it
   * holds this kind of read. A refusal is kept as the answer too, and arrives as a rejection then,
   * as a refusal from native code does.
   */
  /** What a host answers a request to list its sessions with. */
  const listSessions = (params: unknown): SessionListResult => {
    requireConnection()
    // A host holds the operation to the parameters it names, and refuses a call that leaves one
    // out: a screen that asks for fewer is one that no session list reaches.
    const given = (params ?? {}) as { environment_id?: unknown; include_closed?: unknown }
    if (!('environment_id' in given)) refuse('INVALID_ARGUMENT', 'missing field `environment_id`')
    if (typeof given.include_closed !== 'boolean') refuse('INVALID_ARGUMENT', 'missing field `include_closed`')
    if (sessionListFailure !== null) {
      const words = sessionListFailure
      sessionListFailure = null
      refuse('UPSTREAM_UNAVAILABLE', words)
    }
    if (sessionListsFailWith !== null) refuse('UPSTREAM_UNAVAILABLE', sessionListsFailWith)
    if (sessionListVersionFit !== null) {
      // An answer of a shape this build cannot read: native code's own words for it, the library's
      // own code and action, and the fit that native code attaches where the two versions explain it.
      // eslint-disable-next-line @typescript-eslint/only-throw-error -- see `refuse`
      throw new FakeHostError(
        'INVALID_ARGUMENT',
        UNKNOWN_SHAPE_WORDS,
        'update',
        undefined,
        sessionListVersionFit
      ).toPayload()
    }
    if (sessionListRefused) {
      refuse('PERMISSION_DENIED', 'This device may not list the sessions of this host.')
    }
    return { sessions: anotherHost ? [] : listed().filter((row) => given.include_closed || row.state !== 'closed') }
  }
  /** The key the owner reads under now: the host in use, its epoch and the connection's number. */
  const keyedNow = <T,>(value: T): Keyed<T> => {
    const body = connectionBody()
    const host: ReadKey['host'] =
      body.host === null
        ? null
        : body.host.kind === 'local'
          ? { kind: 'local' }
          : { kind: 'paired', reference: body.host.reference }
    return { key: { host, epoch: body.inbox_epoch, link: body.link }, value }
  }

  const reading = <T,>(read: HeldRead, answer: () => T): Promise<T> => {
    const waiting = holds.get(read)
    if (waiting === undefined) return Promise.resolve(answer())
    let settle: (resolve: (value: T) => void, reject: (reason: unknown) => void) => void
    try {
      const value = answer()
      settle = (resolve) => {
        resolve(value)
      }
    } catch (refusal: unknown) {
      settle = (_, reject) => {
        reject(refusal)
      }
    }
    return new Promise<T>((resolve, reject) => {
      waiting.push(() => {
        settle(resolve, reject)
      })
    })
  }

  // The pictures the host lists for each session, newest first, and how it lists them.
  const imageLists = new Map<string, readonly SessionImage[]>()
  const imageAsks: SessionImagesParams[] = []
  let imagePageSize = 2
  let imageRefusal: { readonly code: string; readonly message: string } | null = null
  let imagesNotServed = false
  const imageControls: FakeImageList = {
    set(sessionId, images) {
      imageLists.set(sessionId, images)
    },
    pageSize(count) {
      imagePageSize = count
    },
    refuse(code, message) {
      imageRefusal = { code, message }
    },
    lift() {
      imageRefusal = null
    },
    notServed(on) {
      imagesNotServed = on
    },
    asked: imageAsks
  }

  // What the host says each session is called, and what description setup says. A session the host
  // has said nothing about is called by its directory, as every host can.
  const describedAs = new Map<string, SessionDescribeResult>()
  const describedBy: string[] = []
  let descriptionSetup: DescriptionSetup = {
    offered: true,
    enabled: false,
    on_battery: false,
    profile_id: 'minicpm5-2b-q4-k-m',
    asset_bytes: '1561318368',
    sources: ['huggingface.co'],
    download: 'not_started',
    fetched_bytes: '0',
    failure: null,
    can_cancel: false,
    can_disable: true,
    needs_hosted_account: false,
    unavailable: null,
    state: 'resource_paused',
    paused: 'disabled'
  } as unknown as DescriptionSetup
  const descriptionConfigures: DescriptionConfigureParams[] = []
  const descriptionDownloads: DescriptionDownloadParams[] = []
  /**
   * Answers a description write with the setup as it now stands. The host's own local writes answer
   * with their result, not a receipt, and the action still has the identity it was submitted under.
   */
  const settledSetup = (): Promise<Settled<DescriptionSetup>> =>
    Promise.resolve({ receipt: null, action_id: nextActionId(), value: { ...descriptionSetup } })
  const requireOwner = () => {
    requireConnection()
    if (!rights.includes('host.manage')) {
      refuse('PERMISSION_DENIED', 'This device may not manage this host.')
    }
  }
  /** The saved launch commands change from the local connection only. */
  const requireLocalOwner = () => {
    requireOwner()
    if (pairedDevice) {
      refuse(
        'RESOURCE_UNAVAILABLE',
        'a change to the saved launch commands is not offered over a host this device is paired with'
      )
    }
  }
  /** The two writes of description setup are the host's own to make: a paired device is refused. */
  const requireLocalSocket = (change: 'a setting' | 'the download' | 'the checks') => {
    requireOwner()
    if (pairedDevice) {
      refuse(
        'PERMISSION_DENIED',
        `Session descriptions are set up at the host itself: ${change} is not changed from a paired device.`
      )
    }
  }

  /** What the host answers a start that is not held. */
  const answerStart = (request: VoiceStartRequest): ReturnType<HostPort['voiceStart']> => {
    // The host compares the preparation the start names with what the call would be bound to
    // now, before it asks the service for anything.
    if (request.prepared !== preparedFor(voice)) {
      return Promise.resolve({
        receipt: null,
        action_id: null,
        value: {
          outcome: {
            preparation_changed: {
              message:
                'What this call would reach, what it could do or the service that would carry it changed after it was shown, so nothing was started. Read it again before starting.'
            }
          }
        }
      })
    }
    // The service compares the version the start names with the rate it would charge now, and
    // refuses before anything is held when they differ.
    if (request.provider === 'managed' && request.expectedRateVersion !== voice.rate.version) {
      // The host's hold took this start, so the device drops the notices of the starts before it.
      voice.owed = voice.owed.filter((owed) => !owed.kind.startsWith('start_'))
      return Promise.resolve({
        receipt: null,
        action_id: null,
        value: {
          outcome: {
            rate_changed: {
              rate: { ...voice.rate },
              message:
                'The rate a call would run under now is not the one this request named, so nothing was started, held or charged. Show the rate this answer carries and ask again with its version to start under it.'
            }
          }
        }
      })
    }
    if (voice.terms === 'closed') {
      return Promise.resolve({
        receipt: null,
        action_id: null,
        value: {
          outcome: {
            unavailable: {
              reason: 'service_capacity',
              message: 'Managed voice is closed at the moment.',
              alternatives: [...VOICE_TERMS.alternatives]
            }
          }
        }
      })
    }
    if (voice.startUnconfirmed) {
      // As the device does: the start is kept as a notice, in the state read after the answer.
      voice.owed.push({
        kind: 'start_unconfirmed',
        words: 'The host could not confirm whether the voice service created this call.',
        action_id: 'a-start-unconfirmed',
        voice_session_id: null,
        until_ms: 18_446_744_073_709_552_000,
        host_reference: 'a-host',
        host_name: 'Your Mac'
      })
      return Promise.resolve({
        receipt: null,
        action_id: 'a-start-unconfirmed',
        value: {
          outcome: {
            creation_unknown: {
              attempt_id: 'attempt-1',
              message: 'The voice service may hold a call for this start.'
            }
          }
        }
      })
    }
    if (voice.startHeldFor !== null) {
      if (request.afterActionId !== voice.startHeldFor) {
        return refused(
          'DRAFT_CONFLICT',
          `Nothing was started. This host still holds an earlier voice start from this device (action ${voice.startHeldFor}).`,
          voice.startHeldFor
        )
      }
      voice.startHeldFor = null
    }
    if (voice.startRefusal) {
      return Promise.resolve({
        receipt: null,
        action_id: null,
        value: {
          outcome: {
            unavailable: {
              reason: voice.startRefusal,
              message: 'Managed voice cannot be started right now.',
              alternatives: ['Type to the session instead.']
            }
          }
        }
      })
    }
    const started = fakeVoiceSession(
      request.sessionIds,
      VOICE_NOW_MS + 1_800_000,
      request.provider === 'own_key'
    )
    voice.call = { session: started, capture: voice.startCapture, playing: true }
    voice.ended = null
    voice.delegations = []
    voice.host = 'reachable'
    return Promise.resolve({
      receipt: null,
      action_id: null,
      value: { outcome: { started: { session: started } } }
    })
  }

  // The one feed of the connection's state, over the raw events and the replay, as the desktop port's.
  const connectionFeed = createConnectionFeed({
    read: () => reading('connectionState', publishedNow),
    since: (after) => Promise.resolve(connectionSinceNow(after)),
    listen: (heard) => register(connectionListeners, heard)
  })

  const reviewOpening = (sessionId: string, subject: Parameters<HostPort['draftEnd']>[0]) => {
    const screen = openings.get(sessionId)
    return pairedDevice && subject.sessionId === sessionId && subject.sessionEpoch === '1' &&
      screen?.grantId === null && screen.standing.state === 'open' &&
      uploadOwner() !== null ? screen.epoch : 0
  }
  const port: HostPort = {
    connectionState: () => reading('connectionState', publishedNow),
    connectionSince: (after) => Promise.resolve(connectionSinceNow(after)),
    watchConnection: connectionFeed.watch,
    onConnection: connectionFeed.onChange,
    connectionLatest: connectionFeed.latest,

    openSession: (request) =>
      reading('openSession', () => {
        opens.push(request)
        const scripted = scriptedOpens.get(request.sessionId)
        if (scripted !== undefined && 'code' in scripted) refuse(scripted.code, scripted.message)
        // A host that cannot be reached does not refuse: the opening stands as `reconnecting` and
        // is taken up again when the host can be reached, as native code does.
        if (!connected) {
          const standing: SessionStanding = { state: 'reconnecting', reason: lostBecause, capacity: false }
          openings.set(request.sessionId, {
            token: request.opening,
            epoch: ++nextOpeningEpoch, revision: 0,
            grantId: request.grantId,
            standing,
            scripted: false,
            waiting: true
          })
          return standing
        }
        const standing: SessionStanding = scripted ?? defaultStanding(request.grantId)
        openings.set(request.sessionId, {
          token: request.opening,
          epoch: ++nextOpeningEpoch, revision: 0,
          grantId: request.grantId,
          standing,
          scripted: scripted !== undefined,
          waiting: false
        })
        return standing
      }),
    leaveSession: (sessionId, opening) => {
      leaves.push({ sessionId, opening })
      if (openings.get(sessionId)?.token === opening) openings.delete(sessionId)
      return Promise.resolve()
    },
    onStanding: (listener) => register(standingListeners, listener),
    onShortcutPause: (listener) => register(shortcutPauses, listener),

    environmentCapabilities: (params) => {
      requireConnection()
      if (capabilitiesFailure !== null) {
        const words = capabilitiesFailure
        capabilitiesFailure = null
        refuse('UPSTREAM_UNAVAILABLE', words)
      }
      const asked = (params as { environment_id?: string } | null)?.environment_id
      if (asked && asked !== ENVIRONMENT) {
        refuse('NOT_FOUND', 'This host does not own that environment.')
      }
      return Promise.resolve(
        capabilities(granted, capabilityRevision, checks, standingOn, fileNominated)
      )
    },

    environmentCapabilitiesCheck: (params) => {
      requireLocalSocket('the checks')
      if (params.environment_id !== ENVIRONMENT) {
        refuse('INVALID_ARGUMENT', 'This host does not own that environment.')
      }
      // As in the application, a request that would take the file held while a run is going is
      // refused before the file is taken, so the file stays held for the next run. A request with
      // no file held is answered with the run that is going.
      if (chosenFile !== null && checks.state === 'running') {
        return refused('PERMISSION_DENIED', RUN_GOING_WORDS)
      }
      checkRuns.push(params)
      checkFiles.push(chosenFile)
      chosenFile = null
      // A run already going is not started again; the answer says that it is going.
      if (checks.state !== 'running') {
        checks = {
          state: 'running',
          started_at_ms: String(Date.now()),
          finished_at_ms: null,
          session_id: checks.session_id,
          failure: null
        }
      }
      return Promise.resolve({ receipt: null, action_id: nextActionId(), value: { ...checks } })
    },

    chooseAuthorisedFile: () => {
      requireLocalSocket('the checks')
      if (dialogAnswer === null) return Promise.resolve(null)
      chosenFile = dialogAnswer
      return Promise.resolve({ name: dialogAnswer })
    },

    // As in the application, a run that is refused before it takes the choice leaves it held. The
    // scripted dialog answers at once, so it is never open when this is asked, and what is held
    // changes only by the page's own actions, which ask again themselves: nothing is published.
    heldAuthorisedFile: () =>
      Promise.resolve({
        dialog_open: false,
        file: chosenFile === null ? null : { name: chosenFile }
      }),
    onAuthorisedFileChanged: () => registering.then(() => () => undefined),

    setupIdentity: () =>
      Promise.resolve({
        ...setupIdentity(identityStable, connected, standingOn, pairedDevice),
        ...identityNames
      }),

    openSettingsPane: (pane) => {
      const found = SETTINGS_PANES.find((each) => each.id === pane)
      if (!found) {
        refuse('PERMISSION_DENIED', `${pane} is not a settings pane this application opens.`)
      }
      openedPanes.push(pane)
      return Promise.resolve(found)
    },

    hostInfo: () =>
      reading('hostInfo', () => {
        requireConnection()
        return { ...hostInfo(), default_shell_mode: defaultShell }
      }),
    environmentList: () =>
      reading('environmentList', () => {
        requireConnection()
        if (environmentListRefused) {
          refuse('PERMISSION_DENIED', 'This device may not list the environments of this host.')
        }
        return environments(hostEnvironment, anotherHost ? 'another host · Linux' : null)
      }),

    sessionList: (params) => reading('sessionList', () => listSessions(params)),
    sessionNumbers: () =>
      reading('sessionNumbers', () => keyedNow(listSessions({ environment_id: null, include_closed: false }))),
    sessionRead: (params) =>
      reading('sessionRead', () => {
        requireConnection()
        const sessionId = (params as { session_id?: string }).session_id ?? SESSION_MAIN
        const found = listed().find((session) => session.session_id === sessionId)
        if (!found) refuse('UNKNOWN_SESSION', 'That session is not on this host.')
        return { endpoint: null, session: found } as unknown as SessionReadResult
      }),
    sessionCreate: (params) => {
      requireConnection()
      sessionCreates.push(params)
      if (!rights.includes('session.create')) {
        refuse('PERMISSION_DENIED', 'This device may not create sessions on this host.')
      }
      if (params.environment_id !== ENVIRONMENT) {
        refuse('NOT_FOUND', 'This host does not own that environment.')
      }
      if (params.launch_profile.command_integrations.length > 0) {
        refuse('INVALID_ARGUMENT', 'A create request names no command integrations.')
      }
      // A managed session runs a qualified package or nothing: the host names what is missing and
      // never launches a stock shell in its place.
      if (params.shell_mode === 'managed' && !qualifiedShell) {
        refuse(
          'SHELL_INTEGRATION_UNSUPPORTED',
          'no qualified shell packages are installed; KR_SHELL_PACKAGES names none either'
        )
      }
      if (createAnswer === 'refused') {
        return Promise.resolve({
          receipt: {
            ...receipt(nextActionId(), 'refused', 'session.create'),
            error: {
              code: 'SESSION_LIMIT',
              diagnostic_id: null,
              message: 'This computer is at its limit of sessions.',
              retry: 'no_retry'
            }
          },
          action_id: null,
          value: null
        })
      }
      if (createAnswer === 'unknown') {
        return Promise.resolve({ receipt: null, action_id: nextActionId(), value: null })
      }
      const make = (): Settled<SessionCreateResult> => {
        const start = createAnswer === 'different_folder' ? { ...params, cwd: '/home/Studio member' } : params
        const summary = createdSession(start, created.length, stockShell)
        created.push(summary)
        records.startShell(summary.session_id)
        const result: SessionCreateResult = {
          deduplicated: false,
          endpoint: null,
          presentation_error:
            createAnswer === 'window_failed'
              ? {
                  code: 'DESKTOP_UNAVAILABLE',
                  diagnostic_id: null,
                  message: 'No desktop is open to show a terminal window.',
                  retry: 'no_retry'
                }
              : null,
          session: summary
        }
        return {
          receipt: null,
          action_id: null,
          answer_lost: false,
          value: result
        }
      }
      if (createAnswer === 'held') {
        return new Promise<ReturnType<typeof make>>((resolve) => {
          heldCreates.push(() => {
            resolve(make())
          })
        })
      }
      return Promise.resolve(make())
    },
    sessionClose: ({ session_id: sessionId }, subject, opening) => {
      requireConnection()
      checkOpening('sessionClose', sessionId, opening)
      // Over a computer this device is paired with, the host serves a close only on the link of the
      // session screen's own opening.
      if (pairedDevice && opening === undefined) {
        refuse(
          'INVALID_ARGUMENT',
          "over a host this device is paired with, this is asked from the session's own screen"
        )
      }
      const key = sessionKey(sessionId)
      const state = closeAnswer === 'closing' ? 'closing' : 'closed'
      const answered = (): { receipt: null; action_id: null; answer_lost: false; value: SessionCloseResult } => {
        const value: SessionCloseResult = {
          session_id: sessionId,
          state,
          durability: state === 'closed' ? 'durable' : 'volatile',
          closure:
            state === 'closing'
              ? null
              : {
                  session_id: sessionId,
                  session_epoch: subject.sessionEpoch ?? '1',
                  closed_at_ms: String(FAKE_NOW_MS),
                  durability: 'durable',
                  ownership_coverage: 'complete',
                  reason: 'close_requested',
                  root_exit_code: null,
                  root_signal: null,
                  surviving: [],
                  terminated: []
                }
        }
        endings.set(key, value)
        if (state === 'closed') {
          emit({
            stream_id: `session_state:${sessionId}`,
            sequence: '1',
            body: { kind: 'session_closed', session_id: sessionId }
          })
        }
        return { receipt: null, answer_lost: false, action_id: null, value }
      }
      if (closeAnswer === 'held') {
        return new Promise<ReturnType<typeof answered>>((resolve) => {
          heldCloses.push(() => {
            resolve(answered())
          })
        })
      }
      return Promise.resolve(answered())
    },

    sessionDescribe: (params) =>
      reading('sessionDescribe', () => {
        requireConnection()
        const sessionId = params.session_id
        const found = listed().find((session) => session.session_id === sessionId)
        if (!found) refuse('UNKNOWN_SESSION', 'That session is not on this host.')
        describedBy.push(sessionId)
        return (
          describedAs.get(sessionId) ?? {
            session_id: sessionId,
            title: metadataTitle(found),
            source: 'metadata',
            activity_text: null,
            freshness: 'none',
            provenance: null,
            queued_age_ms: null,
            last_success_ms: null,
            cadence_ms: '30000',
            state: descriptionSetup.state,
            paused: descriptionSetup.paused
          }
        )
      }),
    descriptionSetup: () =>
      reading('descriptionSetup', () => {
        requireOwner()
        return { ...descriptionSetup }
      }),
    descriptionConfigure: (params) => {
      requireLocalSocket('a setting')
      descriptionConfigures.push(params)
      const was = descriptionSetup.enabled
      const enabled = params.enabled ?? descriptionSetup.enabled
      descriptionSetup = {
        ...descriptionSetup,
        enabled,
        on_battery: params.on_battery ?? descriptionSetup.on_battery,
        // Turning descriptions off ends a fetch that is running, as the host does.
        ...(was && !enabled && descriptionSetup.download === 'running'
          ? { download: 'cancelled', fetched_bytes: '0', can_cancel: false }
          : {}),
        ...(enabled ? { paused: null } : { paused: 'disabled' })
      }
      return settledSetup()
    },
    descriptionDownload: (params) => {
      requireLocalSocket('the download')
      descriptionDownloads.push(params)
      if (params.action === 'start') {
        if (!descriptionSetup.offered) {
          refuse('RESOURCE_UNAVAILABLE', 'this host has no model to fetch')
        }
        if (descriptionSetup.download !== 'running' && descriptionSetup.download !== 'verified') {
          descriptionSetup = {
            ...descriptionSetup,
            download: 'running',
            fetched_bytes: '0',
            failure: null,
            can_cancel: true
          }
        }
      } else if (descriptionSetup.download === 'running') {
        descriptionSetup = {
          ...descriptionSetup,
          download: 'cancelled',
          fetched_bytes: '0',
          can_cancel: false
        }
      }
      return settledSetup()
    },
    // Read on the link every agent read uses, which never holds the session's input.
    launchSurface: (params, opening) =>
      reading('launchSurface', () => {
        requireConnection()
        const sessionId = (params as { session_id?: string } | null)?.session_id ?? ''
        checkOpening('launchSurface', sessionId, opening)
        if (opening === undefined && pairedDevice && !rights.includes('session.view')) {
          refuse('PERMISSION_DENIED', 'This pairing cannot view the session.')
        }
        if (!listed().some((session) => session.session_id === sessionId)) {
          refuse('UNKNOWN_SESSION', 'This session is not running on this computer.')
        }
        // A view of the session that holds the input and has not closed still holds it for this link.
        const viewHolds = terminalViews.some(
          (view) => view.sessionId === sessionId && !view.closed && !view.ended && view.control.state === 'controlling'
        )
        return withContact(launching.read(sessionId, false, stockShellOf(sessionId), undefined, viewHolds), sessionId, opening)
      }),

    // The host's own list, read on the connection for the host alone.
    launchCommands: () =>
      reading('launchCommands', () => {
        requireConnection()
        return savedCommands.read(rights.includes('host.manage'))
      }),
    // The two writes are the local owner's: a paired device is refused, as native code refuses it.
    launchCommandSave: (params) =>
      attempting(() => {
        requireLocalOwner()
        return { receipt: null, action_id: nextActionId(), value: savedCommands.save(params) }
      }),
    launchCommandRemove: (params) =>
      attempting(() => {
        requireLocalOwner()
        return { receipt: null, action_id: nextActionId(), value: savedCommands.remove(params) }
      }),

    // The agent's calls, as the session's own worker answers them.
    sessionAgents: (sessionId, opening) =>
      reading('sessionAgents', () => {
        requireConnection()
        if (!isSessionId(sessionId)) refuse('INVALID_ARGUMENT', 'that is not a session identifier')
        checkOpening('sessionAgents', sessionId, opening)
        return records.sessionAgents(sessionId)
      }),
    sessionConversation: (sessionId, opening) => {
      // A host that does not answer leaves the read pending: the page's own bound ends the wait.
      if (records.conversationSilent(sessionId)) return new Promise<never>(() => undefined)
      return reading('sessionConversation', () => {
        requireConnection()
        if (!isSessionId(sessionId)) refuse('INVALID_ARGUMENT', 'that is not a session identifier')
        checkOpening('sessionConversation', sessionId, opening)
        return records.conversationAnswer(sessionId)
      })
    },
    agentCapabilities: (params, opening) =>
      reading('agentCapabilities', () => {
        requireConnection()
        checkOpening('agentCapabilities', params.subject.session_id, opening)
        return records.capabilities(params)
      }),
    agentSnapshot: (params, opening) =>
      reading('agentSnapshot', () => {
        requireConnection()
        checkOpening('agentSnapshot', params.subject.session_id, opening)
        return records.snapshot(params)
      }),
    agentTerminalCommands: (params, opening) =>
      reading('agentTerminalCommands', () => {
        requireConnection()
        checkOpening('agentTerminalCommands', params.subject.session_id, opening)
        return records.terminalCommands(params)
      }),
    approvalInspect: (params, opening) =>
      reading('approvalInspect', () => {
        requireConnection()
        checkOpening('approvalInspect', params.subject.session_id, opening)
        return records.inspect(params)
      }),
    composerSubmit: ({ expected, localId, ...params }: Prompt, opening, _supersedes, mark) => {
      requireConnection()
      const session = params.target.subject.session_id
      checkOpening('composerSubmit', session, opening)
      if (params.draft_id !== null) {
        checkUploadMark(mark)
        pairedUploads.checkPrompt(session, params.draft_id, expected)
        if (localId !== undefined) pairedUploads.checkLocalId(session, localId)
      } else if (localId !== undefined) {
        refuse('INVALID_ARGUMENT', 'An inline prompt cannot name a draft revision.')
      }
      submissions += 1
      promptParams.push(params)
      return answerPrompt(params, false, localId)
    },
    composerQueue: ({ expected, localId, ...params }: Prompt, opening, mark) => {
      requireConnection()
      const session = params.target.subject.session_id
      checkOpening('composerQueue', session, opening)
      if (params.draft_id !== null) {
        checkUploadMark(mark)
        pairedUploads.checkPrompt(session, params.draft_id, expected)
        if (localId !== undefined) pairedUploads.checkLocalId(session, localId)
      } else if (localId !== undefined) {
        refuse('INVALID_ARGUMENT', 'An inline prompt cannot name a draft revision.')
      }
      submissions += 1
      queuedParams.push(params)
      return answerPrompt(params, true, localId)
    },
    composerSteer: (params, opening) => {
      requireConnection()
      const session = params.target.subject.session_id
      checkOpening('composerSteer', session, opening)
      const answer = records.steer(params)
      // The host answers its own result, unless a test holds sends as received: then the answer says
      // only that the host received the steer, as for a prompt, and a read of the action says so. The
      // stand-in's records have performed it already.
      if (!holdingAsReceived) return Promise.resolve(answer)
      const action = nextActionId()
      receivedActions.set(action, { session, draftId: null, method: 'agent.turn.steer', state: 'received', owner: uploadOwner() })
      return Promise.resolve({ ...answer, receipt: receipt(action, 'received', 'agent.turn.steer'), action_id: action, value: null })
    },
    composerInterrupt: (params, opening) => {
      requireConnection()
      checkOpening('composerInterrupt', params.target.subject.session_id, opening)
      interrupts += 1
      const answer = records.cancel(params)
      if (nextSendUnconfirmed) {
        nextSendUnconfirmed = false
        return Promise.resolve({ ...answer, receipt: null, value: null })
      }
      return Promise.resolve(answer)
    },
    approvalRespond: (params, opening) => {
      requireConnection()
      checkOpening('approvalRespond', params.target.subject.session_id, opening)
      const unconfirmed = nextApprovalUnconfirmed
      nextApprovalUnconfirmed = false
      return Promise.resolve(records.respond(params, unconfirmed))
    },
    pluginActionInvoke: (params, opening) => {
      requireConnection()
      checkOpening('pluginActionInvoke', params.target.subject.session_id, opening)
      return Promise.resolve({
        receipt: receipt(nextActionId(), 'applied', 'plugin.action.invoke'),
        action_id: null,
        value: { mutation: null, action: params.action }
      })
    },

    deviceDrafts: () => Promise.resolve(channelMessages.drafts(drafts)),
    deviceDraftSave: (request) => Promise.resolve(drafts.save(request)),
    deviceDraftRetarget: (request) => Promise.resolve(drafts.retarget(request)),
    deviceDraftDiscard: (request) => Promise.resolve(drafts.discard(request)),
    deviceDraftMarkRemoval: (request) => Promise.resolve(channelMessages.markRemoval(request, drafts)),
    deviceChannelMessages: (request) => Promise.resolve(channelMessages.list(request.withText)),
    deviceChannelMessageKeep: (request) => Promise.resolve(channelMessages.keep(request, drafts)),
    deviceChannelMessageRemove: (request) => Promise.resolve(channelMessages.remove(request)),
    deviceChannelHoldCreate: (request) => Promise.resolve(channelMessages.createHold(request)),
    deviceChannelHoldUpdate: (request) => Promise.resolve(channelMessages.updateHold(request)),
    deviceChannelHoldClear: (request) => Promise.resolve(channelMessages.clearHold(request)),
    deviceDraftsLedgerSetAside: () => Promise.resolve(channelMessages.setAside(drafts)),

    draftCreate: (params, subject, mark) => {
      requireConnection()
      checkUploadMark(mark)
      requireWholeSubject(subject)
      const read = decodeParams<{
        environment_id: string
        session_id: string | null
        application_instance_id: string | null
      }>(params, DRAFT_CREATE_PARAMS)
      if (read.environment_id !== hostEnvironment) {
        refuse('INVALID_ARGUMENT', 'This host owns another environment.')
      }
      // On a host this device is paired with a draft is made at the first bind, so this answers the
      // one the device keeps for the session.
      if (pairedDevice) {
        if (read.session_id === null) {
          refuse('INVALID_ARGUMENT', 'a draft on a paired host needs a session: open one first')
        }
        return Promise.resolve({
          receipt: null,
          action_id: null,
          value: pairedUploads.kept(read.session_id),
          answer_lost: false
        })
      }
      return Promise.resolve(hostDrafts.create(read.session_id, read.application_instance_id))
    },
    attachmentUpload: (path, subject) => {
      requireConnection()
      requireWholeSubject(subject)
      // What `upload.finish` also says of a handle, which the scripted uploads do not vary.
      const unpublished = { session_id: null, preview: null, published_at_ms: '1', expires_at_ms: '2', submitted: false }
      const name = path.split('/').pop() ?? path
      uploaded.push(path)
      const handle: AttachmentHandle = {
        transfer_id: nextTransferId(),
        environment_id: ENVIRONMENT,
        byte_len: '10',
        content_digest: 'a'.repeat(64),
        declared_media_type: 'image/png',
        original_file_name: name,
        presented_as_image: true,
        ...unpublished,
        preview: ONE_PIXEL_PREVIEW
      }
      hostDrafts.published(handle)
      return Promise.resolve(handle)
    },
    attachmentUploadBytes: (file, subject, transferKey, mark) => {
      requireConnection()
      checkUploadMark(mark)
      requireWholeSubject(subject)
      if (pairedDevice) {
        if (handedLength(file) > handedBound(file)) refuse('QUOTA_EXCEEDED', handedBoundWords(file))
        uploaded.push(file.name)
        return pairedUploads.send(file, subject.sessionId ?? null, transferKey ?? nextTransferId())
      }
      const unpublished = { session_id: null, preview: null, published_at_ms: '1', expires_at_ms: '2', submitted: false }
      if (handedLength(file) > handedBound(file)) refuse('QUOTA_EXCEEDED', handedBoundWords(file))
      // Native code keeps the last component of the name, as metadata.
      const name = file.name.split(/[\\/]/).pop()?.trim() || 'attachment'
      uploaded.push(name)
      const handle: AttachmentHandle = {
        transfer_id: nextTransferId(),
        environment_id: ENVIRONMENT,
        byte_len: String(handedLength(file)),
        content_digest: 'b'.repeat(64),
        declared_media_type: /\.png$/i.test(name) ? 'image/png' : 'application/octet-stream',
        original_file_name: name,
        presented_as_image: /\.png$/i.test(name),
        ...unpublished,
        preview: /\.png$/i.test(name) ? ONE_PIXEL_PREVIEW : null
      }
      hostDrafts.published(handle)
      return Promise.resolve(handle)
    },
    // The application answers both from what it holds, with no connection to the host.
    uploadsOpen: (mark) => {
      checkUploadMark(mark)
      return Promise.resolve(pairedUploads.open())
    },
    uploadCancel: (transferKey, mark) => {
      checkUploadMark(mark)
      return pairedUploads.cancel(transferKey)
    },
    draftRead: (subject, sessionId, { expected, opening }, mark) => {
      requireConnection()
      checkUploadMark(mark)
      requireWholeSubject(subject)
      checkOpening('draftRead', sessionId, opening)
      return Promise.resolve(pairedUploads.review(sessionId, expected, reviewOpening(sessionId, subject)))
    },
    draftEnd: (subject, sessionId, press, mark) => {
      const { expected, opening, localRelease }: typeof press & { readonly localRelease?: string } = press
      requireConnection()
      checkUploadMark(mark)
      requireWholeSubject(subject)
      checkOpening('draftEnd', sessionId, opening)
      pairedUploads.end(sessionId, expected, reviewOpening(sessionId, subject), nextActionId, localRelease)
      return Promise.resolve()
    },
    draftSetText: (subject, sessionId, { text, expected }, mark) => {
      requireConnection()
      checkUploadMark(mark)
      requireWholeSubject(subject)
      pairedUploads.checkPrompt(sessionId, expected.draftId, expected)
      return Promise.resolve(pairedUploads.setText(sessionId, text))
    },
    draftAddAttachment: (params, subject, mark) => {
      requireConnection()
      checkUploadMark(mark)
      requireWholeSubject(subject)
      if (pairedDevice) return Promise.resolve(pairedUploads.bind(params as Record<string, unknown>))
      // Native code reads the method's own parameters, the integration's contribution included,
      // before anything reaches a host.
      const read = decodeParams<BindParams>(params, AGENT_DRAFT_ADD_ATTACHMENT_PARAMS)
      return Promise.resolve(hostDrafts.bind(read))
    },

    actionRead: (params, opening, purpose) => {
      requireConnection()
      const paired = purpose === 'pairedDraft'
      const unverified = 'The receipt does not match the request.'
      if (paired && (!pairedDevice || params.session_id == null || uploadOwner() === null)) {
        refuse('OUTCOME_UNKNOWN', unverified)
      }
      checkOpening('actionRead', params.session_id ?? '', opening)
      // Over a host this device is paired with a receipt is read for a session, which the read
      // names; the link is the one the action was answered on, the opening's or the ambient one.
      if (pairedDevice && params.session_id == null) {
        refuse(
          'INVALID_ARGUMENT',
          'a receipt read on a host this device is paired with names the session the receipt belongs to'
        )
      }
      const received = receivedActions.get(params.action_id)
      let retired = false
      if (paired && params.session_id != null) {
        if (received && (received.owner !== uploadOwner() || received.session !== params.session_id)) {
          refuse('OUTCOME_UNKNOWN', unverified)
        }
        const proof = pairedUploads.delivery(params.session_id)
        const live = opening !== undefined && openings.get(params.session_id)?.standing.state === 'open'
        if (proof?.actionId !== params.action_id) {
          if (!live) refuse('OUTCOME_UNKNOWN', unverified)
          const failure = new FakeHostError('OUTCOME_UNKNOWN', unverified).toPayload()
          // eslint-disable-next-line @typescript-eslint/only-throw-error -- native failures are data
          throw { ...failure, noPairedProof: true }
        }
        retired = 'retired' in proof
        if ((retired && !live) || (received && (received.method !== proof.method || received.draftId !== proof.draftId))) {
          refuse('OUTCOME_UNKNOWN', unverified)
        }
      }
      readActions.push(params.action_id)
      if (received !== undefined) {
        if (params.session_id != null && params.session_id !== received.session) {
          return refuse('INVALID_ARGUMENT', 'The prompt belongs to another session.')
        }
        if (unavailableReceipt === params.action_id) {
          unavailableReceipt = null
          refuse('RESOURCE_UNAVAILABLE', 'This host cannot be contacted right now.')
        }
        const state = scriptedReceiptStates.shift() ?? received.state
        if (retired && state !== 'applied') refuse('OUTCOME_UNKNOWN', unverified)
        received.state = state
        if (paired && !retired && (state === 'applied' || state === 'refused' || state === 'rejected')) {
          pairedUploads.settlePrompt(received.session, params.action_id, state === 'applied')
        }
        return Promise.resolve({ receipt: receipt(params.action_id, state, received.method), result: null })
      }
      // The answers the host could not confirm are the only receipts the scripted host keeps, and
      // each reads unknown unless a test scripts what the next reads say before it does.
      if (records.holdsUnknownReceipt(params.action_id)) {
        return Promise.resolve({
          receipt: receipt(
            params.action_id,
            scriptedReceiptStates.shift() ?? 'unknown',
            'agent.approval.respond'
          ),
          result: null
        })
      }
      // The worker answers a read of an action it holds no receipt for as an invalid argument: the
      // protocol has no code for a missing record.
      return refuse('INVALID_ARGUMENT', `no receipt for action ${params.action_id}`)
    },
    settleAction: (params, opening) => {
      requireConnection()
      checkOpening('settleAction', params.session_id, opening)
      releaseAttempts += 1
      const waiting = heldRelease
      heldRelease = null
      if (waiting !== null) {
        return waiting.then(() => {
          releasedActions.push(params.action_id)
        })
      }
      if (settleActionFails > 0) {
        settleActionFails -= 1
        return refused(settleActionFailure, 'The release did not reach the session.')
      }
      releasedActions.push(params.action_id)
      return Promise.resolve()
    },
    sessionImages: (params, opening) =>
      reading('sessionImages', () => {
        requireConnection()
        checkOpening('sessionImages', params.session_id, opening)
        imageAsks.push(params)
        if (imagesNotServed) return { state: 'not_served' as const }
        if (imageRefusal !== null) refuse(imageRefusal.code, imageRefusal.message)
        if (!listed().some((session) => session.session_id === params.session_id)) {
          refuse('UNKNOWN_SESSION', 'This session is not running on this computer.')
        }
        const all = imageLists.get(params.session_id) ?? []
        const after = params.after
        const start =
          after === null ? 0 : all.findIndex((image) => image.handle.transfer_id === after.transfer_id) + 1
        const page = all.slice(start, start + imagePageSize)
        const last = page.at(-1)
        const next =
          last === undefined || start + imagePageSize >= all.length
            ? null
            : { sent_at_ms: last.sent_at_ms, transfer_id: last.handle.transfer_id }
        return { state: 'served' as const, list: { images: page, next } }
      }),
    historyPage: (params, opening) =>
      reading('historyPage', () => {
        requireConnection()
        checkOpening('historyPage', params.session_id, opening)
        return records.history(params)
      }),
    attentionRead: (params) =>
      reading('attentionRead', () => {
        requireConnection()
        // A device whose pairing holds no view of a session is answered an inbox with nothing in it.
        if (attentionReadEmpty) {
          return keyedNow({
            dropped: '0',
            gaps: [],
            items: [],
            more: false,
            quiet_hours: null,
            quiet_hours_provable: true,
            quiet_now: false
          })
        }
        if (supersededInboxReads > 0) {
          supersededInboxReads -= 1
          // eslint-disable-next-line @typescript-eslint/only-throw-error -- a superseded read fails as data, as a command's failure does
          throw supersededRead()
        }
        const asked = params as { readonly max_items?: unknown }
        const page =
          inboxPageItems === null
            ? params
            : { ...params, max_items: String(Math.min(Number(asked.max_items), inboxPageItems)) }
        const read = records.attentionRead(page)
        // A paired device is served the host's own words for an approval and no item text.
        return keyedNow(
          pairedDevice
            ? {
                ...read,
                items: read.items.map((item) =>
                  item.rule === 'attention.pending_approval' ? { ...item, summary: null } : item
                )
              }
            : read
        )
      }),
    attentionAcknowledge: (params) => {
      requireConnection()
      return Promise.resolve(records.attentionAcknowledge(params))
    },
    reviewRead: (params) =>
      reading('reviewRead', () => {
        requireConnection()
        return records.reviewRead(params)
      }),
    reviewAcknowledge: (params) => {
      requireConnection()
      return Promise.resolve(records.reviewAcknowledge(params))
    },
    questionRead: (params, opening) =>
      reading('questionRead', () => {
        // A question is read from the session's worker over its own link, not through the daemon.
        checkOpening('questionRead', params.session_id, opening)
        return questions.read(params)
      }),
    questionAnswer: (params, opening, acknowledged) => {
      checkOpening('questionAnswer', params.session_id, opening)
      return answeredWhenReleased(questions.answer(params, acknowledged))
    },
    questionKept: () => Promise.resolve(questions.kept()),
    questionSettle: (sessionId, opening) => {
      checkOpening('questionSettle', sessionId, opening)
      return Promise.resolve(questions.settle(sessionId))
    },
    questionSendKept: (which, opening) => {
      // The session is the kept answer's own, which the host finds.
      carried.push({ command: 'questionSendKept', sessionId: '', opening })
      return Promise.resolve(questions.sendKept(which))
    },
    questionDismissKept: (which) => Promise.resolve(questions.dismissKept(which)),
    linkItemView: (params, opening) => {
      checkOpening('linkItemView', params.session_id, opening)
      return Promise.resolve(linkItems.view(params))
    },
    linkItemOpen: (params, opening) => {
      checkOpening('linkItemOpen', params.session_id, opening)
      return Promise.resolve(linkItems.open(params))
    },
    linkItemDismiss: (params, opening) => {
      checkOpening('linkItemDismiss', params.session_id, opening)
      return Promise.resolve(linkItems.dismiss(params))
    },
    deviceList: (params) =>
      reading('deviceList', () => {
        requireConnection()
        return records.deviceList(params)
      }),
    // What an invitation would carry is native code's own reading of the protocol's table, and it
    // reaches no host.
    grantNotices: (selection) => Promise.resolve(records.grantNotices(selection)),
    sessionScreenPreview: (params) => {
      requireConnection()
      return attempting(() => sharing.sessionScreenPreview(params))
    },
    grantCreate: (params) => {
      requireConnection()
      return attempting(() => sharing.grantCreate(params))
    },
    grantList: (params) =>
      reading('grantList', () => {
        requireConnection()
        return sharing.grantList(params)
      }),
    grantRevoke: (params) => {
      requireConnection()
      return attempting(() => sharing.grantRevoke(params))
    },
    grantRedeem: (params) => {
      requireConnection()
      return attempting(() => sharing.grantRedeem(params))
    },
    grantHeld: () => {
      requireConnection()
      return attempting(() => sharing.grantHeld())
    },
    transferAsk: (params, subject) => {
      requireConnection()
      return attempting(() => sharing.transferAsk(params, subject))
    },
    transferAnswered: (reference) => {
      requireConnection()
      return attempting(() => sharing.transferAnswered(reference))
    },
    transferFinish: async (reference) => {
      requireConnection()
      return await sharing.transferFinish(reference)
    },
    transferCancel: (reference) => {
      requireConnection()
      return attempting(() => {
        sharing.transferCancel(reference)
      })
    },
    attemptsList: () => {
      requireConnection()
      return attempting(() => sharing.attemptsList())
    },
    attemptAsk: (actionId) => {
      requireConnection()
      return attempting(() => sharing.attemptAsk(actionId))
    },
    attemptSetHidden: (actionId, hidden) => {
      requireConnection()
      return attempting(() => sharing.attemptSetHidden(actionId, hidden))
    },
    attemptRemove: (actionId) => {
      requireConnection()
      return attempting(() => {
        sharing.attemptRemove(actionId)
      })
    },

    pluginList: (params) =>
      reading('pluginList', () => {
        requireConnection()
        return records.pluginList(params)
      }),
    catalogueList: (params) =>
      reading('catalogueList', () => {
        requireConnection()
        return records.catalogueList(params)
      }),

    changesetRead: (params) =>
      reading('changesetRead', () => {
        requireConnection()
        return records.changesetRead(params)
      }),

    privacyStatus: () =>
      reading('privacyStatus', () => {
        requireConnection()
        return retained.report()
      }),
    retainedSyncCopies: () => attempting(() => retained.syncCopies()),
    retainedSavedSettings: () => attempting(() => retained.savedSettings()),
    retainedDeleteAsk: (reference) => retained.ask(reference),
    retainedDeleteFinish: (token) => retained.finish(token),
    retainedDeleteCancel: (token) => {
      retained.cancel(token)
      return Promise.resolve()
    },

    // The command the page's port sends, read as native code reads it: its arguments decoded in
    // order, then the session identifier parsed and the size checked, or nothing opens.
    openTerminalView: (sessionId, grid, listener, opening, anchor) => {
      const args = { sessionId, ...viewSizeArguments(grid) }
      const undecoded = undecodable('terminal_view_open', args, [
        ['sessionId', aString],
        ['columns', anInteger(U64)],
        ['rows', anInteger(U64)]
      ])
      if (undecoded !== null) return undecoded
      if (!isSessionId(sessionId)) return refused('INVALID_ARGUMENT', 'that is not a session identifier')
      try {
        checkOpening('openTerminalView', sessionId, opening)
      } catch (refusal: unknown) {
        // eslint-disable-next-line @typescript-eslint/prefer-promise-reject-errors -- a refusal is the data native code rejects with, never an Error
        return Promise.reject(refusal)
      }
      const refusal = sizeRefusal(args.columns, args.rows)
      if (refusal !== null) return refused('INVALID_ARGUMENT', refusal)
      const size = { columns: args.columns, rows: args.rows }
      // What this view's own link keeps for the host: whether the view took the input and no reading has answered the take.
      const link: LinkState = { unproved: false }
      const view = fakeTerminalView(
        sessionId,
        size,
        listener,
        terminalPresentation,
        {
          holdingMoves: holdingTerminalMoves,
          holdingControl: holdingTerminalControl,
          wheel: terminalWheel,
          rowsAbove: terminalRowsAbove
        },
        {
          foreground: () => launching.phoneForeground,
          contact: () => contactOf(sessionId, opening),
          // Read and pressed on the view's own link, which is the one that can hold the input.
          read: (controls) =>
            reading('launchSurface', () => {
              requireConnection()
              return withContact(launching.read(sessionId, controls, stockShellOf(sessionId), link), sessionId, opening)
            }),
          // The view's lease was granted: the host takes the input from the computer and answers the take once.
          took: () => {
            launching.took(link)
          },
          // The host acts on a launch when it arrives; a held one is answered later.
          press: (controls, press) =>
            new Promise<ShellLaunchResult>((resolve) => {
              resolve(
                reading('launch', () => {
                  requireConnection()
                  shortcutPresses.push(press.expected_foreground ?? null)
                  return launching.press(sessionId, controls, press)
                })
              )
            })
        },
        anchor
      )
      terminalViews.push(view)
      if (!connected) {
        // Native code publishes the failure on the view's channel; the open itself answers.
        const reason = statedContact?.state === 'unread'
          ? `The host's answer could not be read for this view: ${lostBecause}`
          : `This session could not be reached: ${lostBecause}`
        setTimeout(() => {
          view.end(reason)
        }, 0)
      } else if (!holdingTerminalViews) {
        // A view that ended before one of these turns shows nothing after it.
        setTimeout(() => {
          if (view.ended) return
          view.attach()
          setTimeout(() => {
            if (view.ended) return
            view.show()
          }, 0)
        }, 0)
      }
      return terminalOpensAnswer.then(() => view.handle)
    },
    pushView: () => Promise.resolve(push),
    pushEnable: (reference, afterUnknown) => {
      if (!pairing.hosts.some((host) => host.reference === reference)) {
        refuse('INVALID_ARGUMENT', 'This computer is not paired with that host.')
      }
      pushEnabled.push(reference)
      pushEnabledAfter.push(afterUnknown)
      publishPush({
        ...push,
        hosts: [
          ...push.hosts.filter((host) => host.reference !== reference),
          {
            reference,
            state: 'working',
            words: 'Asking for permission.',
            settings: false,
            previews: true
          }
        ]
      })
      return Promise.resolve(push)
    },
    pushPreviews: (reference, on) => {
      const held = push.hosts.find((host) => host.reference === reference)
      if (held === undefined) {
        refuse('INVALID_ARGUMENT', 'This computer is not paired with that host.')
      }
      pushPreviewChoices.push({ reference, on })
      publishPush({
        ...push,
        hosts: push.hosts.map((host) =>
          host.reference === reference ? { ...host, previews: on, state: 'working' } : host
        )
      })
      return Promise.resolve(push)
    },
    pushRefresh: () => {
      pushLooks.count += 1
      return Promise.resolve(push)
    },
    notificationRoute: () => {
      routeAsks.count += 1
      const route = routeNext
      routeNext = null
      return Promise.resolve(route)
    },
    onPush: (listener) => register(pushListeners, listener),
    pairingView: () => {
      if (pairingViewGate === null) {
        if (recordsNotOpen !== null) refuse('RESOURCE_UNAVAILABLE', recordsNotOpen)
        return Promise.resolve(pairing)
      }
      const [words, view] = [recordsNotOpen, pairing]
      return pairingViewGate.then(() => {
        if (words !== null) refuse('RESOURCE_UNAVAILABLE', words)
        return view
      })
    },
    pairingSetOrigin: (origin) => {
      requestedOrigins.push(origin)
      const trimmed = origin.trim().replace(/\/$/, '')
      if (!/^https:\/\/([a-z0-9.-]+|\[[0-9a-f:]+\])(:[0-9]+)?$/.test(trimmed)) {
        refuse('INVALID_ARGUMENT', 'That is not a service this device can use.')
      }
      // The host as the backend names it to a person: no scheme, no port, and no brackets round an
      // IPv6 literal.
      const authority = trimmed.slice('https://'.length)
      const host = authority.startsWith('[')
        ? authority.slice(1, authority.indexOf(']'))
        : (authority.split(':')[0] ?? authority)
      publishPairing({
        origin: { origin: trimmed, host, is_default: trimmed === 'https://reach.kala.to' }
      })
      return Promise.resolve(pairing.origin)
    },
    pairingStartCode: (code) => {
      if (!codeComplete(code)) {
        refuse('INVALID_ARGUMENT', 'A code has ten characters, and never contains 0, O, I or l.')
      }
      startedCodes.push(code)
      publishPairing({ state: { state: 'working', stage: 'reaching_service' } })
      return Promise.resolve()
    },
    pairingPaste: () => takeIn('pasteboard'),
    pairingScan: () => takeIn('camera'),
    pairingScanPhoto: () => takeIn('photo'),
    pairingKeepAwake: (on) => {
      keptAwake.on = on
      return Promise.resolve()
    },
    cameraAccess: () => {
      cameraAsked.count += 1
      return Promise.resolve(cameraAccessNow.access)
    },
    openAppSettings: () => {
      settingsOpened.count += 1
      return Promise.resolve()
    },
    onPlatformBack: (listener) => {
      backListeners.add(listener)
      return () => {
        backListeners.delete(listener)
      }
    },
    leaveApp: () => {
      appLeft.count += 1
      return Promise.resolve()
    },
    pairingStartRead: () => {
      startedReads.count += 1
      if (pairing.invitation === null) refuse('PERMISSION_DENIED', 'No invitation is waiting.')
      publishPairing({ invitation: null, state: { state: 'working', stage: 'reaching_host' } })
      return Promise.resolve()
    },
    pairingStop: () => {
      stops.count += 1
      if (heldStops !== null) {
        const held = heldStops
        return new Promise<void>((resolve, reject) => {
          held.push({ resolve, reject })
        })
      }
      publishPairing({ invitation: null, state: { state: 'idle' } })
      return Promise.resolve()
    },
    hostsUse: (reference) => {
      if (!pairing.hosts.some((host) => host.reference === reference)) {
        refuse('INVALID_ARGUMENT', 'This computer is not paired with that host.')
      }
      usedHosts.push(reference)
      // The choice is written and read again, so it is known from here on.
      publishPairing({
        hosts: pairing.hosts.map((host) => ({ ...host, in_use: host.reference === reference })),
        in_use_known: true,
        in_use_settled: true
      })
      connected = true
      links += 1
      // A host the test named follows the choice, and a choice moves the epoch.
      if (namedHost !== undefined) {
        const chosen = pairing.hosts.find((host) => host.reference === reference)
        namedHost = { kind: 'paired', reference, name: chosen?.name ?? reference }
        namedEpoch = (namedEpoch ?? 0) + 1
      }
      publishConnection()
      return Promise.resolve(connectionNow())
    },
    inboxHosts: () =>
      holdingInboxHosts.then(() => ({
        revision: connectionRevision,
        hosts: inboxHosts.filter((each) =>
          namedHost === undefined
            ? !pairing.hosts.some((host) => host.reference === each.reference && host.in_use)
            : listedAsOther(each.reference)
        )
      })),
    hostsForget: (reference) => {
      const forgotten = pairing.hosts.find((host) => host.reference === reference)
      if (forgotten === undefined) {
        refuse('INVALID_ARGUMENT', 'This computer is not paired with that host.')
      }
      forgottenHosts.push(reference)
      publishPairing({ hosts: pairing.hosts.filter((host) => host.reference !== reference) })
      if (forgotten.in_use) {
        pairedUploads.forget()
        connected = false
        publishConnection()
      }
      return Promise.resolve(connectionNow())
    },
    onPairing: (listener) => register(pairingListeners, listener),
    revocationView: () => {
      const snapshot = revocation
      const hold = revocationHold
      if (hold === null) return Promise.resolve(snapshot)
      revocationHold = null
      return new Promise((resolve) => {
        hold(() => {
          resolve(snapshot)
        })
      })
    },
    revocationRevoke: async (host, device) => {
      revocationAsked.push(`${host} ${device}`)
      const wait = revocationRevokeHold
      if (wait !== null) {
        revocationRevokeHold = null
        await new Promise<void>((resolve) => {
          wait(resolve)
        })
      }
      if (revocationFailure !== null) {
        return refused(revocationFailure.code, revocationFailure.message)
      }
      const found = revocation.hosts.find((each) => each.reference === host)
      const row = found?.devices.find((each) => each.reference === device)
      if (found === undefined || row === undefined) {
        return refused('PERMISSION_DENIED', 'That device is not listed by that host.')
      }
      if (revocation.ceremony === 'none') {
        return refused('UNSUPPORTED_CAPABILITY', 'This computer has no way to ask you to confirm.')
      }
      // The host on this computer answers at once. Any other host is sent a request and answers
      // in its feed, when the test says it has.
      const at_ms = Date.now()
      const standing: RevocationStanding =
        found.route === 'direct'
          ? { state: 'done', at_ms }
          : { state: 'sent', at_ms, host_lists_revoked: false }
      revocation = {
        ...revocation,
        hosts: revocation.hosts.map((each) =>
          each.reference === host
            ? {
                ...each,
                devices: each.devices.map((one) =>
                  one.reference === device ? { ...one, standing } : one
                )
              }
            : each
        )
      }
      if (revocationReplyLost !== null) return refused('OUTCOME_UNKNOWN', revocationReplyLost)
      return Promise.resolve(revocation)
    },
    setupList: (sessionId, opening) => {
      setupCalls.push(`list:${sessionId}:${opening}`)
      return Promise.resolve(setup)
    },
    setupAsk: (reference) => {
      setupCalls.push(`ask:${reference}`)
      return Promise.resolve(setupReview)
    },
    setupFinish: (reference) => {
      setupCalls.push(`finish:${reference}`)
      setup = {
        ...setup,
        visit: `${setup.visit}-next`,
        rows: setup.rows.map((row) =>
          row.reference === reference && setupResult !== 'not_sent'
            ? {
                ...row,
                reference: null,
                attempt: null,
                previous_attempt: row.attempt,
                status: setupResult,
                previous: setupResult === 'completed' || setupResult === 'refused' ? setupResult : null
              }
            : row
        )
      }
      return Promise.resolve(setupResult)
    },
    setupCancel: (visit) => {
      setupCalls.push(`cancel:${visit}`)
      return Promise.resolve()
    },
    ownerConfirmations: () => Promise.resolve(owner),
    ownerConfirmationReview: (reference) => {
      reviewed.push(reference)
      const outcome = reviewOutcome
      if (outcome === 'confirmed') {
        publishOwner({
          ...owner,
          requests: owner.requests.filter((request) => request.reference !== reference)
        })
      }
      return reading('ownerConfirmationReview', () => outcome)
    },
    onConfirmations: (listener) => register(ownerListeners, listener),

    openExternal: (url) => {
      if (!url.startsWith('https://') && !url.startsWith('mailto:')) {
        refuse('PERMISSION_DENIED', 'That scheme is not one this application opens.')
      }
      openedLinks.push(url)
      const host = url.startsWith('https://')
        ? (url.slice('https://'.length).split('/')[0] ?? null)
        : null
      return Promise.resolve({
        scheme: url.split(':')[0] ?? '',
        url,
        host
      } satisfies ApprovedLink)
    },
    importRemoteImage: (url) => {
      if (!url.startsWith('https://')) {
        refuse('PERMISSION_DENIED', 'An image is imported over https and nothing else.')
      }
      importedImages.push(url)
      return (heldImports ?? Promise.resolve()).then(
        () =>
          ({
            url,
            media_type: 'image/png',
            bytes: [137, 80, 78, 71]
          }) satisfies ImportedImage
      )
    },
    exportSemanticJson: (request) => {
      exportedArchives.push(request)
      const written: Written = {
        path: request.path,
        byte_len: JSON.stringify(request.nodes).length,
        omissions: request.omissions
      }
      savedExports.push(written)
      return Promise.resolve(written)
    },
    exportAsciicast: (request) => {
      exportedCasts.push(request)
      const written: Written = {
        path: request.path,
        byte_len: request.frames.reduce((total, frame) => total + frame.text.length, 0),
        omissions: request.omissions
      }
      savedExports.push(written)
      return Promise.resolve(written)
    },
    chooseExportPath: (suggestedName) => Promise.resolve(`/tmp/${suggestedName}`),

    /* ---- Voice --------------------------------------------------------------------------------
     *
     * A call this host scripts. The two reachability switches are separate on purpose: the control
     * socket to the voice service and this device's connection to the host are different
     * connections, and section 15 ¶10 asks for local mute and closure to keep working when the
     * first one fails. The mute controls and the closure below therefore touch no switch at all.
     */

    voicePrepare: (params) =>
      reading('voicePrepare', () => {
        requireConnection()
        if (voiceGrantMissing !== null) refuse('PERMISSION_DENIED', voiceGrantMissing)
        const asked = requireFields(params, ['session_ids', 'selected'])
        const selected = Array.isArray(asked.selected) ? (asked.selected as readonly string[]) : []
        const sessions = Array.isArray(asked.session_ids) ? (asked.session_ids as string[]) : []
        return {
          ...VOICE_SCOPE,
          statement: statementOf(voiceStanding),
          session_ids:
            sessions.length > 0
              ? sessions.filter((session) => voiceStandingSessions.includes(session))
              : [...voiceStandingSessions],
          prepared: preparedFor(voice),
          selected: VOICE_EXCLUDED_CLASSES.filter((each) => selected.includes(each)),
          provider:
            voice.terms === 'own_key' || voice.terms === 'own_key_unheld'
              ? {
                  own_key: {
                    model: VOICE_OWN_KEY.model,
                    disclosure: [...VOICE_OWN_KEY.disclosure],
                    held: voice.terms === 'own_key'
                  }
                }
              : voice.terms === 'unread'
              ? {
                  unavailable: {
                    message:
                      "This host could not read the managed service's terms, so a managed call cannot start from here: the managed service did not answer"
                  }
                }
              : {
                  managed: {
                    broker_origin: VOICE_BROKER_ORIGIN,
                    terms: {
                      ...VOICE_TERMS,
                      enabled: voice.terms === 'published',
                      rate: { ...voice.rate }
                    }
                  }
                }
        }
      }),

    voiceScope: () =>
      Promise.resolve({
        ...VOICE_DEFAULT_SCOPE,
        optional: speechReachesHost ? [VOICE_OPTIONAL_CLOSE] : []
      }),
    voiceAllow: (request) => {
      requireConnection()
      if (request.environmentId !== hostEnvironment) {
        refuse(
          'PERMISSION_DENIED',
          'this was shown for another host than the one this application is connected to now: read it again before changing it'
        )
      }
      voiceAllows.push(request)
      if (voiceAllowFailure !== null) {
        const message = voiceAllowFailure
        voiceAllowFailure = null
        refuse('PERMISSION_DENIED', message)
      }
      if (voiceAllowUnconfirmed) {
        voiceAllowUnconfirmed = false
        // The host may or may not have written the grant: what the page learns is the action's
        // identity and nothing else.
        return Promise.resolve({ receipt: null, action_id: 'voice-grant-action-1', value: null })
      }
      voiceGrantMissing = null
      const asked: VoiceAction[] = request.actions
        ? [...request.actions]
        : VOICE_DEFAULT_SCOPE.actions.map((each) => each.action)
      const actions = asked.filter((action) => !voiceHeldBack.includes(action))
      const notHeld = asked.filter((action) => voiceHeldBack.includes(action))
      voiceHeldBack = []
      voiceStanding = actions
      voiceStandingSessions = [...request.sessionIds]
      voice.scope += 1
      const unreadableFence = allowFenceUnreadable
      allowFenceUnreadable = false
      return reading('voiceAllow', () => ({
        receipt: null,
        action_id: null,
        value: {
          statement: statementOf(actions),
          not_held_by_device: notHeld,
          fence: unreadableFence ? ({ kind: 'unreadable' } as const) : voiceFence(voiceBarrier())
        } satisfies VoiceAllowed
      }))
    },

    voiceStart: (request) => {
      requireConnection()
      voiceStarts.push(request)
      if (voice.call) {
        refuse('PERMISSION_DENIED', 'This device is already holding a voice call.')
      }
      const waiting = heldStart
      if (waiting === null) return answerStart(request)
      heldStart = null
      // The device is busy making the call until the host answers.
      voice.settingUp = true
      voice.ending = false
      voice.ended = null
      return waiting.then(() => {
        const givenUp = voice.ending
        voice.settingUp = false
        voice.ending = false
        if (!givenUp) return answerStart(request)
        voice.ended = endedBy('requested', 'You ended the call.', { kind: 'not_needed' })
        return refused('RESOURCE_UNAVAILABLE', 'The call was given up before it began.')
      })
    },

    voiceStop: () => {
      if (voice.settingUp) {
        // A stop that names nothing begins the end of what the device is making, which is over
        // when the device says so, and not before.
        if (voice.ending) refuse('PERMISSION_DENIED', 'This device is already ending its call.')
        voice.ending = true
        // The host has not said whether it made a call, as the device answers a stop meanwhile.
        return Promise.resolve({
          closed_locally: true,
          fence: null,
          host_failure: receivedFailure({
            code: 'RESOURCE_UNAVAILABLE',
            message:
              'RESOURCE_UNAVAILABLE: The host has not said whether it made the call. This device is still asking it, and ends the call if it did.',
            user_action: 'wait',
            retry: 'transient'
          }),
          not_held: false
        })
      }
      const running = voice.call
      voice.call = null
      voice.host = 'none'
      if (!connected) {
        if (running) {
          voice.ended = endedBy('requested', 'You ended the call.', {
            kind: 'not_told',
            words: 'This host cannot be contacted right now.'
          })
          // What the host was not told is owed, as the device records it.
          oweRevocation({ words: 'This host cannot be contacted right now.' })
        }
        return Promise.resolve({
          closed_locally: running !== null,
          fence: null,
          host_failure: receivedFailure({
            code: 'RESOURCE_UNAVAILABLE',
            // Native code sends a host's refusal as its code, a colon and the host's words.
            message: 'RESOURCE_UNAVAILABLE: This host cannot be contacted right now.',
            user_action: 'wait',
            retry: 'transient'
          }),
          not_held: false
        })
      }
      const unreadable = voiceStopFenceUnreadable
      voiceStopFenceUnreadable = false
      const barrier = unreadable ? null : voiceBarrier()
      if (running) {
        voice.ended = endedBy('requested', 'You ended the call.', {
          kind: 'revoked',
          fence: unreadable
            ? { kind: 'unreadable' }
            : barrier === null
              ? { kind: 'not_owed' }
              : { kind: 'barrier', barrier },
          broker_notified: true
        })
      }
      return Promise.resolve({
        closed_locally: running !== null,
        fence: unreadable
          ? { kind: 'unreadable' }
          : barrier === null
            ? { kind: 'not_owed' }
            : { kind: 'barrier', barrier },
        host_failure: null,
        not_held: false
      })
    },

    voiceContext: (params) => {
      requireConnection()
      const asked = requireFields(params, [
        'voice_session_id',
        'session_id',
        'selected',
        'delegation_id'
      ])
      return Promise.resolve(
        fakeVoiceContext(String(asked.voice_session_id), String(asked.session_id))
      )
    },

    voiceSetMuted: (what, muted) => {
      const running = voice.call
      if (!running) refuse('PERMISSION_DENIED', 'This device is not holding a voice call.')
      if (what === 'microphone') running.capture = muted ? 'muted_by_person' : 'capturing'
      else running.playing = !muted
      return Promise.resolve(voiceCallState(voice))
    },

    voiceCallState: () => Promise.resolve(voiceCallState(voice)),

    voiceDismissStart: (actionId) => {
      voice.owed = voice.owed.filter(
        (owed) =>
          owed.action_id !== actionId ||
          (owed.kind !== 'start_unknown' && owed.kind !== 'start_unconfirmed')
      )
      return Promise.resolve()
    },

    accountStatus: () => reading('accountStatus', () => accountView),
    accountSignIn: () => {
      signIns += 1
      setAccount({ state: 'browser_open' })
      return new Promise<AccountView>((resolve) => {
        pendingSignIn = (view) => {
          setAccount(view)
          resolve(view)
        }
      })
    },
    accountSignInForRecovery: () => {
      recoverySignIns += 1
      setAccount({ state: 'browser_open' })
      return new Promise<AccountView>((resolve) => {
        pendingSignIn = (view) => {
          setAccount(view)
          resolve(view)
        }
      })
    },
    accountSignInCancel: () => {
      settleSignIn({ state: 'signed_out', outcome: 'cancelled' })
      return Promise.resolve()
    },
    accountSignOut: () => {
      if (signOutFails && accountView.state === 'signed_in') {
        setAccount({ ...accountView, outcome: 'sign_out_failed' })
        return Promise.resolve(accountView)
      }
      accountUsage = { state: 'signed_out' }
      setMachinesView = null
      setAccount({ state: 'signed_out', outcome: 'signed_out' })
      return Promise.resolve(accountView)
    },
    accountUsage: () =>
      usageHeld
        ? new Promise<UsageView>((resolve) => {
            heldUsage.push(resolve)
          })
        : Promise.resolve(accountUsage),
    accountMachines: () => {
      machineReads += 1
      if (machinesFail) return Promise.reject(new Error('the application could not read'))
      return machinesHeld
        ? new Promise<MachinesView>((resolve) => {
            heldMachines.push(resolve)
          })
        : Promise.resolve(accountMachines())
    },
    accountMachineRemove: (reference) => {
      machineRemovals.push(reference)
      if (removalFails) return Promise.reject(new Error('the application could not remove'))
      // A reference that the answer does not list is not a row: nothing is removed.
      const current = accountMachines()
      const held = current.state === 'listed' && current.rows.some((row) => row.reference === reference)
      if (!held) return Promise.resolve<RemovalView>({ state: 'not_listed' })
      return removalHeld
        ? new Promise<RemovalView>((resolve) => {
            heldRemovals.push((removal) => {
              resolve(forgetRemoved(reference, removal))
            })
          })
        : Promise.resolve(forgetRemoved(reference, accountRemoval))
    },
    accountServices: () =>
      servicesFail
        ? Promise.reject(new Error('the application could not say'))
        : Promise.resolve(accountServices),
    accountDeletionView: () => {
      deletionViews += 1
      return Promise.resolve(deletionView)
    },
    accountDeletionSendCode: () => {
      deletionCodes += 1
      return Promise.resolve(deletionSend)
    },
    accountDeletionConfirm: (code, acknowledged) => {
      deletionConfirms.push({ code, acknowledged })
      const answer = () => {
        const next =
          deletionConfirmAnswers.length > 1
            ? deletionConfirmAnswers[0]
            : deletionConfirmAnswers[deletionConfirmAnswers.length - 1]
        if (deletionConfirmAnswers.length > 1) deletionConfirmAnswers = deletionConfirmAnswers.slice(1)
        // The backend signs the device out before it answers.
        if (next?.state === 'closed') {
          accountUsage = { state: 'signed_out' }
          setMachinesView = null
          setAccount({ state: 'signed_out', outcome: null })
        }
        return next ?? ({ state: 'unsettled' } as const)
      }
      if (!deletionConfirmHeld) return Promise.resolve(answer())
      deletionConfirmHeld = false
      return new Promise<DeletionConfirmAnswer>((resolve) => {
        releaseDeletionConfirm = () => {
          resolve(answer())
        }
      })
    },
    accountDeletionStatus: (following) => {
      deletionStatusReads += 1
      deletionStatusFollowing.push(following)
      if (!deletionStatusHeld) return Promise.resolve(takeDeletionStatus())
      deletionStatusHeld = false
      return new Promise<DeletionStatusAnswer>((resolve) => {
        releaseDeletionStatus = () => {
          resolve(takeDeletionStatus())
        }
      })
    },
    accountDeletionResultShown: () => {
      deletionResultsShown += 1
      return Promise.resolve({ state: 'none' } as const)
    },
    accountDeletionHide: () => {
      deletionHides += 1
      return Promise.resolve(deletionHideAnswer)
    },
    onAccount: (listener) => register(accountListeners, listener),

    syncServiceView: () => {
      if (heldSyncServiceRead === null) return Promise.resolve(syncService)
      const waiting = heldSyncServiceRead
      heldSyncServiceRead = null
      return waiting.then(() => syncService)
    },
    syncServiceSet: (origin) => {
      const trimmed = origin.trim().replace(/\/$/, '')
      if (!/^(https:\/\/[a-z0-9.-]+|http:\/\/(127\.0\.0\.1|localhost))(:[0-9]+)?$/.test(trimmed)) {
        refuse(
          'INVALID_ARGUMENT',
          'The sync service setting needs an https origin such as https://sync.example.'
        )
      }
      if (syncServiceKeepFails !== null) return refused('RESOURCE_UNAVAILABLE', syncServiceKeepFails)
      const host = trimmed.slice(trimmed.indexOf('://') + 3)
      syncService = { origin: trimmed, host, is_default: trimmed === 'https://reach.kala.to' }
      return Promise.resolve(syncService)
    },
    settingsView: () => Promise.resolve(settingsOf()),
    settingsSetColourMode: (mode) => {
      if (settingsKeepFails !== null) return refused('RESOURCE_UNAVAILABLE', settingsKeepFails)
      colourModesSet.push(mode)
      // Native code tells the page of every change it keeps, this one included.
      setSettings({ ...settings, colour_mode: mode })
      return Promise.resolve(settingsOf())
    },
    settingsSyncTurnOn: () => {
      settingsSyncTurnOns += 1
      setSettings({
        ...settings,
        sync: { ...settings.sync, state: 'on', kept_at: syncService.host, problem: null }
      })
      return Promise.resolve(settingsOf())
    },
    settingsSyncNow: () => {
      settingsSyncRuns += 1
      return Promise.resolve(settingsOf())
    },
    settingsDraftsSet: (enabled) => {
      if (enabled && settings.sync.state !== 'on') {
        return refused('PERMISSION_DENIED', 'Turn on settings sync first: drafts are kept in its collection.')
      }
      draftsSetTo.push(enabled)
      setSettings({
        ...settings,
        sync: { ...settings.sync, drafts: { ...settings.sync.drafts, enabled } }
      })
      return Promise.resolve(settingsOf())
    },
    settingsDevicesRefresh: () => {
      devicesAsked.push('refresh')
      return Promise.resolve(settingsOf())
    },
    settingsDeviceShare: (reference) => {
      devicesAsked.push(`share ${reference}`)
      const candidate =
        settings.sync.devices.candidates.find((one) => one.reference === reference) ??
        settings.sync.devices.held_out.find((one) => one.reference === reference)
      if (candidate === undefined) refuse('PERMISSION_DENIED', 'No host lists that device any more.')
      if ('waiting' in candidate && candidate.waiting) {
        refuse(
          'PERMISSION_DENIED',
          'A revoke for that device is on record here, so nothing was shared with it.'
        )
      }
      if (!settings.sync.devices.can_confirm) {
        refuse('UNSUPPORTED_CAPABILITY', 'This computer has no way to ask you to confirm.')
      }
      setSettings({
        ...settings,
        sync: {
          ...settings.sync,
          devices: {
            ...settings.sync.devices,
            members: [
              ...settings.sync.devices.members,
              { reference, name: candidate.name, this_computer: false, vouched: true }
            ],
            candidates: settings.sync.devices.candidates.filter((one) => one.reference !== reference),
            held_out: settings.sync.devices.held_out.filter((one) => one.reference !== reference)
          }
        }
      })
      return Promise.resolve(settingsOf())
    },
    settingsDeviceRemove: (reference) => {
      devicesAsked.push(`remove ${reference}`)
      setSettings({
        ...settings,
        sync: {
          ...settings.sync,
          devices: {
            ...settings.sync.devices,
            members: settings.sync.devices.members.filter((one) => one.reference !== reference)
          }
        }
      })
      return Promise.resolve(settingsOf())
    },
    settingsJoin: (reference) => {
      devicesAsked.push(`join ${reference}`)
      if (!settings.sync.devices.offers.some((one) => one.reference === reference)) {
        refuse('PERMISSION_DENIED', 'That offer is not there any more.')
      }
      setSettings({
        ...settings,
        sync: {
          ...settings.sync,
          state: 'on',
          kept_at: syncService.host,
          devices: {
            ...settings.sync.devices,
            out: false,
            offers: [],
            members: [
              { reference: 'this', name: 'This computer', this_computer: true, vouched: true }
            ]
          }
        }
      })
      return Promise.resolve(settingsOf())
    },
    settingsDevicesDismiss: () => {
      devicesAsked.push('dismiss')
      setSettings({
        ...settings,
        sync: { ...settings.sync, devices: { ...settings.sync.devices, outcomes: [] } }
      })
      return Promise.resolve(settingsOf())
    },
    settingsConflicts: () => Promise.resolve(choice),
    settingsConflictResolve: (keep) => {
      if (choice === null) refuse('PERMISSION_DENIED', 'No content from another device is waiting.')
      if (keep.choice === 'copy' && !choice.others.some((one) => one.conflict_id === keep.conflict_id)) {
        refuse('PERMISSION_DENIED', 'That content is not waiting for a choice.')
      }
      settingsKept.push(keep)
      const kept =
        keep.choice === 'mine'
          ? choice.mine
          : choice.others.find((one) => one.conflict_id === keep.conflict_id)
      choice = null
      setSettings({
        ...settings,
        colour_mode: kept?.colour_mode ?? settings.colour_mode,
        sync: { ...settings.sync, conflicts: 0 }
      })
      return Promise.resolve(settingsOf())
    },
    onSettings: (listener) => register(settingsListeners, listener),
    onRecovery: (listener) => register(recoveryListeners, listener),
    recoveryView: () => {
      const answer = (): Promise<RecoveryView> =>
        recoveryReadFails === null
          ? Promise.resolve(recoveryView())
          : refused('RESOURCE_UNAVAILABLE', recoveryReadFails)
      if (heldRecoveryRead === null) return answer()
      const waiting = heldRecoveryRead
      heldRecoveryRead = null
      return waiting.then(answer)
    },
    recoveryTurnOn: () => {
      recoveryTurnOns += 1
      if (recovery.blocker !== null) {
        refuse('PERMISSION_DENIED', 'Recovery cannot be turned on yet.')
      }
      const turnOn = (): RecoveryView => {
        recovery = { ...recovery, state: 'on', kept_at: syncService.host }
        return recoveryView()
      }
      if (lostTurnOn !== null) {
        const message = lostTurnOn
        lostTurnOn = null
        recovery = { ...recovery, state: 'unsettled', kept_at: syncService.host }
        return refused('OUTCOME_UNKNOWN', message)
      }
      if (heldTurnOn !== null) {
        const waiting = heldTurnOn
        heldTurnOn = null
        return waiting.then(turnOn)
      }
      return Promise.resolve(turnOn())
    },
    recoverySettle: () => {
      recoverySettles += 1
      recovery = { ...recovery, state: recovery.kept_at === null ? 'unfinished' : 'on' }
      return Promise.resolve(recoveryView())
    },
    recoveryResumeSettings: () => {
      settingsResumes += 1
      recovery = {
        state: recovery.state,
        kept_at: recovery.kept_at,
        blocker: recovery.blocker
      }
      return Promise.resolve(recoveryView())
    },
    recoveryRestoreSettings: (fromFile) => {
      restoresAsked.push({ fromFile })
      return Promise.resolve(restoreAnswer)
    },
    recoverySaveKit: (path): Promise<KitSaved> => {
      if (recovery.state !== 'on') {
        refuse('PERMISSION_DENIED', 'Recovery is not on, so there is no kit.')
      }
      kitsSaved.push(path)
      return Promise.resolve({ path })
    },
    recoverySaveKitQr: (path): Promise<KitSaved> => {
      if (recovery.state !== 'on') {
        refuse('PERMISSION_DENIED', 'Recovery is not on, so there is no kit.')
      }
      qrSaved.push(path)
      return Promise.resolve({ path })
    },
    recoveryArchives: () => {
      if (recovery.state !== 'on') {
        refuse('PERMISSION_DENIED', 'Recovery has not been turned on.')
      }
      if (archivesRefused !== null) refuse('PERMISSION_DENIED', archivesRefused)
      return Promise.resolve(archives)
    },
    recoveryExportOffline: (path, archive): Promise<ExportSaved> => {
      if (recovery.state !== 'on') {
        refuse('PERMISSION_DENIED', 'Recovery has not been turned on.')
      }
      // The backend refuses the copy of an archive that it would not export, whatever the page
      // listed earlier: the checkpoints cannot be read, the bundle no longer names the archive, or
      // the service offers no generation of it. The recovery bundle alone reads none of that.
      const held = archives.find((candidate) => candidate.archive_id === archive)
      if (archive !== null) {
        if (archivesRefused !== null) refuse('PERMISSION_DENIED', archivesRefused)
        if (held === undefined) {
          refuse('PERMISSION_DENIED', 'the recovery bundle names no such archive at this service')
        }
        if (held.withheld !== null) {
          refuse('PERMISSION_DENIED', 'the service holds no generation of that archive')
        }
      }
      exportsMade.push({ path, archive })
      // The standing is read as the copy is made, from the archives as they stand then, as the
      // backend reads it; the recovery bundle alone names no archive, so nothing is read for it.
      return Promise.resolve({
        path,
        archive_id: archive,
        generation: held?.generation ?? null,
        bytes: 1024,
        pairing: held?.pairing ?? null
      })
    },
    recoveryCoverHost: (replace) => {
      if (recovery.state !== 'on') {
        refuse('PERMISSION_DENIED', 'Recovery has not been turned on.')
      }
      hostCovers.push({ replace })
      return Promise.resolve(hostCoverAnswer)
    },

    subscribe: (listener) => register(listeners, listener),
    onFilesDropped: (listener) => register(dropListeners, listener)
  }

  const controls: FakeHostControls = {
    recovery: {
      get turnedOn() {
        return recoveryTurnOns
      },
      get settled() {
        return recoverySettles
      },
      get signedInForRecovery() {
        return recoverySignIns
      },
      kitsSaved,
      hostCovers,
      qrSaved,
      exportsMade,
      get settingsResumed() {
        return settingsResumes
      },
      restoresAsked,
      restoreAnswers(answer) {
        restoreAnswer = answer
      },
      coverHostAnswers(answer) {
        hostCoverAnswer = answer
      },
      setArchives(next) {
        archives = next
      },
      refuseArchives(message) {
        archivesRefused = message
      },
      set(view) {
        recovery = { ...recovery, ...view }
      },
      changeByItself(view) {
        recovery = { ...recovery, ...view }
        for (const listener of recoveryListeners) listener()
      },
      failReads(message) {
        recoveryReadFails = message
      },
      loseNextTurnOn(message) {
        lostTurnOn = message
      },
      holdTurnOn() {
        let release: () => void = () => undefined
        heldTurnOn = new Promise<void>((resolve) => {
          release = resolve
        })
        return release
      },
      holdNextRead() {
        let release: () => void = () => undefined
        heldRecoveryRead = new Promise<void>((resolve) => {
          release = resolve
        })
        return release
      }
    },
    settings: {
      colourModesSet,
      draftsSetTo,
      devicesAsked,
      get syncTurnedOn() {
        return settingsSyncTurnOns
      },
      get syncRuns() {
        return settingsSyncRuns
      },
      change(view) {
        setSettings({
          ...settings,
          ...view,
          sync: { ...settings.sync, ...view.sync }
        })
      },
      failKeeping(message) {
        settingsKeepFails = message
      },
      waitingForAChoice(next) {
        choice = next
      },
      kept: settingsKept
    },
    revocation: {
      asked: revocationAsked,
      change(view) {
        revocation = view
      },
      stand(host, device, standing) {
        revocation = {
          ...revocation,
          hosts: revocation.hosts.map((each) =>
            each.reference === host
              ? {
                  ...each,
                  devices: each.devices.map((one) =>
                    one.reference === device ? { ...one, standing } : one
                  )
                }
              : each
          )
        }
      },
      failWith(message, code = 'PERMISSION_DENIED') {
        revocationFailure = message === null ? null : { code, message }
      },
      loseTheReply(message) {
        revocationReplyLost = message
      },
      holdNextRevocation() {
        let release = () => {}
        revocationRevokeHold = (answer) => {
          release = answer
        }
        return {
          release: () => {
            release()
          }
        }
      },
      holdNextView() {
        let release = () => {}
        revocationHold = (answer) => {
          release = answer
        }
        return {
          release: () => {
            release()
          }
        }
      }
    },
    syncService: {
      failKeeping(message) {
        syncServiceKeepFails = message
      },
      holdNextRead() {
        let release: () => void = () => undefined
        heldSyncServiceRead = new Promise<void>((resolve) => {
          release = resolve
        })
        return release
      }
    },
    account: {
      get signIns() {
        return signIns
      },
      set: setAccount,
      finishSignIn: settleSignIn,
      setServices(lines) {
        accountServices = lines
      },
      failServices() {
        servicesFail = true
      },
      setUsage(usage) {
        accountUsage = usage
      },
      holdUsage() {
        usageHeld = true
      },
      answerUsage(index, usage) {
        heldUsage[index]?.(usage)
      },
      get machineReads() {
        return machineReads
      },
      get machineRemovals() {
        return machineRemovals
      },
      setMachines(machines) {
        setMachinesView = machines
      },
      failMachines() {
        machinesFail = true
      },
      holdMachines() {
        machinesHeld = true
      },
      answerMachines(index, machines) {
        heldMachines[index]?.(machines)
      },
      setRemoval(removal) {
        accountRemoval = removal
      },
      failRemoval() {
        removalFails = true
      },
      holdRemoval() {
        removalHeld = true
      },
      answerRemoval(index, removal) {
        heldRemovals[index]?.(removal)
      },
      failSignOut() {
        signOutFails = true
      },
      deletion: {
        get views() {
          return deletionViews
        },
        get codesSent() {
          return deletionCodes
        },
        get confirms() {
          return deletionConfirms
        },
        get statusReads() {
          return deletionStatusReads
        },
        get statusFollowing() {
          return deletionStatusFollowing
        },
        get hides() {
          return deletionHides
        },
        get resultsShown() {
          return deletionResultsShown
        },
        answerView(answer) {
          deletionView = answer
        },
        answerSendCode(answer) {
          deletionSend = answer
        },
        answerConfirm(...answers) {
          deletionConfirmAnswers = answers
        },
        answerStatus(...answers) {
          deletionStatusAnswers = answers
        },
        answerHide(answer) {
          deletionHideAnswer = answer
        },
        holdConfirm() {
          deletionConfirmHeld = true
        },
        releaseConfirm() {
          const release = releaseDeletionConfirm
          releaseDeletionConfirm = null
          release?.()
        },
        holdStatus() {
          deletionStatusHeld = true
        },
        releaseStatus() {
          const release = releaseDeletionStatus
          releaseDeletionStatus = null
          release?.()
        }
      }
    },
    emit,
    appendNode(node, sessionId = SESSION_MAIN) {
      presentation += 1
      emit({
        stream_id: `semantic:${sessionId}`,
        sequence: String(presentation),
        body: { kind: 'node', node }
      })
    },
    records,
    questions,
    linkItems,
    sharing,
    retained,
    standings: {
      opens,
      leaves,
      carried,
      answerOpens(sessionId, answer) {
        scriptedOpens.set(sessionId, answer)
      },
      say(sessionId, standing) {
        const held = openings.get(sessionId)
        if (held === undefined) return
        tellStanding(sessionId, held.token, standing)
      },
      sayTo(sessionId, opening, standing) {
        tellStanding(sessionId, opening, standing)
      },
      tokenOf(sessionId) {
        return openings.get(sessionId)?.token
      }
    },
    drafts,
    channelMessages,
    changePromptGeneration() {
      launching.changePromptGeneration()
    },
    launchScenario(scenario) {
      launching.scenario = scenario
    },
    computerHoldsInput(on, verified = true) {
      launching.computerHolds = on
      launching.computerUnverified = on && !verified
    },
    namesViewAsHolder(on) {
      launching.namesViewAsHolder = on
    },
    holdFence(on) {
      launching.fenceHeld = on
    },
    get launchUnprovedReads() {
      return launching.unprovedReads
    },
    refuseLaunches(code, message) {
      launching.refusal = code === null ? null : { code, message }
    },
    offerAgents(count) {
      launching.offered = count
    },
    get launches() {
      return launching.installed
    },
    get launchCommands() {
      return savedCommands
    },
    openPairingRecords() {
      recordsNotOpen = null
      publishPairing({})
    },
    holdPairingView() {
      let open!: () => void
      pairingViewGate = new Promise<void>((resolve) => {
        open = resolve
      })
      return () => {
        pairingViewGate = null
        open()
      }
    },
    failPairingRecords() {
      recordsNotOpen = RECORDS_UNAVAILABLE_WORDS
      for (const listener of pairingListeners) listener({ unavailable: RECORDS_UNAVAILABLE_WORDS })
    },
    setConnected(next, reason = UNREACHABLE) {
      // A connection that comes back after a loss is a connection installed: the number moves.
      if (next && !connected) links += 1
      connected = next
      lostBecause = reason
      lostAt = next ? null : (lostAt ?? Date.now())
      // An opening that could not reach the host is taken up again once the host can be reached.
      if (next) {
        for (const [sessionId, held] of openings) {
          if (!held.waiting) continue
          held.waiting = false
          tellStanding(sessionId, held.token, defaultStanding(held.grantId))
        }
      }
      // A session's worker has a link of its own: losing the daemon's connection leaves it where it
      // was, and `questions.setReachable` is what takes a worker away.
      publishConnection()
    },
    setContact(contact) {
      statedContact = contact
      publishConnection()
    },
    setOpenUnread(unread) {
      if (unread === null) {
        if (!connected) links += 1
        connected = true
        lostBecause = UNREACHABLE
        lostAt = null
        statedContact = null
        statedFit = null
      } else {
        const fit = unread.versionFit ?? null
        connected = false
        lostBecause = fit === null ? UNREAD_WORDS : UNKNOWN_SHAPE_WORDS
        statedContact = fit === null ? { state: 'unread' } : { state: 'unread', version_fit: fit }
        statedFit = fit
      }
      publishConnection()
    },
    setUnreadContact(versionFit) {
      statedContact = versionFit === undefined ? { state: 'unread' } : { state: 'unread', version_fit: versionFit }
      publishConnection()
    },
    setVersionFit(versionFit) {
      statedFit = versionFit
      publishConnection()
    },
    setStillReaching(reaching) {
      statedReaching = reaching
      publishConnection()
    },
    tellConnection(state) {
      for (const listener of connectionListeners) listener(state)
    },
    loseNextConnectionEvent() {
      loseNext = true
    },
    connectionHistory: () => [...connectionLog],
    shortcutPresses,
    pauseShortcut(generation = launching.phoneForeground + 1) {
      launching.phoneForeground = Math.max(generation, launching.phoneForeground)
      for (const listen of shortcutPauses) listen(generation)
      return shortcutPauses.size
    },
    replaceConnection() {
      if (!connected) return
      replacements += 1
      links += 1
      publishConnection()
    },
    setHostInUse(host) {
      namedHost = host
      namedEpoch ??= host === null ? 0 : 1
      publishConnection()
    },
    setInboxEpoch(epoch) {
      namedEpoch = epoch
      publishConnection()
    },
    failConnectionReads(words) {
      connectionReadFailure = words
    },
    supersedeNextInboxReads(count) {
      supersededInboxReads = count
    },
    pageInboxBy(items) {
      inboxPageItems = items
    },
    holdPublications() {
      publicationsHeld = true
      return () => {
        if (!publicationsHeld) return
        publicationsHeld = false
        for (const state of connectionLog.filter((each) => each.revision > toldThrough)) {
          toldThrough = state.revision
          for (const listener of connectionListeners) listener(state)
        }
      }
    },
    switchHost(environmentId, options) {
      hostEnvironment = environmentId
      anotherHost = true
      sessionListRefused = options?.refuseSessionList === true
      environmentListRefused = options?.refuseEnvironmentList === true
      publishConnection()
    },
    withoutQualifiedShell() {
      qualifiedShell = false
    },
    withDefaultShell(mode, source) {
      defaultShell = { mode, source }
    },
    withCreateAnswer(answer) {
      createAnswer = answer
    },
    answerHeldCreates() {
      for (const answer of heldCreates.splice(0)) answer()
    },
    withCloseAnswer(answer) {
      closeAnswer = answer
    },
    answerHeldCloses() {
      for (const answer of heldCloses.splice(0)) answer()
    },
    setInboxHosts(hosts) {
      inboxHosts = hosts
    },
    setOtherHosts(others) {
      otherHosts = others
      publishConnection()
    },
    usedHosts,
    forgottenHosts,
    voiceAllows,
    requireVoiceGrant(reason = 'PERMISSION_DENIED: no voice grant covers this device') {
      voiceGrantMissing = reason
    },
    failNextVoiceAllow(message) {
      voiceAllowFailure = message
    },
    holdBackOnNextVoiceAllow(actions) {
      voiceHeldBack = actions
    },
    leaveNextVoiceAllowUnconfirmed() {
      voiceAllowUnconfirmed = true
    },
    leaveNextVoiceChangePendingAt(sessionIds, cut = 0) {
      voiceFencePendingAt = { sessionIds, cut }
    },
    leaveNextVoiceAllowFenceUnreadable() {
      allowFenceUnreadable = true
    },
    leaveNextVoiceStopFenceUnreadable() {
      voiceStopFenceUnreadable = true
    },
    sessionCreates,
    describe(sessionId, change) {
      const found = listed().find((session) => session.session_id === sessionId)
      const current: SessionDescribeResult = describedAs.get(sessionId) ?? {
        session_id: sessionId,
        title: found ? metadataTitle(found) : sessionId,
        source: 'metadata',
        activity_text: null,
        freshness: 'none',
        provenance: null,
        queued_age_ms: null,
        last_success_ms: null,
        cadence_ms: '30000',
        state: descriptionSetup.state,
        paused: descriptionSetup.paused
      }
      describedAs.set(sessionId, { ...current, ...change })
    },
    described: describedBy,
    addSessions(count) {
      const first = sessions().sessions[0]
      for (let index = 0; index < count; index += 1) {
        const summary = createdSession(
          {
            cwd: `/Users/rs/work/project-${String(created.length + 1)}`,
            shell_mode: 'managed',
            environment_id: first?.environment_id,
            worker_profile: first?.worker_profile
          } as unknown as SessionCreateParams,
          created.length,
          stockShell
        )
        created.push(summary)
        records.startShell(summary.session_id)
      }
    },
    addWorkingSession() {
      const first = sessions().sessions[0]
      const summary = createdSession(
        {
          cwd: `/Users/rs/work/project-${String(created.length + 1)}`,
          shell_mode: 'managed',
          environment_id: first?.environment_id,
          worker_profile: first?.worker_profile
        } as unknown as SessionCreateParams,
        created.length,
        stockShell
      )
      // The listing says that an agent is busy; the session's worker holds none.
      created.push({ ...summary, application: 'Claude Code', application_state: 'agent_busy' })
      records.startShell(summary.session_id)
      return summary.session_id
    },
    setForeground(sessionId, application) {
      const index = created.findIndex((session) => session.session_id === sessionId)
      if (index < 0) throw new Error('No such created session')
      const session = created[index]
      if (application === null) {
        launching.foreground.delete(sessionId)
        launching.changePromptGeneration()
        created[index] = { ...session, application, application_state: 'shell_ready' }
      } else {
        launching.foreground.add(sessionId)
        const state = session.application === application ? session.application_state : null
        created[index] = { ...session, application, application_state: state }
      }
    },
    addShellSession() {
      const before = created.length
      controls.addSessions(1)
      return created[before]?.session_id ?? ''
    },
    reachAsPairedDevice() {
      pairedDevice = true
      publishConnection()
    },
    failNextSessionList(message) {
      sessionListFailure = message
    },
    failSessionListsWith(message) {
      sessionListsFailWith = message
    },
    failSessionListsByVersion(versionFit) {
      sessionListVersionFit = versionFit
    },
    failNextCapabilities(message) {
      capabilitiesFailure = message
    },
    reachAsPhone(options) {
      pairedDevice = true
      organisationHost = options?.organisation ?? false
      rights = options?.rights ?? []
      publishPairing({
        hosts: [
          {
            reference: 'studio-reference',
            in_use: true,
            name: options?.host ?? 'Studio',
            mark: '3fa9-1c07-b2e4-77ab',
            owner: rights.includes('host.manage'),
            authority: rights.includes('host.manage') ? 'owner' : 'shared sessions only',
            grant_expires_at_ms: null,
            in_contact: true
          }
        ]
      })
      // A device whose pairing holds no view of a session is refused the lists of them outright.
      const mayView = rights.includes('session.view')
      sessionListRefused = !mayView
      attentionReadEmpty = !mayView
      sharing.asPhone()
      publishConnection()
    },
    reachAsOwner() {
      pairedDevice = false
      organisationHost = false
      connected = true
      links += 1
      publishConnection()
    },
    changeDescriptionSetup(change) {
      descriptionSetup = { ...descriptionSetup, ...change }
    },
    descriptionConfigures,
    descriptionDownloads,
    releasedActions,
    readActions,
    failNextReceiptRead(actionId) {
      unavailableReceipt = actionId
    },
    readReceiptsAs(...states) {
      scriptedReceiptStates.push(...states)
    },
    get releaseAttempts() {
      return releaseAttempts
    },
    holdNextRelease() {
      let finish: () => void = () => undefined
      heldRelease = new Promise<void>((resolve) => {
        finish = resolve
      })
      return finish
    },
    failReleases(count, code = 'RESOURCE_UNAVAILABLE') {
      settleActionFails = count
      settleActionFailure = code
    },
    setRights(next) {
      rights = next
      // A session opened as the owner holds what the connection holds, and is told when it changes.
      for (const [sessionId, held] of openings) {
        if (held.scripted || held.standing.state !== 'open' || held.standing.via === 'share') continue
        tellStanding(sessionId, held.token, { ...held.standing, actions: next })
      }
      publishConnection()
    },
    images: imageControls,
    hold(read) {
      const waiting: (() => void)[] = []
      holds.set(read, waiting)
      const answer = (index: number) => {
        if (index < 0 || index >= waiting.length) return
        const settle = waiting[index]
        waiting[index] = answered
        settle()
      }
      return {
        get count() {
          return waiting.length
        },
        answer,
        release() {
          if (holds.get(read) === waiting) holds.delete(read)
          for (let index = 0; index < waiting.length; index += 1) answer(index)
        }
      }
    },
    leaveNextSendUnconfirmed() {
      nextSendUnconfirmed = true
    },
    leaveNextApprovalUnconfirmed() {
      nextApprovalUnconfirmed = true
    },
    holdMutation() {
      const waiting: (() => void)[] = []
      heldSends = waiting
      return {
        get count() {
          return waiting.length
        },
        release() {
          if (heldSends === waiting) heldSends = null
          for (const settle of waiting) settle()
        }
      }
    },
    holdSendsAsReceived() {
      holdingAsReceived = true
      return {
        get count() {
          return receivedActions.size
        },
        settle() {
          holdingAsReceived = false
          for (const action of receivedActions.values()) {
            if (action.state === 'received') action.state = 'applied'
          }
        }
      }
    },
    get submissions() {
      return submissions
    },
    get interrupts() {
      return interrupts
    },
    dropFiles(files) {
      for (const listener of dropListeners) listener(files)
    },
    savedExports,
    exportedArchives,
    exportedCasts,
    openedLinks,
    importedImages,
    holdImageImports() {
      let finish: () => void = () => undefined
      heldImports = new Promise<void>((resolve) => {
        finish = resolve
      })
      return finish
    },
    uploaded,
    pairedUploads,
    promptParams,
    queuedParams,
    hostDrafts: hostDrafts.controls,
    actions: issuedActions,
    grantPermission(capability) {
      granted.add(capability)
      capabilityRevision += 1
    },
    setChecks(change) {
      checks = { ...checks, ...change }
    },
    checkRuns,
    checkFiles,
    answerFileDialog(name) {
      dialogAnswer = name
    },
    revokePermission(capability) {
      granted.delete(capability)
      capabilityRevision += 1
    },
    setFileNominated(nominated) {
      fileNominated = nominated
      capabilityRevision += 1
    },
    setIdentityStable(stable) {
      identityStable = stable
    },
    setIdentityNames(names) {
      identityNames = names
    },
    setDesktop(desktop) {
      standingOn = desktop
    },
    openedPanes,
    setVoiceBrokerReachable(reachable) {
      voice.brokerReachable = reachable
    },
    refuseVoiceStart(reason) {
      voice.startRefusal = reason
    },
    makeVoiceStartUnconfirmed() {
      voice.startUnconfirmed = true
    },
    holdTheDeviceForStart(actionId) {
      voice.startHeldFor = actionId
    },
    changeVoiceScope() {
      voice.scope += 1
    },
    speechReachesTheHost(reaches) {
      speechReachesHost = reaches
    },
    standingVoiceGrant(actions, sessions) {
      voiceStanding = [...actions]
      if (sessions !== undefined) voiceStandingSessions = [...sessions]
    },
    changeVoiceRate(version, minorUnitsPerSecond) {
      voice.rate = { ...voice.rate, version, minor_units_per_second: minorUnitsPerSecond }
    },
    setVoiceTerms(state) {
      voice.terms = state
    },
    voiceStarts,
    setVoiceCapture(state) {
      if (voice.call) voice.call.capture = state
    },
    announceVoiceDelegation(delegationId, told = true, outcome = { state: 'not_done' }) {
      if (!voice.call) return
      voice.delegations.push({
        delegation_id: delegationId,
        offset_ms: 1_000 * (voice.delegations.length + 1),
        state: outcome.state,
        told,
        ...(outcome.cause === undefined ? {} : { cause: outcome.cause })
      })
    },
    endVoiceCall(ended) {
      voice.call = null
      voice.settingUp = false
      voice.ending = false
      voice.host = 'none'
      voice.ended = {
        ...endedBy('native_ended', 'The call ended on this device: from its notification, by the system, or at its time limit.', {
          kind: 'revoked',
          fence: { kind: 'not_owed' },
          broker_notified: true
        }),
        ...ended
      }
      // As the device does: the service's answer is still to come while the word is pending, and
      // what it did not confirm is owed.
      voice.finalising = voice.ended.broker === 'pending'
      if (voice.ended.broker === 'not_confirmed') oweServiceClose()
    },
    holdVoiceStart() {
      let release = () => {}
      heldStart = new Promise<void>((resolve) => {
        release = resolve
      })
      return release
    },
    settleVoiceBroker(broker) {
      if (voice.ended) voice.ended = { ...voice.ended, broker }
      voice.finalising = false
      if (broker === 'not_confirmed') oweServiceClose()
    },
    finaliseVoice(finalising) {
      voice.finalising = finalising
    },
    settingUpAVoiceCall() {
      voice.call = null
      voice.settingUp = true
      voice.ending = false
      voice.ended = null
      voice.delegations = []
      voice.host = 'none'
    },
    holdAVoiceCall(sessionIds = [SESSION_MAIN]) {
      voice.settingUp = false
      voice.ending = false
      const session = fakeVoiceSession(sessionIds, VOICE_NOW_MS + 1_800_000)
      voice.call = { session, capture: voice.startCapture, playing: true }
      voice.ended = null
      voice.delegations = []
      voice.host = 'reachable'
    },
    setVoiceHost(host) {
      voice.host = host
    },
    setVoiceProblems(problems) {
      voice.problems = problems
    },
    oweVoice(owed) {
      oweRevocation(owed)
    },
    settleOwedVoice() {
      voice.owed = voice.owed.filter((owed) => owed.kind !== 'revocation')
    },
    holdStop() {
      const held: { resolve: () => void; reject: (failure: unknown) => void }[] = []
      heldStops = held
      return {
        answer() {
          heldStops = null
          publishPairing({ invitation: null, state: { state: 'idle' } })
          for (const stop of held) stop.resolve()
        },
        refuse(words) {
          heldStops = null
          for (const stop of held) stop.reject(new FakeHostError('RESOURCE_UNAVAILABLE', words).toPayload())
        }
      }
    },
    stops,
    setPairing(change) {
      publishPairing(change)
      // A host the test named follows the pairing: another host in use is a choice, and a host the
      // pairing no longer lists is not one of the others.
      if (namedHost === undefined || change.hosts === undefined) return
      const using = pairing.hosts.find((host) => host.in_use)
      const named = namedHost
      if (using !== undefined && !(named?.kind === 'paired' && named.reference === using.reference)) {
        namedHost = { kind: 'paired', reference: using.reference, name: using.name }
        namedEpoch = (namedEpoch ?? 0) + 1
      }
      publishConnection()
    },
    setPush(view) {
      publishPush(view)
    },
    pushEnabled,
    pushEnabledAfter,
    pushPreviewChoices,
    pushLooks,
    routeNextTapTo(route) {
      routeNext = route
    },
    routeAsks,
    holdIntake(source) {
      let release = (): void => undefined
      intakeHolds.set(
        source,
        new Promise<void>((resolve) => {
          release = resolve
        })
      )
      return () => {
        release()
      }
    },
    setIntake(source, result) {
      intakeResults[source] = result
    },
    intakes,
    setCameraAccess(access) {
      cameraAccessNow.access = access
    },
    cameraAsked,
    settingsOpened,
    appLeft,
    pressBack() {
      for (const listener of [...backListeners]) listener()
    },
    keptAwake,
    startedCodes,
    startedReads,
    requestedOrigins,
    setConfirmations(view) {
      publishOwner({ hosts_known: true, ...view })
    },
    setReviewOutcome(outcome) {
      reviewOutcome = outcome
    },
    setupCalls,
    setSetup(list, review, result) {
      setup = list
      setupReview = review
      setupResult = result
    },
    reviewed,
    holdInboxHosts() {
      let release = () => {}
      holdingInboxHosts = new Promise<void>((resolve) => {
        release = resolve
      })
      return () => {
        release()
        holdingInboxHosts = Promise.resolve()
      }
    },
    holdRegistrations() {
      let complete = () => {}
      registering = new Promise((resolve) => {
        complete = resolve
      })
      return () => {
        complete()
        registering = Promise.resolve()
      }
    },
    presentTerminal(presentation, reason) {
      terminalPresentation = {
        presentation,
        reason: presentation === 'viewport' ? reason : undefined
      }
    },
    holdTerminalViews() {
      holdingTerminalViews = true
    },
    holdTerminalMoves() {
      holdingTerminalMoves = true
    },
    terminalWheel(wheel) {
      terminalWheel = wheel
    },
    terminalRowsAbove(allowed) {
      terminalRowsAbove = allowed
    },
    holdTerminalControl() {
      holdingTerminalControl = true
    },
    holdTerminalOpens() {
      let answer = () => {}
      terminalOpensAnswer = new Promise((resolve) => {
        answer = resolve
      })
      return () => {
        answer()
        terminalOpensAnswer = Promise.resolve()
      }
    },
    terminalViews
  }

  return { port: answeringAsNativeCodeDoes(port), controls }
}

/** What a held read's place holds once it has been answered. */
function answered(): void {
  // An answer is given once.
}

/**
 * The port with every refusal delivered the way native code delivers it.
 *
 * A command the desktop shell carries answers with a promise, and a refusal is that promise's
 * rejection: nothing is ever thrown before the promise exists. The methods above refuse by
 * throwing, which is the plainest way to write a refusal, so each is called here and a throw
 * becomes the rejection a page would receive. A scripted host that threw would let a page pass
 * against a failure shape no real host produces.
 */
function answeringAsNativeCodeDoes(port: HostPort): HostPort {
  const answering: Record<string, unknown> = {}
  for (const [name, method] of Object.entries(port) as [string, (...args: unknown[]) => unknown][]) {
    answering[name] = (...args: unknown[]): unknown => {
      try {
        return method(...args)
      } catch (refusal: unknown) {
        return new Promise((_, reject) => {
          // eslint-disable-next-line @typescript-eslint/prefer-promise-reject-errors -- a refusal is the data native code rejects with, never an Error
          reject(refusal)
        })
      }
    }
  }
  return answering as unknown as HostPort
}

/** The scripted call, held apart from the host's own state because it is this device's. */
interface VoiceState {
  call: {
    session: VoiceSessionDescriptor
    capture: string
    playing: boolean
  } | null
  /** The delegations the provider has announced to this call, as the call's owner records them. */
  delegations: VoiceDelegationRow[]
  /** Whether the host the call belongs to is reached. */
  host: string
  /** Whether the device is setting up a call that has no descriptor yet. */
  settingUp: boolean
  /** Whether what the device holds is being ended. */
  ending: boolean
  /** How the last call ended. */
  ended: VoiceEnded | null
  /** What a person is told before starting. */
  problems: readonly VoiceProblem[]
  /** What this device could not finish, which the host may still hold open. */
  owed: VoiceOwed[]
  /** Whether a call that ended has still to say what the voice service did about it. */
  finalising: boolean
  /** Whether the control socket to the voice service is carrying requests. */
  brokerReachable: boolean
  /** The reason a start answers `unavailable` with, when one is set. */
  startRefusal: string | null
  /** Whether the host answers a start with a typed `creation_unknown`, which the device keeps. */
  startUnconfirmed: boolean
  /** The earlier start that holds the device at the host, when one does. */
  startHeldFor: string | null
  /** The rate the service would charge a call started now. */
  rate: VoiceRate
  /** What the service tells this host about its terms. */
  terms: VoiceTermsState
  /** Which scope a call started now would be bound to; a grant change moves it on. */
  scope: number
  /** What the microphone of a call started now reports first. */
  startCapture: string
}

/**
 * The voice state a harness address asks this host to begin in.
 *
 * A browser reached only through an address, such as a simulator's browser opened on a URL with no
 * way to run script in it, can still be shown each state, because what the address configures is
 * this host: the screen still draws only what the host and the call answer. Three names, each
 * optional: `voice_terms` (`closed` or `unread`), `voice_capture` (the state a started call's
 * microphone reports) and `voice_broker` (`unreachable`).
 */
function voiceSeed(): { terms: VoiceTermsState; capture: string; brokerReachable: boolean } {
  const params = new URLSearchParams(typeof window === 'undefined' ? '' : window.location.search)
  const terms = params.get('voice_terms')
  return {
    terms:
      terms === 'closed' || terms === 'unread' || terms === 'own_key' || terms === 'own_key_unheld'
        ? terms
        : 'published',
    capture: params.get('voice_capture') ?? 'capturing',
    brokerReachable: params.get('voice_broker') !== 'unreachable'
  }
}

/**
 * The preparation this host answers for its current scope.
 *
 * The real host digests the sessions, the actions and the provider; this one names the scope's
 * generation, which changes exactly when the scope does.
 */
function preparedFor(voice: VoiceState): string {
  return `scope-${String(voice.scope)}`
}

/**
 * What the managed service tells a host about its terms, or that the host's provider is the
 * owner's own account (`own_key`, and `own_key_unheld` when the host holds no key for it).
 */
export type VoiceTermsState = 'published' | 'closed' | 'unread' | 'own_key' | 'own_key_unheld'

/** What the call this device is holding is doing. */
function voiceCallState(voice: VoiceState): VoiceCallState {
  const running = voice.call
  // What has lapsed is forgotten, as the device forgets it, but for a call left to the host, which
  // the device keeps until the host says the call is closed.
  const left = {
    ended: voice.ended,
    problems: voice.problems,
    owed: voice.owed.filter((owed) => owed.kind === 'host_close' || owed.until_ms > Date.now()),
    finalising: voice.finalising
  }
  if (!running) {
    return {
      running: false,
      setting_up: voice.settingUp,
      ending: voice.settingUp && voice.ending,
      capture: 'idle',
      playing: false,
      control: 'none',
      host: 'none',
      session: null,
      delegations: voice.delegations,
      ...left
    }
  }
  return {
    running: true,
    setting_up: false,
    ending: false,
    capture: running.capture,
    playing: running.playing,
    control: voice.brokerReachable ? 'connected' : 'unreachable',
    host: voice.host,
    // The provider's answer holds the call's ICE credentials, and is native code's alone.
    session: { ...running.session, answer_sdp: '' },
    delegations: voice.delegations,
    ...left
  }
}

/** What a barrier, or the lack of one, shows of a fence, as the page is given it. */
function voiceFence(barrier: VoiceStopResult['barrier']): VoiceFence {
  return barrier === null ? { kind: 'not_owed' } : { kind: 'barrier', barrier }
}

/** How a call ended, as the call's owner records it. */
function endedBy(cause: string, words: string, host: VoiceEnded['host']): VoiceEnded {
  return { cause, words, closed_locally: true, host, broker: 'closed_by_host' }
}

/** The content classes section 15 ¶12 leaves out of the default context. */
const VOICE_EXCLUDED_CLASSES = ['environment_variables', 'terminal_scrollback'] as const

/**
 * What this host answers before a call exists, apart from the managed service's terms.
 *
 * The scope is the host's own: its grants, its selection and its cap.
 */
/** The managed broker the fake host's voice calls are brokered through. */
const VOICE_BROKER_ORIGIN = 'https://reach.kala.to'

const VOICE_SCOPE: Omit<VoicePrepareResult, 'provider' | 'prepared'> = {
  session_ids: [SESSION_MAIN],
  statement: {
    actions: ['brief', 'compose_prompt', 'navigate', 'status'],
    statements: [
      'Summarise what a session is doing.',
      'Compose a prompt for you to send.',
      'Move between the sessions this call may reach.',
      'Report the state of a session.'
    ],
    unlocked_screen_actions: []
  },
  excluded: [...VOICE_EXCLUDED_CLASSES],
  selected: [],
  token_cap: 8000,
  message_count: 20
}

/** The action a person may add to the default grant, in the protocol's own sentence. */
const VOICE_OPTIONAL_CLOSE: VoiceScopeAction = {
  action: 'close_session',
  sentence: 'Close a session, after a confirmation on an unlocked screen.',
  needs_unlocked_screen: true
}

/** What a grant of `actions` states, as the host's answer does. */
function statementOf(actions: readonly VoiceAction[]): VoiceGrantResult['statement'] {
  const sentences = [...VOICE_DEFAULT_SCOPE.actions, VOICE_OPTIONAL_CLOSE]
  return {
    actions: [...actions],
    statements: actions.map((action) => sentences.find((each) => each.action === action)?.sentence ?? ''),
    unlocked_screen_actions: sentences
      .filter((each) => each.needs_unlocked_screen && actions.includes(each.action))
      .map((each) => each.action)
  }
}

/** What allowing voice permits by default, in the protocol's own sentences. */
const VOICE_DEFAULT_SCOPE: Omit<VoiceScope, 'optional'> = {
  actions: [
    {
      action: 'navigate',
      sentence: 'Move between the sessions this grant covers.',
      needs_unlocked_screen: false
    },
    {
      action: 'status',
      sentence: 'Read what a session is doing.',
      needs_unlocked_screen: false
    },
    {
      action: 'brief',
      sentence: 'Hear a briefing built from the selected context.',
      needs_unlocked_screen: false
    },
    {
      action: 'compose_prompt',
      sentence: 'Compose a prompt without submitting it.',
      needs_unlocked_screen: false
    }
  ]
}

/**
 * The managed service's terms, as the deployed service publishes them.
 *
 * The wordings are the deployment's own and reach the screen through the host unchanged, which is
 * the point: the screen carries no second wording of any of them.
 */
/**
 * What a host whose voice provider is the owner's own account says before a call, in its own words:
 * the screen draws the list and decides none of it.
 */
const VOICE_OWN_KEY = {
  model: 'gpt-live-1',
  disclosure: [
    'This call runs on the OpenAI key set on this host. Only a device that you have given host-management authority on this host can start a call on it.',
    'OpenAI processes the audio and the context this host selects, under your agreement with OpenAI and at your cost. Transcripts of the call reach this host, which discards them.',
    "KalaReach's voice service is not used for this call.",
    'This host keeps the key in its secret store and sends it only to OpenAI.',
    'A call may run past 30 minutes if this host stops, loses its network or cannot confirm the close, and OpenAI may keep charging your account until it ends the call; the host tries to close it again when it restarts.',
    'A device that loses host-management authority during a call keeps that call until it ends; remove the key to end it.',
    "The host-management authority is the right that decides whose OpenAI key a call uses; what a call may do on this host is decided by the voice grant and the device's own grant, as for every voice call."
  ]
} as const

const VOICE_TERMS: VoiceManagedTerms = {
  enabled: true,
  model: 'gpt-live-1',
  disclosure: [
    'Audio travels directly between this device and the provider, not through this service.',
    'The provider and this service can process the speech and the context the host selects.',
    "This service's own channel to the provider still receives transcripts and copies of the audio. They are discarded before telemetry and never stored, which reduces what is kept rather than making it unreadable.",
    'Selected context and host results are sent as bounded requests. What the host selected can include project text, and this service and the provider both see it.',
    'A statement from the model that you confirmed something is not a confirmation. Actions that need one ask for it on the unlocked screen of this device.'
  ],
  admission_note:
    'The model received this context. It is not evidence that a host action ran or that audio was played; host action receipts are the authority for that.',
  delegation_note:
    'A provider delegation identifier is correlation data. It carries no authority and no task text; submit the delegation to the host over the device connection, where it is checked normally.',
  alternatives: [
    'Your own provider credential, configured in the service settings, which uses no managed credit.',
    'The coding agent already running on the host, reached by typing rather than speaking.',
    'The session itself, which is unaffected: a voice session can stop while the agent continues.'
  ],
  rate: { version: '2026-09-a', minor_units_per_second: '1', minimum_seconds: 15, currency: 'usd' },
  maximum_session_seconds: 1800,
  minimum_request_seconds: 60,
  heartbeat_seconds: 20,
  context_bytes: 500
}

/** The running voice session this host answers a start with. */
function fakeVoiceSession(
  sessionIds: readonly string[],
  closesAtMs: number,
  ownKey = false
): VoiceSessionDescriptor {
  return {
    voice_session_id: VOICE_SESSION,
    grant_id: VOICE_GRANT,
    statement: VOICE_SCOPE.statement,
    session_ids: sessionIds.length > 0 ? [...sessionIds] : [SESSION_MAIN],
    call_id: 'call-7f3a',
    provider_session_id: 'sess_7f3a',
    answer_sdp: 'v=0\r\no=- 0 0 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\n',
    model: VOICE_TERMS.model,
    control: ownKey
      ? { host: { heartbeat_seconds: 20 } }
      : {
          broker: {
            origin: VOICE_BROKER_ORIGIN,
            control_path: '/api/voice/sessions/call-7f3a/control',
            heartbeat_seconds: 20
          }
        },
    closes_at_ms: String(closesAtMs),
    disclosure: ownKey ? [...VOICE_OWN_KEY.disclosure] : VOICE_TERMS.disclosure
  }
}

/** The selection this host hands back for one call to send on. */
function fakeVoiceContext(voiceSessionId: string, sessionId: string): VoiceContextResult {
  return {
    voice_session_id: voiceSessionId,
    session_id: sessionId,
    selection: {
      session_description: 'Building the release',
      working_directory: '~/work/kalareach',
      active_application: 'the agent',
      pending_decisions: ['One approval is waiting.'],
      recent_messages: ['The build finished.'],
      selected: [],
      secrets_stripped: 0,
      stripping_note: '',
      text_tokens: 140,
      truncated: false
    },
    provenance: {
      from_ms: String(VOICE_NOW_MS - 3_600_000),
      to_ms: String(VOICE_NOW_MS),
      resources: [sessionId]
    },
    withheld: [],
    disclosure: VOICE_TERMS.disclosure
  }
}

function hostInfo(): HostInfoResult {
  return {
    boot_identity: { source: 'macos_boot_session_uuid', value: 'b-1' },
    build_id: '0.1.0+test',
    default_worker_profile: 'desktop_bound',
    environment_id: ENVIRONMENT,
    generation: '4',
    live_sessions: '3',
    protocol_version: { major: 1, minor: 0 },
    session_limit: '20',
    started_at_ms: String(FAKE_NOW_MS - 7_200_000)
  } as unknown as HostInfoResult
}

function environments(environmentId: string = ENVIRONMENT, label: string | null = null): EnvironmentListResult {
  return {
    environments: [
      {
        arch: 'aarch64',
        environment_id: environmentId,
        label: label ?? 'studio · macOS',
        live_sessions: '3',
        os: 'macos',
        os_user: 'rs',
        runtime_directory: '/Users/rs/Library/Application Support/KalaReach/run',
        state_directory: '/Users/rs/Library/Application Support/KalaReach/state'
      }
    ]
  }
}

function sessions(): SessionListResult {
  const base = {
    closure: null,
    created_at_ms: String(FAKE_NOW_MS - 3_600_000),
    desktop: { bound: true, desktop_session_id: 'd-1' },
    dimensions: { columns: '120', rows: '40' },
    environment_id: ENVIRONMENT,
    root_process: { pid: '4102', started_at_ms: String(FAKE_NOW_MS - 3_600_000) },
    session_epoch: '1',
    shell_mode: 'managed' as const,
    shell_path: '/bin/zsh',
    worker_profile: 'desktop_bound' as const
  }
  return {
    sessions: [
      {
        ...base,
        application: 'Claude Code',
        application_state: 'awaiting_approval',
        attachment_count: '2',
        cwd: '/Users/rs/work/kalareach',
        display_number: '1',
        session_id: SESSION_MAIN,
        state: 'live'
      },
      {
        ...base,
        application: 'Codex',
        application_state: 'agent_busy',
        attachment_count: '1',
        cwd: '/Users/rs/work/kalareach-web',
        display_number: '2',
        session_id: SESSION_BUILD,
        state: 'live'
      },
      {
        ...base,
        application_state: null,
        attachment_count: '0',
        cwd: '/Users/rs/work/notes',
        display_number: '3',
        session_id: SESSION_OFFLINE,
        state: 'live'
      }
    ]
  } as unknown as SessionListResult
}

/** One session in a listing. */
type SessionSummaryOf = SessionListResult['sessions'][number]

/**
 * The title the host gives a session before anything else describes it: the name of its folder, or
 * for a folder with no name of its own (the root) the session's number, as the host does.
 */
function metadataTitle(session: SessionSummaryOf): string {
  return session.cwd.split('/').filter(Boolean).pop() ?? `Session ${session.display_number}`
}

/**
 * The session a creation made, as the host reports it: running the shell the mode asked for, in
 * the directory the request named, with nothing attached yet.
 */
function createdSession(
  params: SessionCreateParams,
  before: number,
  stockShell: LaunchShell
): SessionSummaryOf {
  const number = 4 + before
  return {
    application_state: 'shell_ready',
    attachment_count: '0',
    closure: null,
    created_at_ms: String(FAKE_NOW_MS),
    cwd: params.cwd ?? '/',
    desktop: { bound: true, desktop_session_id: 'd-1' },
    dimensions: params.dimensions ?? { columns: '120', rows: '40' },
    display_number: String(number),
    environment_id: params.environment_id,
    root_process: { pid: String(5000 + number), started_at_ms: String(FAKE_NOW_MS) },
    session_epoch: '1',
    session_id: `8a7b6c50-22bb-4c3d-8e4f-${String(200 + number).padStart(12, '0')}`,
    shell_mode: params.shell_mode,
    // A managed session runs the qualified package; a stock one runs the system's own shell.
    shell_path:
      params.shell_mode === 'managed'
        ? '/Users/rs/Library/Application Support/KalaReach/shells/zsh/bin/zsh'
        : STOCK_SHELL_PATHS[stockShell],
    state: 'live',
    worker_profile: params.worker_profile
  } as unknown as SessionSummaryOf
}

/** A fake view, and the handle the page holds for it. */
type HeldTerminalView = FakeTerminalView & { readonly handle: TerminalView }

let terminalViewCount = 0

/** One raw terminal view, publishing to `listener` what the test tells it to. */
function fakeTerminalView(
  sessionId: string,
  grid: TerminalGrid,
  listener: (state: TerminalViewState) => void,
  presented: {
    readonly presentation: TerminalPresentationMode | null
    readonly reason: PresentationReason | undefined
  },
  held: {
    readonly holdingMoves: boolean
    readonly holdingControl: boolean
    readonly wheel: TerminalWheel
    readonly rowsAbove: boolean
  } = { holdingMoves: false, holdingControl: false, wheel: 'reaches', rowsAbove: true },
  launch: {
    readonly foreground: () => number
    readonly contact: () => string | undefined
    readonly read: (controls: boolean) => Promise<LaunchSurfaceReading>
    readonly press: (controls: boolean, press: LaunchPress) => Promise<ShellLaunchResult>
    /** The view's lease on the session's input was granted. */
    readonly took: () => void
  } = {
    foreground: () => 0,
    contact: () => '',
    read: () => Promise.resolve({ state: 'not_served' }),
    press: () => refused('LEASE_LOST', 'This view does not control the program.'),
    took: () => undefined
  },
  anchor: TerminalAnchor | null = null
): HeldTerminalView {
  terminalViewCount += 1
  const grids: TerminalGrid[] = [grid]
  const moves: TerminalMove[] = []
  const inputs: TerminalInput[] = []
  let closed = false
  let ended = false
  // Where the window is, and the newest move that put it there.
  let place: TerminalPlace = HOME
  let applied = 0
  // A view opened with a place restores it before it shows anything: moves made meanwhile wait behind
  // the restore, as in native code, and the first screen settles all of them. A return to the live
  // screen drops the pans made before it and the restore with them; the pans made after it follow it.
  let restoring = anchor !== null
  let wentLive = false
  let taken = 0
  let queued: TerminalMove[] = []
  const session = fakeScreenOf(sessionId, held.rowsAbove)
  // The anchor and the return place of a window at `at`, as native code mints them from its screen:
  // none for the live screen's first line and column, where a view starts.
  const anchorOf = (at: TerminalPlace): TerminalAnchor | null => {
    if (at.above === 0 && at.line === 0 && at.column === 0) return null
    const row = at.above > 0 ? session.history.length - at.above : null
    return {
      row: row === null ? null : String(row),
      line: at.line,
      column: at.column,
      buffer: 'primary',
      columns: session.columns,
      generation: '1',
      fingerprint: row === null ? null : String((session.history[row] ?? '').length)
    }
  }
  const liveOf = (at: TerminalPlace): TerminalAnchor | null =>
    anchorOf({ column: at.column, line: at.above > 0 ? 0 : at.line, above: 0 })
  const anchorPlace = (): TerminalPlace => {
    if (anchor === null) return HOME
    const row = anchor.row === null ? null : Number(anchor.row)
    return heldInside(
      sessionId,
      grids.at(-1) ?? grid,
      row === null
        ? { column: anchor.column, line: anchor.line, above: 0 }
        : { column: anchor.column, line: 0, above: Math.max(0, session.history.length - row) },
      held.rowsAbove
    )
  }
  const livePlace = (): TerminalPlace => {
    const at = anchorPlace()
    return { column: at.column, line: at.above > 0 ? 0 : at.line, above: 0 }
  }
  // The first screen ends the restore. A note says it did not land on the anchor's place, and the
  // pans made behind it are then not made, as the origin rule of native code has it; they are
  // settled all the same. Without a note the restore landed, or the person's return went first.
  const resolve = (note: TerminalNote | undefined) => {
    if (!restoring) return
    restoring = false
    place = wentLive ? livePlace() : anchorPlace()
    if (!wentLive && note === 'unavailable') place = HOME
    if (!wentLive && note === 'gone') place = { column: 0, line: 0, above: session.history.length }
    if (note === undefined || wentLive) {
      for (const move of queued) place = moved(sessionId, grids.at(-1) ?? grid, place, move, held.rowsAbove)
    }
    queued = []
    applied = Math.max(applied, taken)
  }
  // Control, kept as native code keeps the session's input lease: the page's newest control request,
  // whether it asks for control and nothing has ended it since, whether the lease is held, whether an
  // acquire is in flight, and why control last ended or was refused.
  let asked = 0
  let wanted = false
  let leased = false
  let acquiring: { shortcut?: PhoneShortcut; epoch: number | null } | null = null
  let endedWhy: string | null = null
  // The session's input lease as the host shows it to this view: whether another connection holds it, and
  // its epoch. A change of holder that a test makes and a granted take move the epoch; a release, a loss and a
  // close do not, so this is a limited model of the conditional take. A take that is only where the lease is
  // free reads both when it is made and quotes the epoch it read, as native code does on the view's own link.
  let otherHolds = false
  let leaseEpoch = 1
  let requested: PhoneShortcut | undefined
  let cancelledThrough = 0
  let latest: PhoneShortcut | undefined
  const same = (a?: PhoneShortcut, b?: PhoneShortcut) => a?.shortcut === b?.shortcut &&
    a?.expected_contact === b?.expected_contact && a?.expected_foreground === b?.expected_foreground
  const admit = (attempt: PhoneShortcut) => {
    if (!latest || latest.shortcut < attempt.shortcut) latest = attempt
  }
  const invalid = (attempt: PhoneShortcut): string | null => {
    if (attempt.expected_foreground !== launch.foreground()) return PAUSED_START
    if (!same(latest, attempt) || attempt.expected_contact !== launch.contact() || attempt.shortcut <= cancelledThrough) return CANCELLED_START
    return null
  }
  const controlNow = (): TerminalControl => ({
    number: asked,
    state: !wanted ? 'watching' : leased ? 'controlling' : 'taking',
    ended: endedWhy
  })
  const attachment: AttachmentSummary = {
    attached_at_ms: String(FAKE_NOW_MS),
    attachment_id: `a77ac4ed-0000-4000-8000-${String(terminalViewCount).padStart(12, '0')}`,
    claim_geometry: false,
    dimensions: { columns: String(grid.columns), rows: String(grid.rows) },
    granted: ['observe_terminal', 'input'],
    mode: 'terminal',
    ordinal: String(3 + terminalViewCount),
    presentation: presented.presentation,
    // Left out when there is none, as the host writes it.
    ...(presented.reason === undefined ? {} : { presentation_reason: presented.reason }),
    terminal_profile_id: 'kalareach-companion'
  }
  let last: TerminalViewState | null = null
  let launchReads = 0
  let launchReadsWhileOpening = 0
  const publish = (state: TerminalViewState) => {
    if (closed) return
    last = state
    listener(state)
  }
  // How the program reads the wheel now: as the view opened with, until a test changes it.
  let wheelNow = held.wheel
  const screenAt = () => ({
    ...terminalScreen(sessionId, grids.at(-1) ?? grid, place, held.rowsAbove),
    wheel: wheelNow
  })
  // What the last screen a test had shown set apart from the host's own drawing: a later frame at a
  // new size keeps it.
  let shownApart: Partial<TerminalScreen> = {}
  // A change of control is told with the state the page was last sent, once native code's task has
  // taken the request: after the call that made it has answered, as the view's own channel carries it.
  const controlChanged = () => {
    setTimeout(() => {
      if (last === null || last.state === 'ended' || ended) return
      publish({ ...last, control: controlNow() })
    }, 0)
  }
  const beginTake = () => {
    if (requested !== undefined && otherHolds) {
      wanted = false
      endedWhy = HELD_ELSEWHERE
      controlChanged()
      return
    }
    acquiring = requested === undefined ? { epoch: null } : { shortcut: requested, epoch: leaseEpoch }
    if (!held.holdingControl) setTimeout(() => { answerTake(true) }, 0)
  }
  const answerTake = (granted: boolean, reason = '') => {
    if (!acquiring) return
    const { shortcut, epoch: quotedEpoch } = acquiring
    acquiring = null
    if (!wanted) return
    const reasonNow = requested && invalid(requested)
    if (reasonNow) {
      wanted = false
      endedWhy = reasonNow
      controlChanged()
      return
    }
    // The host refuses an acquire that quotes an epoch that has moved on, whatever the test grants.
    const moved = quotedEpoch !== null && quotedEpoch !== leaseEpoch
    if ((!granted || moved) && !same(shortcut, requested)) {
      beginTake()
      return
    }
    if (granted && !moved) {
      // A takeover moves the epoch, and whoever held the lease loses it.
      leaseEpoch += 1
      otherHolds = false
      // As in Lease::acquired, a manual take can use any grant. A shortcut needs its own grant.
      if (requested !== undefined && !same(shortcut, requested)) {
        beginTake()
        return
      }
      leased = true
      // A view that has ended or been closed took nothing from the computer, whenever its pending take is answered.
      if (!closed && !ended) launch.took()
    } else {
      wanted = false
      endedWhy = `This view cannot take control: ${granted ? LEASE_MOVED_ON : reason}`
    }
    controlChanged()
  }
  return {
    sessionId,
    get grids() {
      return grids
    },
    get closed() {
      return closed
    },
    get ended() {
      return ended
    },
    attachment,
    anchor,
    get moves() {
      return moves
    },
    get inputs() {
      return inputs
    },
    get control() {
      return controlNow()
    },
    get launchReads() {
      return launchReads
    },
    get launchReadsWhileOpening() {
      return launchReadsWhileOpening
    },
    grantControl() {
      answerTake(true)
    },
    refuseControl(reason) {
      answerTake(false, reason)
    },
    anotherHolds(holds) {
      if (otherHolds === holds) return
      otherHolds = holds
      leaseEpoch += 1
    },
    loseControl(reason = LOST_CONTROL) {
      if (!leased) return
      leased = false
      wanted = false
      endedWhy = reason
      controlChanged()
    },
    attach() {
      publish({ state: 'waiting', attachment, settled: applied, control: controlNow() })
    },
    show(screen, settled, note) {
      resolve(note)
      shownApart = screen ?? {}
      publish({
        state: 'showing',
        attachment,
        screen: { ...screenAt(), ...screen },
        settled: settled ?? applied,
        control: controlNow(),
        anchor: anchorOf(place),
        live: liveOf(place),
        note: note ?? null
      })
    },
    wait(settled) {
      publish({ state: 'waiting', attachment, settled: settled ?? applied, control: controlNow() })
    },
    readWheel(wheel) {
      wheelNow = wheel
      shownApart = { ...shownApart, wheel }
      if (last === null || last.state !== 'showing' || closed || ended) return
      publish({ ...last, screen: { ...last.screen, wheel } })
    },
    end(reason) {
      ended = true
      publish({ state: 'ended', reason })
    },
    publish,
    deliverInFlight: listener,
    handle: {
      // The size the page's port sends, read as native code reads it: one it refuses changes nothing.
      resize: (next) => {
        const args = viewSizeArguments(next)
        const undecoded = undecodable('terminal_view_resize', args, [
          ['columns', anInteger(U64)],
          ['rows', anInteger(U64)]
        ])
        if (undecoded !== null) return undecoded
        const refusal = sizeRefusal(args.columns, args.rows)
        if (refusal !== null) return refused('INVALID_ARGUMENT', refusal)
        const size = { columns: args.columns, rows: args.rows }
        const before = grids.at(-1) ?? grid
        grids.push(size)
        // The host holds the window inside what a window of the new size can reach.
        place = heldInside(sessionId, size, place, held.rowsAbove)
        // A view that shows draws its screen again at a size it is told that differs from the last,
        // after the call has answered, as the view's own channel carries it.
        if (size.columns !== before.columns || size.rows !== before.rows) {
          setTimeout(() => {
            if (last === null || last.state !== 'showing' || closed || ended) return
            publish({ ...last, screen: { ...screenAt(), ...shownApart } })
          }, 0)
        }
        return Promise.resolve()
      },
      // The move the page's port sends, read as native code reads it: one it refuses is neither
      // recorded nor applied. Native code applies a move, has the host draw the window there, and
      // says the move is settled with that screen. A view whose moves are held records them and
      // waits for the test; a view that has ended, or a move not numbered after the last, takes
      // nothing, and a screen drawn for a view that ends before it is sent is never sent.
      move: (next) => {
        const args = viewMoveArguments(next)
        const undecoded = undecodable('terminal_view_move', args, [
          ['number', anInteger(U64)],
          ['across', anInteger(I64)],
          ['down', anInteger(I64)],
          ['live', aBoolean]
        ])
        if (undecoded !== null) return undecoded
        const asked: TerminalMove = args.live
          ? { number: args.number, live: true }
          : { number: args.number, across: args.across, down: args.down }
        moves.push(asked)
        if (restoring) {
          if (!closed && !ended && asked.number > taken) {
            taken = asked.number
            if ('live' in asked) {
              // The pans made before it are not made, and native code tells the page so at once, with
              // a waiting state that settles them: the page removes no pan itself.
              const before = queued.at(-1)?.number
              wentLive = true
              queued = []
              if (before !== undefined) {
                publish({ state: 'waiting', attachment, settled: before, control: controlNow() })
              }
            } else {
              queued.push(asked)
            }
          }
        } else if (!held.holdingMoves && !closed && !ended && asked.number > applied) {
          place = moved(sessionId, grids.at(-1) ?? grid, place, asked, held.rowsAbove)
          applied = asked.number
          setTimeout(() => {
            if (ended) return
            publish({
              state: 'showing',
              attachment,
              screen: screenAt(),
              settled: applied,
              control: controlNow(),
              anchor: anchorOf(place),
              live: liveOf(place),
              note: null
            })
          }, 0)
        }
        return Promise.resolve()
      },
      // Read as native code reads it: anything that is not the view's input shape is refused before
      // anything happens, and a wheel turn, a key, text or a paste only goes while the view controls
      // the program under the take it names. A key, text or paste also needs the session's screen,
      // which says how the program reads keys: before the view holds one it is refused, and the view
      // keeps control.
      input: (next) => {
        const input = readTerminalInput(next)
        if (typeof input === 'string') {
          return refused('INVALID_ARGUMENT', `those are not this operation's parameters: ${input}`)
        }
        if (closed || ended) return refused('LEASE_LOST', 'This view has ended, and took nothing.')
        switch (input.kind) {
          case 'take':
          case 'release': {
            const conditional = input.kind === 'take' && input.only_if_free ? input : undefined
            if (conditional) admit(conditional)
            if (input.number <= asked) return Promise.resolve()
            requested = conditional
            asked = input.number
            wanted = input.kind === 'take'
            endedWhy = null
            if (!wanted) leased = false
            // A held lease follows the new number. A pending grant checks the pause at its answer.
            const reason = requested && invalid(requested)
            if (!leased && !acquiring && reason) {
              wanted = false
              endedWhy = reason
              controlChanged()
              return Promise.resolve()
            }
            inputs.push(input)
            controlChanged()
            if (wanted && !leased && !acquiring) beginTake()
            return Promise.resolve()
          }
          case 'wheel':
          case 'key':
          case 'text':
          case 'paste':
            if (!(wanted && leased && input.take === asked)) {
              return refused('LEASE_LOST', 'This view does not control the program.')
            }
            if (input.kind !== 'wheel' && last?.state !== 'showing') {
              const what = input.kind === 'key' ? 'That key' : input.kind === 'text' ? 'That text' : 'That paste'
              return refused(
                'INPUT_INCOMPATIBLE',
                `${what} did not reach the program: the view is waiting for the session's screen.`
              )
            }
            inputs.push(input)
            return Promise.resolve()
        }
      },
      // Read and pressed on this view's own link, which holds the session's input while the view
      // controls the program. A view that has ended answers nothing.
      launchSurface: () => {
        launchReads += 1
        if (last === null) launchReadsWhileOpening += 1
        return closed || ended
          ? refused('TERMINAL_UNAVAILABLE', 'This view has ended.')
          : last === null
            ? refused('TERMINAL_UNAVAILABLE', 'This view is still opening.')
            : launch.read(wanted && leased)
      },
      cancelShortcut: (through) => {
        cancelledThrough = Math.max(cancelledThrough, through)
        if (wanted && !leased && requested && requested.shortcut <= cancelledThrough) {
          wanted = false
          endedWhy = invalid(requested)
          controlChanged()
        }
        return Promise.resolve()
      },
      launch: (press) => {
        if (closed || ended) return refused('LEASE_LOST', 'This view has ended, and took nothing.')
        if (last === null) return refused('TERMINAL_UNAVAILABLE', 'This view is still opening.')
        if (press.shortcut !== undefined) {
          admit(press)
          const reason = invalid(press)
          if (reason || press.expected_take !== asked) {
            return refused('TERMINAL_UNAVAILABLE', reason ?? CANCELLED_START)
          }
        }
        return launch.press(wanted && leased, press)
      },
      close: () => {
        closed = true
        return Promise.resolve()
      }
    }
  }
}

/** What native code says when control ends at a write the session refused because the lease moved. */
export const LOST_CONTROL = 'Control ended: another view took it, or the program changed how it reads keys.'

/** What the host says when a take quotes an epoch that has moved on. */
const LEASE_MOVED_ON = 'the input lease has moved on'
const PAUSED_START = 'Start cancelled because the app paused.'
const CANCELLED_START = 'Start cancelled because control changed.'

/** What native code says where a take's own read of the lease shows that another holds the input. */
const HELD_ELSEWHERE = "Another connection holds this terminal's input."

/** The most wheel turns one input carries, as native code reads it. */
const MAX_TURNS = 1024

/** The most bytes of text one input carries: one input frame. */
const MAX_TEXT_BYTES = 64 * 1024

/** The most bytes of a paste one input carries: one input frame less bracketed paste's delimiters. */
const MAX_PASTE_BYTES = MAX_TEXT_BYTES - 12

/** The keypad codes native code reads, by the platform's names for them. */
const KEYPAD: readonly string[] = [
  ...Array.from({ length: 10 }, (_, digit) => `Numpad${digit}`),
  'NumpadDecimal',
  'NumpadComma',
  'NumpadDivide',
  'NumpadMultiply',
  'NumpadSubtract',
  'NumpadAdd',
  'NumpadEqual',
  'NumpadEnter'
]

/** Whether a code point is a control character, as native code's `char::is_control` says. */
function controlCharacter(point: number): boolean {
  return point <= 0x1f || (point >= 0x7f && point <= 0x9f)
}

/** A refusal of a view's handle, as native code rejects with it. */
function refused(code: string, message: string, startAgainFor?: string): Promise<never> {
  return new Promise((_, reject) => {
    // eslint-disable-next-line @typescript-eslint/prefer-promise-reject-errors -- a refusal is the data native code rejects with, never an Error
    reject(new FakeHostError(code, message, 'nothing', startAgainFor).toPayload())
  })
}

/** The most columns, rows and cells a terminal may have, all three at once (section 8). */
const MAX_COLUMNS = 2048
const MAX_ROWS = 1024
const MAX_CELLS = 262_144

/** One of native code's integer types, by its name and the least and greatest values it holds. */
interface IntegerType {
  readonly name: string
  readonly least: bigint
  readonly greatest: bigint
}

const U32: IntegerType = { name: 'u32', least: 0n, greatest: 2n ** 32n - 1n }
const U64: IntegerType = { name: 'u64', least: 0n, greatest: 2n ** 64n - 1n }
const I32: IntegerType = { name: 'i32', least: -(2n ** 31n), greatest: 2n ** 31n - 1n }
const I64: IntegerType = { name: 'i64', least: -(2n ** 63n), greatest: 2n ** 63n - 1n }

/**
 * A number as native code's decoder holds the JSON the page's port writes for it: the port writes
 * its shortest decimal form, and digits alone that fit a 64-bit integer, signed or unsigned, are an
 * integer; anything else, a fraction, an exponent or digits past 64 bits, is a floating point
 * number. NaN and the infinities are written as null, which is none.
 */
function asDecoded(value: number): { readonly integer: bigint } | { readonly float: number } | null {
  const text = JSON.stringify(value)
  if (text === 'null') return null
  if (/^-?\d+$/.test(text)) {
    const integer = BigInt(text)
    if (integer >= I64.least && integer <= U64.greatest) return { integer }
  }
  return { float: Number(text) }
}

/**
 * A floating point number in the form native code's decoder writes one: the shortest digits that
 * read back as the number, plain with a decimal point (`1000.0`, `0.00001`) for a magnitude from
 * one hundred thousandth up to but not including 1e16, and otherwise a mantissa and an exponent with
 * its sign (`1e+22`, `1.5e-7`). The digits are JavaScript's shortest form for the number, which are
 * the decoder's, unless the decoder's own reading of the number differs in the last place.
 */
function asFloatWords(value: number): string {
  const magnitude = Math.abs(value)
  const sign = value < 0 || Object.is(value, -0) ? '-' : ''
  const [mantissa = '0', power = '0'] = magnitude.toExponential().split('e')
  const exponent = Number(power)
  if (magnitude !== 0 && (magnitude < 1e-5 || magnitude >= 1e16)) {
    return `${sign}${mantissa}e${exponent < 0 ? '-' : '+'}${Math.abs(exponent)}`
  }
  const digits = mantissa.replace('.', '')
  const point = exponent + 1
  const written =
    point >= digits.length
      ? digits + '0'.repeat(point - digits.length)
      : point <= 0
        ? `0.${'0'.repeat(-point)}${digits}`
        : `${digits.slice(0, point)}.${digits.slice(point)}`
  return `${sign}${written.includes('.') ? written : `${written}.0`}`
}

/**
 * How native code's decoder names a value it did not expect, in its words for every kind of value,
 * with the digits of a floating point number as `asFloatWords` gives them and a string escaped as
 * JSON escapes it, where the decoder escapes a control character in its own way.
 */
function unexpected(value: unknown): string {
  if (typeof value === 'boolean') return `boolean \`${value}\``
  if (typeof value === 'string') return `string ${JSON.stringify(value)}`
  if (typeof value === 'number') {
    const decoded = asDecoded(value)
    if (decoded === null) return 'unit value'
    return 'integer' in decoded
      ? `integer \`${decoded.integer}\``
      : `floating point \`${asFloatWords(decoded.float)}\``
  }
  if (typeof value === 'object' && value !== null) return Array.isArray(value) ? 'sequence' : 'map'
  return 'unit value'
}

/**
 * Why native code's decoder does not read `value` as an integer of `type`, in its words, or null
 * when it does: it takes an integer within the type's range, and a number past
 * Number.MAX_SAFE_INTEGER is read like any other.
 */
function notInteger(type: IntegerType, value: unknown): string | null {
  const decoded = typeof value === 'number' ? asDecoded(value) : null
  if (decoded === null || !('integer' in decoded)) {
    return `invalid type: ${unexpected(value)}, expected ${type.name}`
  }
  if (decoded.integer < type.least || decoded.integer > type.greatest) {
    return `invalid value: integer \`${decoded.integer}\`, expected ${type.name}`
  }
  return null
}

/** How the command layer reads one argument: why it cannot, or null when it can. */
type ArgumentReader = (value: unknown) => string | null

const aString: ArgumentReader = (value) =>
  typeof value === 'string' ? null : `invalid type: ${unexpected(value)}, expected a string`
const aBoolean: ArgumentReader = (value) =>
  typeof value === 'boolean' ? null : `invalid type: ${unexpected(value)}, expected a boolean`
const anInteger =
  (type: IntegerType): ArgumentReader =>
  (value) =>
    notInteger(type, value)

/**
 * The command layer's refusal of the first of `command`'s arguments it cannot decode, taken in the
 * order of the command's parameters, or null when it decodes them all. Native code never sees a
 * call it refuses, so the refusal is the command layer's own words, a string, and not an error of
 * the protocol's; an argument the page's port leaves out, as JSON leaves out one it has no value
 * for, is missing.
 */
function undecodable(
  command: string,
  args: Readonly<Record<string, unknown>>,
  parameters: readonly (readonly [string, ArgumentReader])[]
): Promise<never> | null {
  for (const [key, read] of parameters) {
    const value = args[key]
    const reason =
      value === undefined ? `command ${command} missing required key ${key}` : read(value)
    if (reason !== null) {
      return new Promise((_, reject) => {
        // eslint-disable-next-line @typescript-eslint/prefer-promise-reject-errors -- the command layer rejects with a string of its own
        reject(`invalid args \`${key}\` for command \`${command}\`: ${reason}`)
      })
    }
  }
  return null
}

/** Native code's check of a view's size, in its words, or null when the size is a terminal's. */
function sizeRefusal(columns: number, rows: number): string | null {
  const refusal = "that is not a terminal's size:"
  if (columns === 0 || columns > MAX_COLUMNS) {
    return `${refusal} columns ${columns} must be between 1 and ${MAX_COLUMNS}`
  }
  if (rows === 0 || rows > MAX_ROWS) return `${refusal} rows ${rows} must be between 1 and ${MAX_ROWS}`
  if (columns * rows > MAX_CELLS) return `${refusal} cells ${columns * rows} must not exceed ${MAX_CELLS}`
  return null
}

/**
 * Whether `value` is a session identifier as native code parses one: five groups of 8, 4, 4, 4 and
 * 12 hexadecimal digits, joined by hyphens.
 */
export function isSessionId(value: unknown): value is string {
  return (
    typeof value === 'string' &&
    /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(value)
  )
}


/** One field of an input, as native code's type for it reads it. */
interface InputField {
  readonly name: string
  /** Why native code's decoder does not read `value` as this field, in its words, or null when it does. */
  readonly problem: (value: unknown) => string | null
  /** A field native code takes as none when it is left out or null. */
  readonly optional?: true
  /** A field native code fills with its default when it is left out, in a map or at the end of a sequence. */
  readonly defaulted?: true
}

/** How native code's decoder names a value it did not expect, inside the parameters it reads. */
const withinParameters = (value: unknown): string => {
  const words = unexpected(value)
  return words === 'unit value' ? 'null' : words
}

/** A whole number of `type`, as native code's decoder reads one inside the parameters it decodes. */
const wholeNumber =
  (type: IntegerType): InputField['problem'] =>
  (value) =>
    notInteger(type, value)?.replace('unit value', 'null') ?? null

const aFlag: InputField['problem'] = (value) =>
  typeof value === 'boolean' ? null : `invalid type: ${withinParameters(value)}, expected a boolean`

/** A string, before native code's own rule for what the string may be. */
const stringThen =
  (rule: (text: string) => string | null): InputField['problem'] =>
  (value) =>
    typeof value === 'string' ? rule(value) : `invalid type: ${withinParameters(value)}, expected a string`

/** A choice among names, as native code's decoder reads a value it takes for one of its variants. */
const oneNamed =
  (names: readonly string[]): InputField['problem'] =>
  (value) => {
    if (typeof value !== 'string') return `invalid type: ${withinParameters(value)}, expected string or map`
    return names.includes(value) ? null : `unknown variant \`${value}\`, expected ${listed(names)}`
  }

/** How the decoder lists what it expected: `a`, `a` or `b`, or one of `a`, `b`, `c`. */
function listed(names: readonly string[]): string {
  const quoted = names.map((name) => `\`${name}\``)
  if (quoted.length === 1) return quoted[0] ?? ''
  if (quoted.length === 2) return `${quoted[0] ?? ''} or ${quoted[1] ?? ''}`
  return `one of ${quoted.join(', ')}`
}

const KEY_ACTIONS = ['press', 'repeat', 'release']

/** A key's name: one character that is not a control character, or the name of a key that makes none. */
const keyName = stringThen((key) => {
  const scalars = [...key]
  if (scalars.length === 1) {
    return controlCharacter(key.codePointAt(0) ?? 0) ? "a key's character is never a control character" : null
  }
  return key.length > 0 && new TextEncoder().encode(key).length <= 32 && /^[A-Za-z0-9]+$/.test(key)
    ? null
    : 'a key is one character or the name of a key'
})

/** The character a key makes with nothing held: one scalar, never a control character. */
const keyCharacter = stringThen((text) => {
  const scalars = [...text]
  if (scalars.length !== 1) return "a key's character is one character"
  return controlCharacter(text.codePointAt(0) ?? 0) ? "a key's character is never a control character" : null
})

const committedText = stringThen((text) => {
  if (text.length === 0) return 'text says something'
  const bytes = new TextEncoder().encode(text).length
  if (bytes > MAX_TEXT_BYTES) return `text carries at most ${MAX_TEXT_BYTES} bytes at once, not ${bytes}`
  return [...text].some((scalar) => controlCharacter(scalar.codePointAt(0) ?? 0))
    ? 'text carries no control character: a key is sent as a key'
    : null
})

const pastedText = stringThen((text) => {
  if (text.length === 0) return 'a paste says something'
  const bytes = new TextEncoder().encode(text).length
  return bytes > MAX_PASTE_BYTES ? `a paste carries at most ${MAX_PASTE_BYTES} bytes at once, not ${bytes}` : null
})

/** How many times a wheel turns: a 32-bit integer, and then between one and the most, either way. */
const turnsOfAWheel: InputField['problem'] = (value) => {
  const read = wholeNumber(I32)(value)
  if (read !== null) return read
  const turns = value as number
  return turns === 0 || Math.abs(turns) > MAX_TURNS
    ? `a wheel turns between 1 and ${MAX_TURNS} times either way, not ${turns}`
    : null
}

/** The variants of an input, in the order native code declares them, each with its fields in order. */
const INPUT_VARIANTS: Readonly<Record<string, readonly InputField[]>> = {
  take: [
    { name: 'number', problem: wholeNumber(U64) },
    { name: 'only_if_free', problem: aFlag, defaulted: true },
    { name: 'expected_foreground', problem: wholeNumber(U32), defaulted: true },
    { name: 'shortcut', problem: (n) => typeof n === 'number' && Number.isSafeInteger(n) && n > 0 ? null : 'invalid shortcut number', defaulted: true },
    { name: 'expected_contact', problem: (id) => isSessionId(id) && id === id.toLowerCase() ? null : 'invalid shortcut contact', defaulted: true }
  ],
  release: [{ name: 'number', problem: wholeNumber(U64) }],
  wheel: [
    { name: 'take', problem: wholeNumber(U64) },
    { name: 'column', problem: wholeNumber(U32) },
    { name: 'line', problem: wholeNumber(U32) },
    { name: 'turns', problem: turnsOfAWheel },
    { name: 'shift', problem: aFlag },
    { name: 'alt', problem: aFlag },
    { name: 'control', problem: aFlag }
  ],
  key: [
    { name: 'take', problem: wholeNumber(U64) },
    { name: 'key', problem: keyName },
    { name: 'base', problem: (value) => (value === null ? null : keyCharacter(value)), optional: true },
    { name: 'keypad', problem: (value) => (value === null ? null : oneNamed(KEYPAD)(value)), optional: true },
    { name: 'shift', problem: aFlag },
    { name: 'alt', problem: aFlag },
    { name: 'control', problem: aFlag },
    { name: 'caps_lock', problem: aFlag },
    { name: 'num_lock', problem: aFlag },
    { name: 'event', problem: oneNamed(KEY_ACTIONS) }
  ],
  text: [
    { name: 'take', problem: wholeNumber(U64) },
    { name: 'text', problem: committedText }
  ],
  paste: [
    { name: 'take', problem: wholeNumber(U64) },
    { name: 'text', problem: pastedText }
  ]
}

const INPUT_KINDS = Object.keys(INPUT_VARIANTS)

/** The plural of "element", as the decoder counts a variant's. */
const elements = (count: number): string => `${count} element${count === 1 ? '' : 's'}`

/**
 * The page's input read as native code reads it, or why native code refuses it, in the decoder's own
 * words: the input is one of the variants of an internally tagged type, its fields are read in the
 * order the map holds them (keys sorted, as a map of JSON values holds them), the first that is
 * unknown or wrong ends the reading, and a field left out is the first left out in declaration order,
 * but for a key's unshifted character and keypad key, which are none. A whole number, a flag, text
 * and a choice are read as the field's own type reads them. A value written as a sequence is read
 * field by field in the same order. The words for a number that is not a whole number use the
 * decoder's notation for a floating point number; a map given for a choice, which the decoder reads
 * as a one-entry map, is not modelled and is refused as a choice given by anything but a name.
 */
export function readTerminalInput(value: unknown): TerminalInput | string {
  if (Array.isArray(value)) return readInputSequence(value)
  if (typeof value !== 'object' || value === null) {
    return `invalid type: ${withinParameters(value)}, expected internally tagged enum Input`
  }
  const fields = value as Record<string, unknown>
  if (!('kind' in fields)) return 'missing field `kind`'
  const kind = fields['kind']
  if (typeof kind !== 'string') return `invalid type: ${withinParameters(kind)}, expected variant identifier`
  const declared = INPUT_VARIANTS[kind]
  if (declared === undefined || !Object.hasOwn(INPUT_VARIANTS, kind)) {
    return `unknown variant \`${kind}\`, expected ${listed(INPUT_KINDS)}`
  }
  const names = declared.map((field) => field.name)
  for (const name of Object.keys(fields).sort()) {
    if (name === 'kind') continue
    const field = declared.find((each) => each.name === name)
    if (field === undefined) {
      return `unknown field \`${name}\`, expected ${listed(names)}`
    }
    const problem = field.problem(fields[name])
    if (problem !== null) return problem
  }
  for (const field of declared) {
    if (!(field.name in fields) && field.optional !== true && field.defaulted !== true) {
      return `missing field \`${field.name}\``
    }
  }
  return inputOf(kind, (name) => fields[name])
}

/** An input written as a sequence: its variant's name, then its fields in declaration order. */
function readInputSequence(sequence: readonly unknown[]): TerminalInput | string {
  const [kind, ...rest] = sequence
  if (sequence.length === 0) return 'missing field `kind`'
  if (typeof kind !== 'string') return `invalid type: ${withinParameters(kind)}, expected variant identifier`
  const declared = Object.hasOwn(INPUT_VARIANTS, kind) ? INPUT_VARIANTS[kind] : undefined
  if (declared === undefined) return `unknown variant \`${kind}\`, expected ${listed(INPUT_KINDS)}`
  for (const [index, field] of declared.entries()) {
    if (index >= rest.length) {
      if (field.defaulted === true) continue
      return `invalid length ${rest.length}, expected struct variant Input::${kind[0]?.toUpperCase() ?? ''}${kind.slice(1)} with ${elements(declared.length)}`
    }
    const problem = field.problem(rest[index])
    if (problem !== null) return problem
  }
  if (rest.length > declared.length) {
    return `invalid length ${rest.length}, expected ${elements(declared.length)} in sequence`
  }
  return inputOf(kind, (name) => rest[declared.findIndex((field) => field.name === name)])
}

/** The input a kind and its fields make, once every field is read. */
function inputOf(kind: string, field: (name: string) => unknown): TerminalInput | string {
  const flag = (name: string) => field(name) as boolean
  const whole = (name: string) => field(name) as number
  switch (kind) {
    case 'take':
      if ((flag('only_if_free') === true) !== (field('expected_foreground') !== undefined)) {
        return 'a shortcut takeover requires only_if_free and expected_foreground together'
      }
      if (['shortcut', 'expected_contact'].some((name) => (field(name) !== undefined) !== (flag('only_if_free') === true))) {
        return 'a shortcut requires expected_foreground, shortcut and expected_contact together'
      }
      return flag('only_if_free') === true
        ? { kind, number: whole('number'), only_if_free: true, expected_foreground: whole('expected_foreground'),
            shortcut: whole('shortcut'), expected_contact: field('expected_contact') as string }
        : { kind, number: whole('number') }
    case 'release':
      return { kind, number: whole('number') }
    case 'wheel':
      return {
        kind,
        take: whole('take'),
        column: whole('column'),
        line: whole('line'),
        turns: whole('turns'),
        shift: flag('shift'),
        alt: flag('alt'),
        control: flag('control')
      }
    case 'key':
      return {
        kind,
        take: whole('take'),
        key: field('key') as string,
        base: (field('base') ?? null) as string | null,
        keypad: (field('keypad') ?? null) as KeypadCode | null,
        shift: flag('shift'),
        alt: flag('alt'),
        control: flag('control'),
        caps_lock: flag('caps_lock'),
        num_lock: flag('num_lock'),
        event: field('event') as KeyAction
      }
    case 'text':
    case 'paste':
      return { kind, take: whole('take'), text: field('text') as string }
    default:
      throw new Error(`no input of kind ${kind}`)
  }
}

/** Where a view's window starts: its first column, and its line of the live screen or its rows above. */
export interface TerminalPlace {
  readonly column: number
  readonly line: number
  readonly above: number
}

/** The live screen's first line and column, where a window starts until it is moved. */
const HOME: TerminalPlace = { column: 0, line: 0, above: 0 }

/** One session's screen: its size, the history it keeps above the live screen, and the live screen. */
interface FakeScreen {
  readonly columns: number
  readonly rows: number
  /** Oldest first. */
  readonly history: readonly string[]
  readonly live: readonly string[]
}

function fakeScreenOf(sessionId: string, rowsAbove = true): FakeScreen {
  if (sessionId === SESSION_MAIN) {
    return {
      columns: 80,
      rows: 8,
      // A device that is not given the rows above has none: its oldest row is the live top.
      history: rowsAbove ? Array.from({ length: 12 }, (_, index) => `$ echo earlier ${index + 1}`) : [],
      live: [
        '$ cargo test -p kr-client',
        '   Compiling kr-client v0.1.0',
        '    Finished test profile in 12.4s',
        'ok    done',
        'test result: ok. 143 passed',
        '$ ',
        '',
        ''
      ]
    }
  }
  return {
    columns: 100,
    rows: 4,
    history: [],
    live: ['$ pnpm -r build', 'apps/companion build: done', '$ ', '']
  }
}

/** The room a window of `grid` at `place` has on `session`'s screen. */
function roomOf(session: FakeScreen, grid: TerminalGrid, place: TerminalPlace): TerminalRoom {
  const rows = Math.min(grid.rows, session.rows)
  const columns = Math.min(grid.columns, session.columns)
  const top = place.above > 0 ? -place.above : place.line
  return {
    up: session.history.length + top,
    down: session.rows - rows - top,
    left: place.column,
    right: session.columns - columns - place.column
  }
}

/** `place`, held inside what a window of `grid` can reach on the session's screen. */
function heldInside(sessionId: string, grid: TerminalGrid, place: TerminalPlace, rowsAbove = true): TerminalPlace {
  const session = fakeScreenOf(sessionId, rowsAbove)
  const rows = Math.min(grid.rows, session.rows)
  const columns = Math.min(grid.columns, session.columns)
  const top = Math.min(place.above > 0 ? -place.above : place.line, session.rows - rows)
  return {
    column: Math.min(place.column, session.columns - columns),
    line: top < 0 ? 0 : top,
    above: top < 0 ? -top : 0
  }
}

/** Where `move` takes a window of `grid` at `place`, held to its room, as native code moves it. */
function moved(
  sessionId: string,
  grid: TerminalGrid,
  place: TerminalPlace,
  move: TerminalMove,
  rowsAbove = true
): TerminalPlace {
  const top = place.above > 0 ? -place.above : place.line
  if ('live' in move) return top < 0 ? { column: place.column, line: 0, above: 0 } : place
  const room = roomOf(fakeScreenOf(sessionId, rowsAbove), grid, place)
  const down = Math.min(room.down, Math.max(-room.up, move.down))
  const across = Math.min(room.right, Math.max(-room.left, move.across))
  const next = top + down
  return {
    column: place.column + across,
    line: next < 0 ? 0 : next,
    above: next < 0 ? -next : 0
  }
}

/**
 * A session's screen as native code publishes it for a view of `grid` whose window is at `place`:
 * the part of the session the window holds, as lines of pieces, with where the window starts and
 * how far it can still move.
 *
 * Each session has a screen of its own, so a view that shows one session's screen under another's
 * name is caught by what it draws. The main session keeps some history above its live screen, and
 * its live screen has a run native code could not place: a joined emoji the host measures at two
 * cells, which the pinned width model does not, left blank and counted.
 */
export function terminalScreen(
  sessionId: string,
  grid: TerminalGrid,
  place: TerminalPlace = HOME,
  rowsAbove = true
): TerminalScreen {
  const main = sessionId === SESSION_MAIN
  const session = fakeScreenOf(sessionId, rowsAbove)
  const { columns, rows } = session
  const top = place.above > 0 ? -place.above : place.line
  const window = {
    columns: Math.min(grid.columns, columns),
    rows: Math.min(grid.rows, rows),
    column: place.column,
    line: place.line,
    above: place.above
  }
  const texts = Array.from({ length: window.rows }, (_, offset) => {
    const index = top + offset
    return index < 0 ? (session.history[session.history.length + index] ?? '') : (session.live[index] ?? '')
  })
  const lines: TerminalLine[] = texts.map((text, offset) => {
    const index = top + offset
    const shown = text.slice(place.column, place.column + window.columns)
    const pieces =
      shown.length === 0 ? [] : [{ column: 0, cells: shown.length, text: shown, rendition: PLAIN, hyperlink: null }]
    // Where the emoji was: blank cells of its run, at the column it started at.
    if (main && index === 3 && place.column === 0 && window.columns > 4) {
      pieces.splice(0, pieces.length, {
        column: 0,
        cells: 2,
        text: 'ok',
        rendition: PLAIN,
        hyperlink: null
      }, {
        column: 3,
        cells: 2,
        text: '  ',
        rendition: PLAIN,
        hyperlink: null
      }, {
        column: 6,
        cells: 4,
        text: 'done'.slice(0, Math.max(0, window.columns - 6)),
        rendition: PLAIN,
        hyperlink: null
      })
    }
    return { row: String((main ? 101 : 201) + index), soft_wrapped: false, truncated: false, pieces }
  })
  const cursorLine = (main ? 5 : 2) - top
  const cursorColumn = 2 - place.column
  return {
    dimensions: { columns: String(columns), rows: String(rows) },
    window,
    room: roomOf(session, grid, place),
    lines,
    cursor:
      cursorLine >= 0 && cursorLine < window.rows && cursorColumn >= 0 && cursorColumn < window.columns
        ? { column: cursorColumn, line: cursorLine, visible: true, style: 1 }
        : null,
    palette: {
      source: 'client_preference',
      foreground: { red: 0xdc, green: 0xdc, blue: 0xda },
      background: { red: 0x07, green: 0x12, blue: 0x17 },
      cursor: { red: 0xdc, green: 0xdc, blue: 0xda },
      pointer_foreground: { red: 0xdc, green: 0xdc, blue: 0xda },
      pointer_background: { red: 0x07, green: 0x12, blue: 0x17 },
      selection_background: { red: 0x31, green: 0x5e, blue: 0x4a },
      selection_foreground: { red: 0xff, green: 0xff, blue: 0xff },
      overrides: [{ index: 1, colour: { red: 0xa2, green: 0x35, blue: 0x2e } }]
    },
    degraded: false,
    replaced: main && place.column === 0 && top <= 3 && top + window.rows > 3 ? 1 : 0,
    // The session's program reports the mouse in an encoding a view writes.
    wheel: 'reaches'
  }
}

/** A cell with no attributes, in the session's default colours. */
const PLAIN = {
  background: 'default',
  blink: 'none',
  bold: false,
  faint: false,
  foreground: 'default',
  invisible: false,
  italic: false,
  overline: false,
  reverse: false,
  strikethrough: false,
  underline: 'none',
  underline_colour: 'default',
  vertical_align: 'baseline'
} as const

/* ---- First-start setup --------------------------------------------------------------------- */

/** The settings panes this host says it will open, which is the list the backend holds. */
const SETTINGS_PANES: readonly SettingsPane[] = [
  {
    id: 'accessibility',
    route: 'System Settings → Privacy & Security → Accessibility',
    url: 'x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility'
  },
  {
    id: 'screen_recording',
    route: 'System Settings → Privacy & Security → Screen & System Audio Recording',
    url: 'x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture'
  },
  {
    id: 'full_disk_access',
    route: 'System Settings → Privacy & Security → Full Disk Access',
    url: 'x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles'
  },
  {
    id: 'automation',
    route: 'System Settings → Privacy & Security → Automation',
    url: 'x-apple.systempreferences:com.apple.preference.security?Privacy_Automation'
  },
  {
    id: 'microphone',
    route: 'System Settings → Privacy & Security → Microphone',
    url: 'x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone'
  },
  {
    id: 'remote_desktop',
    route: 'System Settings → Privacy & Security → Remote Desktop',
    url: 'x-apple.systempreferences:com.apple.preference.security?Privacy_RemoteDesktop'
  }
]

/** What the application reads of the program the host on this machine starts as a worker. */
function setupHelper(
  stable: boolean,
  connected: boolean,
  paired: boolean,
  desktop: FakeDesktop
): SetupHelper {
  const unverified =
    'This reads the signature on the file the host names, once, now. It does not show that a ' +
    'worker that is already running is that file, or that the host starts the same file next time. ' +
    'The file is checked before and after the reading, and a link or a directory on its path that ' +
    'was pointed at another file and back between the two checks would not be seen.'
  if (!connected) {
    return { status: 'no_host', program: null, signature: null, stable: false, note: null, unverified }
  }
  if (paired) {
    return {
      status: 'elsewhere',
      program: null,
      signature: null,
      stable: false,
      note:
        'This host is paired from somewhere else, so the program it starts is a file of another ' +
        'machine and is not read here.',
      unverified
    }
  }
  const program =
    desktop === 'windows'
      ? 'C:\\Program Files\\KalaReach\\host\\kr-worker.exe'
      : desktop === 'macos'
        ? '/Users/sam/Library/Application Support/kalareach/versions/0.1.0/bin/kr-worker'
        : '/home/sam/.local/share/kalareach/versions/0.1.0/bin/kr-worker'
  if (desktop !== 'macos') {
    const refusal = 'this platform has no signing tool this application reads'
    return {
      status: 'named',
      program,
      signature: {
        read: false,
        authority: null,
        team: null,
        identifier: null,
        ad_hoc: false,
        valid: false,
        refusal
      },
      stable: false,
      note: `The signature on ${program} could not be read: ${refusal}.`,
      unverified
    }
  }
  return {
    status: 'named',
    program,
    signature: {
      read: true,
      authority: 'Developer ID Application: Kala',
      team: 'ABCDE12345',
      identifier: 'to.kala.reach.worker',
      ad_hoc: false,
      valid: true,
      refusal: null
    },
    stable,
    note: stable
      ? null
      : "This application's own signature is not one the operating system recognises again " +
        "after a rebuild, so the worker's cannot be compared with it.",
    unverified
  }
}

/** The identity this host reports for the application asking. */
function setupIdentity(
  stable: boolean,
  connected: boolean,
  desktop: FakeDesktop,
  paired: boolean
): SetupIdentity {
  const helper = setupHelper(stable, connected, paired, desktop)
  if (desktop !== 'macos') {
    // Where there is no signing tool the application reads no signature, and says why.
    return {
      platform: desktop === 'windows' ? 'windows' : 'linux',
      application_id: 'to.kala.reach',
      application_version: '0.1.0',
      executable: desktop === 'windows' ? 'C:\\Program Files\\KalaReach\\kalareach-companion.exe' : '/opt/kalareach/kalareach-companion',
      bundled: false,
      signature: {
        read: false,
        authority: null,
        team: null,
        identifier: null,
        ad_hoc: false,
        valid: false,
        refusal: 'this platform has no signing tool this application reads'
      },
      stable: false,
      instability:
        'The signature on this application could not be read. A permission the operating system ' +
        'grants is filed against a signed application, so what a grant given now would be filed ' +
        'under is not established.',
      unverified:
        'This reads the identity a grant is filed under, and the signature on it. It cannot tell ' +
        'you a permission has been granted: on this platform the only way to establish that is to ' +
        'perform the operation the permission guards.',
      host_build: connected ? 'kr-controller 0.1.0+2fe00021' : null,
      host_environment: connected ? ENVIRONMENT : null,
      helper
    }
  }
  return {
    platform: 'macos',
    application_id: 'to.kala.reach',
    application_version: '0.1.0',
    executable: stable
      ? '/Applications/KalaReach.app/Contents/MacOS/kalareach-companion'
      : '/Users/sam/work/kalareach/target/debug/kalareach-companion',
    bundled: stable,
    signature: stable
      ? {
          read: true,
          authority: 'Developer ID Application: Kala',
          team: 'ABCDE12345',
          identifier: 'to.kala.reach',
          ad_hoc: false,
          valid: true,
          refusal: null
        }
      : {
          read: true,
          authority: null,
          team: null,
          identifier: 'kalareach_companion-11a57fcfccad3743',
          ad_hoc: true,
          valid: true,
          refusal: null
        },
    stable,
    instability: stable
      ? null
      : '/Users/sam/work/kalareach/target/debug/kalareach-companion carries an ad-hoc signature, ' +
        'which is one this machine made for this file and nothing else can vouch for. The ' +
        'operating system files a grant against it, and the next build of this application ' +
        'carries a different one, so every grant given now has to be given again. Install a ' +
        'signed build before granting anything.',
    unverified:
      'This reads the identity a grant is filed under, and the signature on it. It cannot tell ' +
      'you a permission has been granted: on this platform the only way to establish that is to ' +
      'perform the operation the permission guards.',
    host_build: connected ? 'kr-controller 0.1.0+2fe00021' : null,
    host_environment: connected ? ENVIRONMENT : null,
    helper
  }
}

/**
 * One capability record, in the shape the host publishes it.
 *
 * A granted capability is one this host performed the operation for; a capability that is not
 * granted is one it performed the operation for and was refused. Both are `disclosed_probe`,
 * because a refusal by the operating system is the operation having been performed and answered.
 */
function capabilityRecord(
  capability: string,
  grantedNow: boolean,
  revision: number,
  detail: { readonly permission: string; readonly binary: string | null; readonly probed: boolean }
): CapabilityRecord {
  return {
    capability,
    version: '1',
    subject: {
      environment_id: ENVIRONMENT,
      desktop_session_id: 'macos_security_session:user=sam:uid=501:session=100019:generation=42:boot=abcd',
      session_id: null,
      application: null,
      terminal: null
    },
    revision: String(revision),
    state: detail.probed
      ? grantedNow
        ? 'qualified_available'
        : 'permission_required'
      : 'not_tested',
    evidence_source: detail.probed ? 'disclosed_probe' : 'not_probed',
    identity: {
      binary: detail.binary,
      version: detail.binary === null ? null : '1502942 bytes, digest 8a1f2c3d4e5f6071',
      package: null,
      schema: null,
      profile: 'desktop_bound'
    },
    invalidation: ['binary_identity', 'os_permission', 'desktop_generation', 'worker_profile'],
    disabled_reason: detail.probed
      ? grantedNow
        ? 'this context performed the operation and it worked. That is what establishes it, and it ' +
          'establishes it for this binary and this permission state only'
        : `this context performed the operation and the operating system refused it. ${detail.permission} ` +
          'is granted per signed application, and this one does not hold it'
      : 'this check delivers one keystroke to an application, so it runs only inside a test ' +
        'context of its own. None was supplied, so it was not run and nothing is established ' +
        'either way',
    observed_at_ms: String(FAKE_NOW_MS)
  }
}

/**
 * What the host answers for the read of an authorised file when no file was nominated: the check
 * does not start, it establishes nothing, and the record names no binary and no file.
 */
function noFileNominated(revision: number): CapabilityRecord {
  return {
    ...capabilityRecord('desktop.authorised_file_read', false, revision, {
      permission: 'Full Disk Access',
      binary: null,
      probed: true
    }),
    state: 'temporarily_unavailable',
    disabled_reason:
      'this check established nothing: no file was nominated for this check, and there is no ' +
      'default: a file the person did not choose would establish something about the wrong file'
  }
}

/**
 * One record on a desktop that is not macOS.
 *
 * Nothing there is a grant a person gives, so a record is either established, refused by the
 * file's own access settings (the one refusal a person can undo), or not checked, and the reason
 * says which route the host found.
 */
function otherRecord(
  capability: string,
  revision: number,
  detail: {
    readonly state: CapabilityRecord['state']
    readonly reason: string
    readonly binary: string | null
  }
): CapabilityRecord {
  const probed = detail.state === 'qualified_available' || detail.state === 'permission_required'
  return {
    capability,
    version: '1',
    subject: {
      environment_id: ENVIRONMENT,
      desktop_session_id: 'linux_logind:user=sam:uid=1000:session=2:generation=7:boot=abcd',
      session_id: null,
      application: null,
      terminal: null
    },
    revision: String(revision),
    state: detail.state,
    evidence_source: probed ? 'disclosed_probe' : 'platform_query',
    identity: {
      binary: detail.binary,
      version: null,
      package: null,
      schema: null,
      profile: 'desktop_bound'
    },
    invalidation: ['binary_identity', 'desktop_generation', 'worker_profile'],
    disabled_reason: detail.reason,
    observed_at_ms: String(FAKE_NOW_MS)
  }
}

/** The records of a desktop that is not macOS, in the host's own words for each route. */
function otherRecords(
  desktop: Exclude<FakeDesktop, 'macos'>,
  granted: ReadonlySet<string>,
  revision: number
): CapabilityRecord[] {
  const fileRead = granted.has('desktop.authorised_file_read')
    ? otherRecord('desktop.authorised_file_read', revision, {
        state: 'qualified_available',
        reason: 'this context opened the file and read its first bytes',
        binary: null
      })
    : otherRecord('desktop.authorised_file_read', revision, {
        state: 'permission_required',
        reason: "this context tried to open the file and the file's own access settings refused it",
        binary: null
      })
  const route: Record<Exclude<FakeDesktop, 'macos'>, string> = {
    x11: 'this process holds no X11 display; a worker’s own context is what a check reads',
    wayland: 'no route to the screen is established for this compositor',
    windows: 'no route to the screen is established on this platform'
  }
  const notChecked = (capability: string, reason: string): CapabilityRecord =>
    otherRecord(capability, revision, { state: 'not_tested', reason, binary: null })
  return [
    notChecked('desktop.accessibility', 'no route to the accessibility tree is established here'),
    notChecked('desktop.application_launch', 'not checked: nothing has started an application here'),
    fileRead,
    otherRecord('desktop.display_server', revision, {
      state: 'qualified_available',
      reason: 'a graphical login session is present',
      binary: null
    }),
    notChecked(
      'desktop.input_injection',
      'this check delivers one keystroke to an application, so it runs only inside a test ' +
        'context of its own. None was supplied, so it was not run'
    ),
    notChecked('desktop.screen_capture', route[desktop])
  ]
}

/** The desktop context and the records of one fake desktop. */
function desktopOf(
  desktop: FakeDesktop,
  granted: ReadonlySet<string>,
  revision: number,
  fileNominated: boolean
): EnvironmentCapabilitiesResult['desktop'] {
  const record = (
    capability: string,
    permission: string,
    binary: string | null,
    probed = true
  ): CapabilityRecord =>
    capabilityRecord(capability, granted.has(capability), revision, { permission, binary, probed })
  if (desktop !== 'macos') {
    const windows = desktop === 'windows'
    return {
      desktop: {
        desktop_session_id: windows
          ? 'windows_interactive:user=sam:session=1:generation=3:boot=abcd'
          : 'linux_logind:user=sam:uid=1000:session=2:generation=7:boot=abcd',
        kind: windows ? 'windows_interactive' : 'linux_logind',
        platform_session: windows ? '1' : '2',
        login_generation: windows ? '3' : '7',
        generation_source: windows ? 'windows_session_logon' : 'linux_session_leader',
        os_user: 'sam',
        uid: windows ? null : '1000',
        boot_identity: { source: windows ? 'boot_time' : 'linux_boot_id', value: 'q80=' },
        graphic_access: true,
        remote: false,
        availability: 'available',
        container: 'host',
        display_server: windows ? 'windows_desktop' : desktop,
        compositor: windows ? null : desktop === 'x11' ? 'gnome-shell' : 'sway',
        worker_profile: 'desktop_bound'
      },
      records: otherRecords(desktop, granted, revision)
    }
  }
  return {
    desktop: {
      desktop_session_id:
        'macos_security_session:user=sam:uid=501:session=100019:generation=42:boot=abcd',
      kind: 'macos_security_session',
      platform_session: '100019',
      login_generation: '42',
      generation_source: 'macos_session_creator',
      os_user: 'sam',
      uid: '501',
      boot_identity: { source: 'macos_boot_session_uuid', value: 'q80=' },
      graphic_access: true,
      remote: false,
      availability: 'available',
      container: 'host',
      display_server: 'quartz',
      compositor: 'Aqua',
      worker_profile: 'desktop_bound'
    },
    records: [
      record('desktop.accessibility', 'Accessibility', '/usr/bin/osascript'),
      record('desktop.application_launch', 'nothing', '/usr/bin/open'),
      fileNominated
        ? record('desktop.authorised_file_read', 'Full Disk Access', null)
        : noFileNominated(revision),
      record('desktop.display_server', 'nothing', 'Aqua'),
      record('desktop.input_injection', 'Accessibility', '/usr/bin/osascript', false),
      record('desktop.screen_capture', 'Screen & System Audio Recording', '/usr/sbin/screencapture')
    ]
  }
}

/** What this host answers `environment.capabilities` with. */
function capabilities(
  granted: ReadonlySet<string>,
  revision: number,
  checks: CapabilityChecks,
  desktop: FakeDesktop,
  fileNominated: boolean
): EnvironmentCapabilitiesResult {
  return {
    environment_id: ENVIRONMENT,
    default_worker_profile: 'desktop_bound',
    desktop: desktopOf(desktop, granted, revision, fileNominated),
    persistence: [
      {
        profile: 'desktop_bound',
        persistence: 'ends_at_logout',
        mechanism: 'launchd, a per-user job in the graphical domain',
        detail:
          'A desktop-bound session belongs to one graphical login. It survives losing every ' +
          'attachment and it survives this daemon restarting; it does not survive the login ' +
          'session ending, and it closes with reason desktop_lost when that happens.'
      },
      {
        profile: 'headless_user',
        persistence: 'not_established',
        mechanism: 'launchd, a per-user job in the background domain',
        detail:
          "A headless session's job is loaded into this user's background domain, which outlives " +
          'the graphical login. How long that domain lasts after the last session is the ' +
          "platform's own behaviour and this host does not read it, so what a logout does to a " +
          'headless session here is not established.'
      }
    ],
    power: {
      setting: 'off',
      active: false,
      reason: null,
      mechanism: 'macos_power_assertion',
      holder: null,
      power_source: 'mains',
      withheld_reason: null,
      pending_requests: '0',
      sessions_with_work: '0',
      since_ms: null
    },
    checks
  }
}
