/**
 * The one surface the interface talks to.
 *
 * Every screen in this application reads protocol values and writes protocol parameters. It does
 * not hold a connection, a socket or a path: it calls a named command and receives what the host
 * returned. That is what lets the same screens run on the desktop, where the commands reach a
 * native backend, and under test, where they reach a scripted host.
 *
 * The types here are the generated protocol types wherever one exists. Where a shape belongs to
 * this application rather than to the wire, it is declared here and nowhere else.
 */

import type {
  ActionReadParams,
  ActionReadResult,
  ActionRight,
  AgentApprovalInspectParams,
  AgentApprovalInspectResult,
  AgentApprovalRespondParams,
  AgentApprovalRespondResult,
  AgentCancelParams,
  AgentCapabilitiesParams,
  AgentCapabilitiesResult,
  AgentConversationResult,
  AgentInstanceList,
  AgentMutationResult,
  AgentPromptParams,
  AgentSnapshotParams,
  AgentSnapshotResult,
  AgentSteerParams,
  AttachmentSummary,
  AttentionAcknowledgeParams,
  AttentionAcknowledgeResult,
  ActionTarget,
  AttachmentHandle,
  AttentionReadParams,
  AttentionReadResult,
  AuthorityNotice,
  CapabilityChecks,
  CatalogueListParams,
  CatalogueListResult,
  CellRendition,
  ChangesetReadParams,
  ChangesetReadResult,
  DescriptionConfigureParams,
  DescriptionDownloadParams,
  DescriptionSetup,
  DeviceListParams,
  DeviceListResult,
  Dimensions,
  EnvironmentCapabilitiesParams,
  EnvironmentCapabilitiesResult,
  EnvironmentId,
  EnvironmentListResult,
  GrantCreateParams,
  GrantCreateResult,
  GrantListParams,
  GrantListResult,
  GrantRedeemParams,
  GrantRedeemResult,
  GrantRevokeParams,
  GrantTransferParams,
  GrantTransferResult,
  HeldShare,
  HistoryPageParams,
  HistoryPageResult,
  HostInfoResult,
  PaletteState,
  PendingResource,
  PluginActionInvokeParams,
  PluginActionInvokeResult,
  PluginListParams,
  PluginListResult,
  PrivacyExported,
  PrivacyReport,
  ProjectedHyperlink,
  ProtocolError,
  Question,
  QuestionAnswer,
  QuestionAnswerParams,
  QuestionId,
  QuestionReadParams,
  QuestionReadResult,
  QuestionResolveResult,
  QuestionRevision,
  Receipt,
  ReviewAcknowledgeParams,
  ReviewAcknowledgeResult,
  ReviewReadParams,
  ReviewReadResult,
  RoleSelection,
  SessionCloseParams,
  SessionCloseResult,
  SessionCreateParams,
  SessionCreateResult,
  SessionDescribeParams,
  SessionDescribeResult,
  SessionId,
  SessionImagesParams,
  SessionImagesResult,
  SessionListResult,
  SessionReadResult,
  SessionScreenPreviewResult,
  RevocationResult,
  ShareOffer,
  ShellLaunchCommandsListResult,
  ShellLaunchCommandsRemoveParams,
  ShellLaunchCommandsRemoveResult,
  ShellLaunchCommandsSaveParams,
  ShellLaunchCommandsSaveResult,
  ShellLaunchResult,
  ShellLaunchSurfaceParams,
  ShellLaunchSurfaceResult,
  TimestampMs,
  VoiceContextResult,
  VoiceAction,
  VoiceGrantResult,
  VoicePrepareResult,
  VoiceSessionDescriptor,
  VoiceStartResult,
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
  DeletionSendAnswer,
  DeletionStatusAnswer,
  DeletionViewAnswer
} from '../model/deletion'
import type { Supersession } from '../model/receipt-reads'

/**
 * What the owner says an answer is valid under: the host in use when the read began (null when none
 * was), that host's epoch, and the number of the connection the read went over. The page keeps an
 * answer only under the key it still holds, so no read gives itself an authority of its own.
 */
export interface ReadKey {
  readonly host: { readonly kind: 'local' } | { readonly kind: 'paired'; readonly reference: string } | null
  readonly epoch: number
  readonly link: number
}

/** An answer read under the owner's authority, with the key it holds under. */
export interface Keyed<T> {
  readonly key: ReadKey
  readonly value: T
}

/**
 * The code of the failure a read ends with when the choice, the connection or the host's record
 * it began under changed while the host was asked. It belongs to the page: it is never sent over
 * the wire, which has no such code, and a read that fails with it carries no data.
 */
export const READ_SUPERSEDED = 'READ_SUPERSEDED'

/** The failure of a read that was superseded. */
export function supersededRead(): HostError {
  return {
    code: READ_SUPERSEDED,
    message: 'The host changed while it was asked, so this answer is not used.',
    retry: 'transient'
  }
}

/** Whether two keys name one authority. */
export function sameKey(a: ReadKey, b: ReadKey): boolean {
  const host = (key: ReadKey): string =>
    key.host === null ? 'none' : key.host.kind === 'local' ? 'local' : `paired:${key.host.reference}`
  return host(a) === host(b) && a.epoch === b.epoch && a.link === b.link
}

/** The key a read made now is valid under: the host in use, its epoch and the connection's number. */
export function keyOfState(state: ConnectionState): ReadKey {
  const host = state.host
  return {
    host: host === null ? null : host.kind === 'local' ? { kind: 'local' } : { kind: 'paired', reference: host.reference },
    epoch: state.inbox_epoch,
    link: state.link
  }
}

/**
 * Whether what was read under `key` is still the host in use's to show: the host and its epoch hold.
 * The connection's number is not part of it, so a reconnection keeps what was read and a
 * replacement, which moves the epoch, hides it.
 */
export function holdsFor(key: ReadKey, state: ConnectionState): boolean {
  const now = keyOfState(state)
  return sameKey({ ...key, link: now.link }, now)
}

/**
 * A failure the page holds, as `receivedFailure` (`./tauri`) makes it from what native code
 * answered with. It has no member for what a person can do about it: the line the page shows
 * already says that where the words do not, and nothing past the boundary can say it a second time.
 */
export interface HostError {
  /** The protocol error code. */
  readonly code: string
  /** Plain text for a person: the host's words, with the code the client library put before them. */
  readonly message: string
  /**
   * The line to show: the host's words and, where they do not say it themselves, what the person
   * can do about it. A failure that did not come through the boundary has none, and shows its words.
   */
  readonly line?: string
  /**
   * The retry category of the code, as the protocol sorts it: `transient` is the host saying it
   * cannot take the request now, `outcome_unknown` that it cannot establish what became of it,
   * and any other category is its definite word.
   */
  readonly retry: ProtocolError['retry']
  /**
   * The earlier voice start that a refusal of `voice.start` names, which this device keeps, so
   * that a start can name it. Set only for that refusal, and only when the device keeps the start.
   */
  readonly startAgainFor?: string
  /** Native storage confirmed that this action has no matching delivery proof. */
  readonly noPairedProof?: true
  /**
   * How the computer's KalaReach compares with this application's, only where native code has data
   * that the difference explains this failure: the computer answered in a shape this build cannot
   * read, or it refused a method that its release does not have. A failure that has no such cause,
   * and every failure at one version, has none. It belongs to that one computer and that one attempt.
   */
  readonly versionFit?: VersionFit
}

/** Which of the two sides is behind: the computer's KalaReach (`older`) or this application (`newer`). */
export type VersionFit = 'older' | 'newer'

/**
 * What a mutation is about.
 *
 * Section 23 makes every mutation state its exact subject. The interface supplies it because the
 * interface is what read it: it saw the session in a list the host sent, with the epoch beside the
 * identifier. The environment is not the page's to choose and comes from the connection itself.
 */
export interface SessionSubject {
  readonly sessionId?: string
  readonly sessionEpoch?: string
  readonly applicationInstanceId?: string
  readonly agentBindingRevision?: string
}

/**
 * The host a slow try is for: the host the person chose, which this device is paired with, or the
 * host on this computer.
 */
export type StillReaching = 'paired' | 'local'

/** What the backend says about the host connection. */
export interface ConnectionState {
  /** True while a session is live. */
  readonly connected: boolean
  /** The environment the connection belongs to, when there is one. */
  readonly environment_id: string | null
  /**
   * Why there is no connection, in plain words, when there is none. Never blank: a reason that is
   * empty or only spaces says nothing, so the page takes it in as null (`receivedConnection`), and a
   * reader's own words for a loss with no reason show in its place.
   */
  readonly reason: string | null
  /**
   * Which host a try that has run for a while is still trying to reach, or null when no try is
   * known to be slow. Native code sets it a few seconds into a try that follows a lost or failed
   * one, and clears it in the write that ends the try. It is a state of its own and not words in
   * `reason`, so a reader that branches on the reason never sees it; the line that says why there is
   * no connection says this in its place while it is set.
   */
  readonly still_reaching: StillReaching | null
  /**
   * What this connection may do, while it is live, or null when native code has not said. The
   * host checks every right again when an action arrives; this is what a control's visibility is
   * decided from.
   */
  readonly rights: readonly ActionRight[] | null
  /**
   * True while the live connection is to a host this device is paired with, and false for the host
   * on this computer and when there is no connection. A file this application sends goes to the host
   * on this computer; a host this device is paired with takes no file from it, so no file is offered
   * over one.
   */
  readonly paired: boolean
  /**
   * True while the live connection is to a paired host whose grant answers to an organisation, so
   * that what this device keeps for it belongs to the account signed in. False for any other host
   * and when there is no connection. The page clears what an earlier account sent only on such a host.
   */
  readonly organisation: boolean
  /**
   * How many times, since the application started, a connection the host withdrew has been replaced
   * by one it admits. A request refused on the withdrawn connection was answered with a failure just
   * before, so the page says so each time this grows.
   */
  readonly replaced: number
  /**
   * The number of this state: each change of what is shown here takes the next, so a state at or
   * below one already taken in is one the page has seen, and one above the next is a gap.
   */
  readonly revision: number
  /** The number of the installed connection, which a new connection or a replacement moves. */
  readonly link: number
  /** The host in use, when there is one. */
  readonly host: HostLabel | null
  /** How contact with the host in use stands. */
  readonly contact: HostContact
  /**
   * How the computer's KalaReach compares with this application's, while no connection is held and
   * only where the last try failed in a way that the difference explains. A held connection has
   * none, and so has a try that failed for any other reason.
   */
  readonly version_fit?: VersionFit
  /**
   * What the page shows of the host in use is valid only under this epoch. It is 0 when no host is
   * in use.
   */
  readonly inbox_epoch: number
  /** The other hosts that hold an outcome: one that refused or was lost when it was left. */
  readonly others: readonly OtherHost[]
}

/** What the host in use is, as the page names it. */
export type HostLabel =
  | { readonly kind: 'local' }
  | { readonly kind: 'paired'; readonly reference: string; readonly name: string }

/**
 * How contact with one host stands. `unknown` is nothing known: no attempt has ended, or the host on
 * this computer was never reached. `refused` is the host answering and refusing, in its own words,
 * and is not a loss; `unread` is the host answering in a way this application could not read, which
 * is neither a loss nor a connection; `out_of_contact` is the host not being reached, since when this
 * device's clock says and when the loss reaches its next level.
 */
export type HostContact =
  | { readonly state: 'unknown' }
  | { readonly state: 'in_contact' }
  | { readonly state: 'refused'; readonly refusal: HostError; readonly request: RefusedRequest }
  | { readonly state: 'unread'; readonly version_fit?: VersionFit }
  | { readonly state: 'out_of_contact'; readonly since_ms: number; readonly escalates_at_ms: number }

/** A host that is not the one in use and holds an outcome. */
export interface OtherHost {
  /** What the page names the host by. */
  readonly reference: string
  /** What people call the host. */
  readonly name: string
  readonly contact: HostContact
  /** What the page shows of this host's inbox is valid only under this epoch. */
  readonly inbox_epoch: number
}

/**
 * What the page missed since a revision. With `resync` set the page was further behind than native
 * code keeps, or ahead of it, and `states` holds the whole current state alone, to take as a new base.
 */
export interface ConnectionSince {
  /** The revision native code stands at. */
  readonly revision: number
  readonly states: readonly ConnectionState[]
  readonly resync: boolean
}

/**
 * A connection state as the page takes it in: a blank reason is no reason, and a mark of a slow try
 * that the page does not know is no mark.
 *
 * Every state a port hands the page, read or heard, passes through here, so a reader tells a
 * reason from its absence by null alone, and the mark is one of the two hosts or null. A reason with
 * words is kept exactly as it was sent.
 */
export function receivedConnection(sent: ConnectionState): ConnectionState {
  const words = sent.reason?.trim() ?? ''
  const reaching =
    sent.still_reaching === 'paired' || sent.still_reaching === 'local' ? sent.still_reaching : null
  return { ...sent, reason: words.length > 0 ? sent.reason : null, still_reaching: reaching }
}

/**
 * What a session screen is told of the opening it holds.
 *
 * A screen opens its session under one grant, and the host says what that grant allows. On the host
 * on this computer the application is the owner and every right is held. On a host this device is
 * paired with, `open` carries the host's own decision, `ended` says the share the screen runs under
 * is over, and `refused` says the host would not open or keep the session, in its own words.
 * `reconnecting` is contact lost without the grant ending, and is being taken up again.
 */
export type SessionStanding =
  | {
      readonly state: 'open'
      /** Whether the screen runs under this computer's ownership, the pairing, or a share. */
      readonly via: 'owner' | 'pairing' | 'share'
      readonly grant_id: string
      /** What the host lets this screen do. */
      readonly actions: readonly ActionRight[]
      /** Whether the grant includes the session's live screen. */
      readonly includes_live_screen: boolean
      /** How far back the grant's history reaches, in UTC milliseconds, when it reaches back. */
      readonly history_from_ms: number | null
      /** When the grant is scheduled to end, in UTC milliseconds, when it ends. */
      readonly ends_at_ms: number | null
    }
  | { readonly state: 'ended'; readonly reason: 'revoked' | 'expired' }
  | { readonly state: 'closed' }
  | { readonly state: 'refused'; readonly code: string; readonly message: string }
  | {
      readonly state: 'reconnecting'
      /** Why, in words a person reads. */
      readonly reason: string
      /**
       * Whether the reason is that no connection to the host was made for want of room: the host
       * cannot take another from this computer for now, or this computer holds as many to it as it
       * keeps. The reason then names that cause and promises no time, and the screen says it.
       */
      readonly capacity: boolean
    }
  | { readonly state: 'superseded' }

/** One change of an opened session's standing, as native code publishes it. */
export interface StandingEvent {
  readonly session_revision: number
  readonly session_id: string
  /** The opening it belongs to. A screen applies it only when this is the opening it holds. */
  readonly opening: string
  readonly standing: SessionStanding
}

/** What a screen asks for to open a session. */
export interface OpenRequest {
  readonly sessionId: string
  /** The share the screen runs under, or null for the pairing. */
  readonly grantId: string | null
  /** The screen's own token for this opening: up to 64 letters, digits and dashes, used once. */
  readonly opening: string
}

/* ---- First-start setup ------------------------------------------------------------------------
 *
 * Three additions, and they are all reads. Setup is where a person is guided through permissions
 * the operating system grants and this application cannot, so nothing here grants, enables or
 * writes anything: it reads what may be done on this desktop, reads the identity a grant would be
 * recorded against, and opens a settings pane the person asked for.
 */

/**
 * The operating system this application runs on. Setup shows a macOS permission card on macOS only
 * and picks what it says each check does from this; `other` is any system the application is built
 * for that has no list of its own yet.
 */
export type SetupPlatform = 'macos' | 'linux' | 'windows' | 'other'

/** The identity an operating system would record a permission against. */
export interface SetupIdentity {
  /** The operating system this application runs on. */
  readonly platform: SetupPlatform
  /** The bundle identifier this build declares, which is what a grant is filed under. */
  readonly application_id: string
  /** The version this build declares. */
  readonly application_version: string
  /** The executable this application is running from. */
  readonly executable: string | null
  /** Whether that executable sits inside an application bundle. */
  readonly bundled: boolean
  /** The signing identity on that executable, as the platform's own tool names it. */
  readonly signature: SigningIdentity
  /** Whether the identity is the same on the next launch. */
  readonly stable: boolean
  /** Why it is not, when it is not. */
  readonly instability: string | null
  /** What this check did not establish, always stated. */
  readonly unverified: string
  /** The host build this application is in contact with, where there is one. */
  readonly host_build: string | null
  /** The environment that host owns. */
  readonly host_environment: string | null
  /** What this application read of the program that host starts as a worker. */
  readonly helper: SetupHelper
}

/**
 * Where the reading of the host's worker stands: no host at all, a host paired from somewhere else
 * (its files are not here), a host on this machine that names no worker (a release that does not,
 * or a worker whose path is not valid Unicode text), a name that is not a file this application
 * reads, or a file that was named.
 */
export type SetupHelperStatus = 'no_host' | 'elsewhere' | 'not_reported' | 'refused' | 'named'

/** What this application read of the program the host on this machine starts as a worker. */
export interface SetupHelper {
  readonly status: SetupHelperStatus
  /** The file the host named, as it said it. */
  readonly program: string | null
  /** The signature read on that file, where one was asked of the platform. */
  readonly signature: SigningIdentity | null
  /** Whether a grant given to that file survives a rebuild: signed, verified, not ad hoc, by this application's team. */
  readonly stable: boolean
  /** Why not, or what was not read, in words. */
  readonly note: string | null
  /** What this reading never establishes, always stated. */
  readonly unverified: string
}

/** The signature on the application, as the platform reports it. */
export interface SigningIdentity {
  /** Whether the platform read a signature at all. */
  readonly read: boolean
  /** The authority that signed it, where there is one. Absent for an ad-hoc signature. */
  readonly authority: string | null
  /** The team the signature belongs to, where it carries one. */
  readonly team: string | null
  /** The identifier the signature seals, which is what a grant is filed under. */
  readonly identifier: string | null
  /** Whether the signature is ad-hoc: one this machine made, that nothing else can vouch for. */
  readonly ad_hoc: boolean
  /** Whether the platform verified the signature against what it seals, rather than only read it. */
  readonly valid: boolean
  /** What the platform said, where it would not answer. */
  readonly refusal: string | null
}

/** One settings pane this application will open, by name. */
export interface SettingsPane {
  /** The name the interface asks for. */
  readonly id: string
  /** Where the person is going, in the platform's own words. */
  readonly route: string
  /** The address the platform opens that pane with. */
  readonly url: string
}

/* ---- Pairing ------------------------------------------------------------------------------------
 *
 * This computer pairs with a host in native code. The page types a code or presses a button, and
 * is told where the attempt has got to: never an invitation's text, a secret, a key, a transcript,
 * a challenge or a proof. The one secret the page holds is a code a person types into its field.
 */

/** The service codes go through. */
export interface PairingOrigin {
  readonly origin: string
  readonly host: string
  readonly is_default: boolean
}

/* ---- Sync service and recovery -------------------------------------------------------------------
 *
 * The sync service is a choice of its own: the managed service until the person picks another. Recovery
 * keeps an encrypted bundle on it, with the account's sign-in beside this device's signature, and
 * a kit the person keeps. The seed, the locator and the token stay in native code: the page is
 * told where recovery stands and what stops the next step, and a kit is written by native code to
 * a destination the platform's save dialog returned.
 */

/** The sync service this computer is set to use. */
export interface SyncServiceView {
  readonly origin: string
  readonly host: string
  readonly is_default: boolean
}

/** Where recovery stands on this computer. */
export type RecoveryState = 'off' | 'unfinished' | 'on' | 'unsettled'

/** What stops the next step of recovery, and so what the person is asked to mend. */
export type RecoveryBlocker =
  | { readonly reason: 'signed_out' }
  | { readonly reason: 'needs_sign_in' }
  | {
      readonly reason: 'wrong_service'
      /**
       * The service recovery would use: the one the sync service setting names while this computer
       * has no record of a bundle, and the one the record names after.
       */
      readonly sync_service: string
      /** The service the account is signed in to. */
      readonly account: string
    }

/** Why this computer's settings are not in the recovery bundle. */
export type NotSavedWhy =
  | 'service'
  | 'moved'
  | 'no_room'
  | 'settings_file'
  | 'seed'
  | 'bundle'
  | 'records'

/**
 * Where this computer's settings stand in the recovery bundle. `stopped` is the person's own
 * choice, made by removing them from the bundle.
 */
export type SettingsLine =
  | { readonly state: 'saved' }
  | { readonly state: 'not_saved'; readonly why: NotSavedWhy }
  | { readonly state: 'stopped' }

/** Everything the recovery section shows. */
export interface RecoveryView {
  readonly sync_service: SyncServiceView
  readonly state: RecoveryState
  /** The host of the service the record names, once recovery has been started. */
  readonly kept_at: string | null
  readonly blocker: RecoveryBlocker | null
  /**
   * Where the settings stand in the bundle. Absent while recovery is not on, while no step has
   * ended, and while this release does not save them.
   */
  readonly settings?: SettingsLine
}

/**
 * What restoring the saved settings with the kit came to. A closed panel is `cancelled`, and the
 * page is told no path and no key.
 */
export type SettingsRestored =
  | {
      readonly state: 'restored'
      /** When the bundle was last written, in UTC milliseconds. */
      readonly bundle_written_at_ms: number
    }
  | { readonly state: 'already_chosen' }
  | { readonly state: 'file_unreadable' }
  | { readonly state: 'none_saved' }
  | { readonly state: 'unusable' }
  | { readonly state: 'needs_newer' }
  | { readonly state: 'cancelled' }

/** Where a recovery kit was written. */
export interface KitSaved {
  readonly path: string
}

/** One archive the recovery bundle names, as the page lists it for an offline copy. */
export interface RecoveryArchive {
  /** The identifier the page gives back to name the archive to export. */
  readonly archive_id: string
  /** The newest generation the service holds of it, once verified, as decimal text; null when none is offered. */
  readonly generation: string | null
  /** When the writer signed that generation, in UTC milliseconds. */
  readonly published_at_ms: number | null
  /** Why no generation is offered, when none is. */
  readonly withheld:
    | 'nothing'
    | 'refused'
    | 'held_back'
    | 'disagree'
    | 'bundle_disagree'
    | 'host_contradicts'
    | null
  /** The generation the service holds, when it holds only one older than a checkpoint, as decimal text. */
  readonly held_generation: string | null
  /**
   * The generation of the checkpoint that holds the archive back, or the one that two checkpoints
   * name differently, as decimal text.
   */
  readonly checkpoint_generation: string | null
  /**
   * The host whose report holds the archive back, or that the recovery bundle disagrees with, or
   * that names another backup than the one the service holds. Null when the recovery bundle's own
   * checkpoint decides, or when no host is involved.
   */
  readonly host: RecoveryHost | null
  /** What the checkpoints that paired hosts gave this device say of the archive, read when the list was made. */
  readonly pairing: RecoveryPairing
}

/**
 * What the checkpoints that paired hosts gave this device say of an archive: `held`, a host gave
 * one; `owed`, a host this device owns has not given one yet; `none`, no host is owed an answer
 * for it or this device holds none.
 */
export type RecoveryPairing = 'held' | 'owed' | 'none'

/**
 * A host as an archive's line names it: by the name it gives people, which is its own text and is
 * shown as text, and by the mark of its endpoint, which tells it from another host of that name.
 */
export interface RecoveryHost {
  /** Sixteen hexadecimal characters in four groups of four, such as `3fa9-1c07-b2e4-77ab`. */
  readonly mark: string
  /** The name the host gives people. Null when it gave none, or when this device no longer lists it. */
  readonly name: string | null
  /** False when this device no longer lists the host. */
  readonly listed: boolean
}

/** Where an offline copy was written, and what is in it. */
export interface ExportSaved {
  readonly path: string
  /** The archive in it, or null for the recovery bundle alone. */
  readonly archive_id: string | null
  /** The generation exported, as decimal text. */
  readonly generation: string | null
  readonly bytes: number
  /**
   * What the checkpoints that paired hosts gave this device say of the archive, read when the copy
   * was made. Null for the recovery bundle alone, for which nothing is read: `none` is a reading
   * that found no standing, and null is no reading.
   */
  readonly pairing: RecoveryPairing | null
}

/**
 * Why the host on this computer was left as it was when recovery was asked to cover it. The causes
 * a sign-in, an unusable setup or a host's refusal name are the protocol's own words, kept as the
 * backend sends them.
 */
export type HostLeft =
  | { readonly reason: 'no_service' }
  | { readonly reason: 'other_service'; readonly host: string }
  | { readonly reason: 'sign_in'; readonly sign_in: string }
  | { readonly reason: 'setup_under_way'; readonly kit_fingerprints: readonly string[] }
  | { readonly reason: 'other_kit'; readonly host_fingerprint: string }
  | { readonly reason: 'unusable'; readonly why: string }
  | { readonly reason: 'declined'; readonly cause: { readonly kind: string } }

/** What covering the host on this computer with this computer's recovery came to. */
export type HostCoverView =
  | {
      readonly state: 'covered'
      /** The fingerprint of this computer's kit. */
      readonly kit_fingerprint: string
      /** The fingerprint of the kit the host was set up under before, when it was replaced. */
      readonly replaced: string | null
      /** Whether the host was set up under this computer's recovery already. */
      readonly already: boolean
    }
  | { readonly state: 'left'; readonly why: HostLeft }

/* ---- The person's settings -----------------------------------------------------------------------
 *
 * Native code keeps the settings in a file on this computer and is their one source: the page holds
 * no copy of its own, asks for a change and is told what stands. Settings sync keeps the same
 * settings, sealed, at the sync service so the person's other devices find them. It is off until the
 * person turns it on. The key, the identities and the content other devices wrote stay in native
 * code; the page is told how many copies wait for a choice.
 */

/** How the window is coloured: light, dark, or whatever the device is set to. */
export type ColourMode = 'light' | 'dark' | 'system'

/** Where settings sync stands on this computer. */
export type SettingsSyncState = 'off' | 'starting' | 'on'

/** What the page is shown of settings sync. */
export interface SettingsSyncView {
  readonly state: SettingsSyncState
  /** The sync service a collection started now would be kept at, when this computer can sync. */
  readonly service: SyncServiceView | null
  /** The host of the service the collection is kept at, once it was started. */
  readonly kept_at: string | null
  /** How many writes left this computer and have no answer yet. */
  readonly outstanding: number
  /** How many copies of other devices' settings wait for the person to choose. */
  readonly conflicts: number
  /** Whether privacy mode has stopped sync from sending. */
  readonly paused: boolean
  /** What the last step could not do, in words, until a step succeeds. */
  readonly problem: string | null
  /** Drafts, which travel in the same collection once the person asks for that. */
  readonly drafts: DraftsSyncView
  /** Who shares the settings, and who could. */
  readonly devices: DevicesView
}

/** A device that holds the key of the shared settings. */
export interface DeviceMember {
  /** What a command names it by. It is not a key. */
  readonly reference: string
  /** What the person's hosts call it. */
  readonly name: string
  readonly this_computer: boolean
  /** Whether a host still lists it as able to manage the host. */
  readonly vouched: boolean
}

/** A device a host lists that could be given the key. */
export interface DeviceCandidate {
  readonly reference: string
  readonly name: string
}

/** A device this computer kept out of the settings because the person revoked it, that the hosts still list. */
export interface DeviceHeldOut {
  readonly reference: string
  readonly name: string
  /**
   * Whether a revoke for it is on record on this computer: a request it published in a host's feed,
   * which a host may carry out or may have carried out. Sharing with it again is not offered then.
   */
  readonly waiting: boolean
}

/** Settings another of the person's devices shares, which this computer could join. */
export interface DeviceOffer {
  readonly reference: string
  /** What the device that shares it is called, when a host lists it. */
  readonly name: string | null
}

/** What became of a change the person asked for or a host required. */
export interface DeviceHappened {
  readonly what: 'addition' | 'removal' | 'join'
  readonly ended: 'done' | 'cancelled' | 'refused'
  readonly name: string | null
}

/** What the page is shown of who shares the settings. */
export interface DevicesView {
  /** Whether this computer can ask the person to confirm. Without it nothing is added or joined. */
  readonly can_confirm: boolean
  /** Whether this computer was taken out of the shared settings. */
  readonly out: boolean
  /** Whether the shared settings wait to be sealed again by another device, for this computer. */
  readonly waiting: boolean
  readonly members: readonly DeviceMember[]
  readonly candidates: readonly DeviceCandidate[]
  /**
   * Devices this computer took out when the person revoked them, that the hosts still list as
   * unrevoked: the revoke may not have gone through. Sharing with one again is the person's choice,
   * and is asked for as sharing with any device is, unless a revoke for it is on record on this computer.
   */
  readonly held_out: readonly DeviceHeldOut[]
  readonly offers: readonly DeviceOffer[]
  readonly outcomes: readonly DeviceHappened[]
  /**
   * True when native code could not read its list of paired hosts at the last full ask, so the
   * other hosts were not asked who they list: the devices above are then partial.
   */
  readonly hosts_not_asked: boolean
}

/** Why drafts are kept on this computer and not sent. */
export type DraftsKeptWhy = 'private' | 'unreadable' | 'unknown_host' | 'too_large'

/** Drafts kept on this computer and not sent, for one reason. */
export interface KeptDrafts {
  /** What the host is called, when the host is known and has a name. */
  readonly host: string | null
  readonly why: DraftsKeptWhy
  /** When this computer could not read a host's privacy mode: what it said. */
  readonly detail: string | null
  readonly drafts: number
}

/** What the page is shown of keeping drafts in step. */
export interface DraftsSyncView {
  /** Whether the person turned it on. */
  readonly enabled: boolean
  /** The drafts kept on this computer and not sent, with why. */
  readonly kept_here: readonly KeptDrafts[]
  /** What the last step could not do, in words, until a step succeeds. */
  readonly problem: string | null
  /** How many drafts of other devices have been brought down since the application started. */
  readonly arrivals: number
}

/** One version of the settings the person is asked to choose between. */
export interface SettingsVersion {
  /** The colour mode it holds, or null when it holds one this version cannot show. */
  readonly colour_mode: ColourMode | null
  /**
   * When the device that wrote it recorded it, in UTC milliseconds. It is shown and decides
   * nothing: no version is kept, or offered first, for being later.
   */
  readonly updated_at_ms: number
}

/** A version another device wrote, named so a choice can name it. */
export interface SettingsOtherVersion extends SettingsVersion {
  readonly conflict_id: string
}

/** What the person chooses between when two devices changed the same setting. */
export interface SettingsChoice {
  /** This device's own settings. */
  readonly mine: SettingsVersion
  /** Each version another device wrote, in the order this device received them. */
  readonly others: readonly SettingsOtherVersion[]
}

/** The version the person keeps: this device's own, or one another device wrote. */
export type SettingsKeep =
  | { readonly choice: 'mine' }
  | { readonly choice: 'copy'; readonly conflict_id: string }

/** The person's settings, and where keeping them in step with their other devices stands. */
export interface SettingsView {
  readonly colour_mode: ColourMode
  readonly sync: SettingsSyncView
}

/** Which of the outcomes a person is told apart an attempt ended with. */
export type FailureKind =
  | 'malformed'
  | 'device_tries_used'
  | 'service_unreachable'
  | 'service_not_pairing'
  | 'no_host_answered'
  | 'not_authenticated'
  | 'host_tries_used'
  | 'expired'
  | 'timed_out'
  | 'did_not_finish'
  | 'declined'
  | 'withdrawn'
  | 'host_restarted'
  | 'another_device_waiting'
  | 'host_unreachable'
  | 'relay_capacity'
  | 'relay_fault'
  | 'release_skew'
  | 'host_mismatch'
  | 'already_paired'
  | 'not_an_invitation'
  | 'newer_invitation'
  | 'nothing_to_paste'
  | 'camera_denied'
  | 'no_code_found'
  | 'reader_failed'
  | 'store_failed'
  | 'approval_unknown'
  | 'pairing_removed'
  | 'newer_pairing_started'
  | 'paired_again'

/** A kind of failure that carries no wait: every kind except the two of the managed relay service. */
export type WaitlessKind = Exclude<FailureKind, 'relay_capacity' | 'relay_fault'>

/** What every failure of an attempt carries. */
interface FailureCommon {
  /** The tries this computer has left, when the attempt was charged. */
  readonly tries_left: number | null
  /**
   * The paths that still work, in the order given. Present only with `relay_capacity` and
   * `release_skew`, and only when at least one is named. For `relay_capacity` each is exactly as the
   * managed relay service wrote it; for `release_skew` each is this application's own words. The
   * page shows each as text and never builds one.
   */
  readonly alternatives?: readonly string[]
  /**
   * Present, and true, only when the attempt failed after the host had locked its invitation to it:
   * the host then consumes the invitation as expired, and the same code is refused. Sent only for an
   * attempt made through a rendezvous service. A direct invitation, an attempt that never reached
   * the host and one that was resumed after a restart do not carry it.
   */
  readonly invitation_spent?: true
}

/**
 * How an attempt ended. The two kinds of the managed relay service always carry this device's own
 * wait, and no other kind does.
 */
export type PairingFailure =
  | (FailureCommon & { readonly kind: WaitlessKind; readonly retry_after_seconds?: never })
  | (FailureCommon & {
      readonly kind: 'relay_capacity' | 'relay_fault'
      /**
       * This device's own wait, in whole seconds from the moment the attempt ended until it asks
       * the managed relay service again. At most a day, and 0 is possible. The page says it once
       * and never counts it down.
       */
      readonly retry_after_seconds: number
    })

/** What a paired host is shown as. */
export interface PairedHostView {
  readonly name: string | null
  readonly owner: boolean
  /** What this computer may do there, in words. */
  readonly authority: string
  readonly grant_expires_at_ms: number | null
}

/** Where an attempt has got to. */
export type AttemptState =
  | { readonly state: 'idle' }
  | {
      readonly state: 'working'
      readonly stage: 'reaching_service' | 'checking_code' | 'reaching_host'
    }
  | {
      readonly state: 'awaiting_approval'
      readonly value: string
      readonly expires_at_ms: number | null
      readonly rights: readonly string[]
      /** What those rights would let this computer do, in words. */
      readonly authority: string
      readonly grant_expires_at_ms: number | null
    }
  | {
      readonly state: 'reconnecting'
      readonly value: string | null
      readonly expires_at_ms: number | null
    }
  | { readonly state: 'paired'; readonly host: PairedHostView }
  | {
      readonly state: 'ended'
      readonly failure: PairingFailure
      /** How the attempt was made: a direct invitation is tried again only by pasting it again. */
      readonly mode: 'code' | 'direct'
      /** The service a code attempt went through, which its failures name, when known. */
      readonly service: string | null
    }

/** What a person is shown of an invitation read from the pasteboard. */
export interface InvitationSummary {
  readonly mode: 'code' | 'direct'
  readonly origin_host: string | null
  readonly names_another_origin: boolean
  readonly rights: readonly string[] | null
  /** What a direct invitation's rights would let this computer do, in words. */
  readonly authority: string | null
  readonly grant_expires_at_ms: number | null
  readonly expires_at_ms: number | null
}

/** One host this computer is paired with. */
export interface HostRow {
  /**
   * What this application names the host by when it is asked to use it. It is made by native code,
   * and says nothing of the host's identity.
   */
  readonly reference: string
  /** True when this application's commands go to this host now. */
  readonly in_use: boolean
  readonly name: string
  /**
   * What tells this host from another of the same name: sixteen hexadecimal characters in four
   * groups of four, made by native code from the host's endpoint. It is shown beside the name and
   * never used to name or find a host.
   */
  readonly mark: string
  readonly owner: boolean
  /** What this computer may do there, in words. */
  readonly authority: string
  readonly grant_expires_at_ms: number | null
  readonly in_contact: boolean | null
  /**
   * Why this computer reached the host and could not use it, in words: it could not give the host
   * the lease its organisation signs for it. Absent when there is nothing to say.
   */
  readonly refusal?: string
}

/** A session of a host, by the number the host gives it. */
export interface NumberedSession {
  readonly session_id: string
  readonly display_number: string
}

/**
 * What a visit asked of a host when the host refused it: the connection itself (the host would not
 * take this device's connection, or this device could not give it the lease it needs), who the host
 * is, the session the device's visit runs in, or the inbox.
 */
export type RefusedRequest = 'connection' | 'host_info' | 'session_open' | 'attention_read'

/**
 * The inbox native code holds of a paired host that is not the one in use. How contact with the
 * host stands, and what it refused with, is the connection's `others`; a host that refused, or whose
 * account has left, holds no inbox here.
 */
export interface HostInbox {
  /** The host, by the reference the pairing screen lists it under. */
  readonly reference: string
  /** The name the host gives people. */
  readonly name: string
  /** What the page shows of this host's inbox is valid only under this epoch. */
  readonly inbox_epoch: number
  /** The order the inbox was read in, among every read of every host; null when none is held. */
  readonly read_serial: number | null
  /** When the inbox was read, by this device's clock; null when none is held. */
  readonly read_at_ms: number | null
  /** The host's inbox, when native code holds one. */
  readonly result: AttentionReadResult | null
  /** The host's sessions by number, when native code holds its inbox. */
  readonly sessions: readonly NumberedSession[]
  /** The latest visit read the session list and found no rows. */
  readonly session_list_empty: boolean
}

/** What a pass of the inbox answers. */
export interface InboxHosts {
  /** The revision of the connection's state native code stood at when the rows were read. */
  readonly revision: number
  /** One row for each host visited that is still one of the others. */
  readonly hosts: readonly HostInbox[]
}

/** A registration the host may or may not have taken: its answer was lost or it could not say. */
export interface PushUnknown {
  /** The action the registration was sent under, which a request for another one names. */
  readonly action_id: string
}

/** Where one paired host's notifications stand, as native code tells it. */
export interface PushHostView {
  /** The host, by the reference the pairing screen lists it under. */
  readonly reference: string
  /** Off, working, on, or stopped for something the person or the network can mend. */
  readonly state: 'off' | 'working' | 'on' | 'needs_attention'
  /** What is true now, in words. */
  readonly words: string
  /** True when what stopped it is the system's notification setting, which only the person changes. */
  readonly settings: boolean
  /**
   * What the person chose for the notification's text: true shows what needs them, false shows only
   * that something does. It is the choice as recorded, which the host is told when it is on.
   */
  readonly previews: boolean
  /**
   * The registration whose outcome nobody knows, when there is one and nothing is running: the
   * words say so, and native code makes a new registration only when the person asks for it, naming
   * this one. Absent when there is none.
   */
  readonly unknown?: PushUnknown
}

/** What the screen shows of notifications: whether this device has any, and each paired host's. */
export interface PushView {
  /** A phone has notifications to turn on. A computer has none, and the screen shows nothing of them. */
  readonly available: boolean
  readonly hosts: readonly PushHostView[]
  /**
   * The place of this view among the views native code has read, counted from one: a view read
   * later has a higher number. Views reach the page by several routes (a change event, the answer
   * to a command) and do not arrive in the order they were read, so the page keeps the view with
   * the highest number it has seen and drops any older one.
   */
  readonly revision: number
}

/** Where this device reads a code from, besides the pasteboard. A computer reads from neither. */
export interface PairingSources {
  /** The device has a camera the scanner can use. */
  readonly camera: boolean
  /** The device offers a picker for pictures. */
  readonly photo: boolean
}

/** Everything the pairing screen shows. */
export interface PairingView {
  readonly origin: PairingOrigin
  readonly device_name: string
  readonly state: AttemptState
  readonly invitation: InvitationSummary | null
  readonly sources: PairingSources
  /** The hosts this computer is paired with. Empty, and no answer, when `hosts_known` is false. */
  readonly hosts: readonly HostRow[]
  /**
   * False when native code could not read the list of paired hosts: `hosts` is then empty and says
   * nothing of the hosts this computer is paired with.
   */
  readonly hosts_known: boolean
  /**
   * False when native code does not know which host is in use. Every row then says `in_use` false,
   * which says nothing of the host that is in use: no screen marks a row as in use from it.
   */
  readonly in_use_known: boolean
  /**
   * False until native code has read the choice once. `in_use_known` is false then too, but no
   * read has failed: the page says nothing of the choice until this is true.
   */
  readonly in_use_settled: boolean
}

/**
 * What stands where the pairing screen would be when this device's pairing records are still not
 * open at a try made after the start: the words native code says, which replace the ones the page
 * holds.
 */
export interface PairingUnavailable {
  readonly unavailable: string
}

/** What taking an invitation in from the pasteboard, the camera or a picture found. */
export interface IntakeView {
  readonly invitation: InvitationSummary | null
  readonly failure: WaitlessKind | null
  readonly cleared: boolean
  readonly declined: boolean
  /**
   * Nothing was taken in, and nothing is wrong: the person closed the scanner or the picker, or a
   * newer intake, a stop or an attempt came first.
   */
  readonly cancelled: boolean
}

/**
 * What the system says of this application's use of the camera: the person allowed it, the system
 * will ask when the camera is first used, or the system asks no more and only the settings page
 * can allow it.
 */
export type CameraAccess = 'granted' | 'prompt' | 'denied'

/** The ceremony this computer offers an owner. */
export type CeremonyKind =
  | 'touch_id'
  | 'password'
  | 'face_id'
  | 'passcode'
  | 'biometric'
  | 'screen_lock'
  | 'windows_hello'
  | 'none'

/** One fact a confirmation names: what it is, and its exact value. */
export interface ConfirmationFact {
  readonly label: string
  readonly value: string
  /** True for an address, a hash or a list of identifiers, which is read character by character. */
  readonly code: boolean
}

/** One confirmation a host this computer owns asks for. */
export interface ConfirmationRequest {
  readonly reference: string
  readonly host_name: string
  readonly title: string
  readonly detail: string | null
  readonly value: string | null
  /** Everything the confirmation covers beyond the sentence, one fact to a line. */
  readonly facts: readonly ConfirmationFact[]
  /**
   * What the host says in its own words about what the request would grant: a notice for each
   * capability it describes, code placed outside the plugin sandbox and a command that starts
   * differently.
   */
  readonly notice: string | null
  /** What the publisher says in its own words about the release, quoted apart from the host's. */
  readonly statement: string | null
  /**
   * What the host reads of where the release's bridge is placed, exactly, where the release
   * declares a placement and the host says it writes that reading. It is the host's, captioned
   * apart from the publisher's words; otherwise the text stays in the publisher's.
   */
  readonly placement: string | null
  /**
   * What the host reads of the release's command integration, exactly, where the request would
   * grant one. It is the host's, captioned apart from the publisher's words.
   */
  readonly reading: string | null
  readonly expires_at_ms: number
  readonly checkable: boolean
}

export type SetupStatus =
  | 'available'
  | 'pending'
  | 'unknown'
  | 'refused'
  | 'completed'
  | 'excluded'

export type SetupFinish = SetupStatus | 'not_sent'

export interface SetupRow {
  readonly attempt: string | null
  readonly previous_attempt: string | null
  readonly earlier_unknown: boolean
  readonly previous: 'completed' | 'refused' | null
  readonly plugin_id: string
  readonly label: string
  readonly status: SetupStatus
  readonly reference: string | null
}

export interface SetupList {
  readonly visit: string
  readonly host_device_id: string
  readonly environment_id: string
  readonly rows: readonly SetupRow[]
  /** The agents whose program the host looked for and did not find: the palette draws no start for them. */
  readonly not_found: readonly string[]
}

/** The confirmations this computer's hosts ask for. */
export interface OwnerView {
  readonly ceremony: CeremonyKind
  readonly requests: readonly ConfirmationRequest[]
  /**
   * False until the last visit read the list of paired hosts, and where it could not: `requests`
   * then says nothing of what the hosts wait for.
   */
  readonly hosts_known: boolean
}

/**
 * How a review ended. `unknown` is an answer the host was sent and never acknowledged: it may have
 * taken it, and whether it did shows in what it lists next.
 */
export type ReviewOutcome =
  | 'confirmed'
  | 'not_confirmed'
  | 'expired'
  | 'cannot_check'
  | 'no_ceremony'
  | 'unknown'

/* ---- Revoking a device -------------------------------------------------------------------------
 *
 * A computer that owns a host lists its devices and revokes one. The host on this computer takes the
 * revocation from native code at once; any other host is reached through its authority feed, which
 * the host reads and answers in. The page names a host and a device by references native code gave
 * it, and a revocation is done only once the host's acknowledgement has been read.
 */

/** How a revocation request reaches a host. */
export type RevocationRoute = 'direct' | 'feed'

/**
 * Whether a host listed its devices when asked just now: it did, it would not list them to this
 * computer, it could not take another connection from this computer (`host_full`), this computer's
 * own budget of connections to it was used so the host was not asked (`budget_full`), or it did
 * not answer.
 */
export type RevocationContact = 'answered' | 'refused' | 'host_full' | 'budget_full' | 'silent'

/** Why a host refused a request. */
export type RevocationRefusal = 'no_owner_authority' | 'unknown_target' | 'superseded'

/**
 * Where one device's revocation stands. Only `done` is a revocation carried out: the host
 * acknowledged it and every session confirmed it.
 */
export type RevocationStanding =
  | { readonly state: 'active' }
  | { readonly state: 'revoked' }
  | { readonly state: 'sent'; readonly at_ms: number; readonly host_lists_revoked: boolean }
  | {
      readonly state: 'acknowledged'
      readonly at_ms: number
      readonly pending_workers: number | null
      /** Whether the host's own list shows the device as revoked. A host that acknowledged and does not contradicts its feed. */
      readonly host_lists_revoked: boolean
    }
  | { readonly state: 'done'; readonly at_ms: number }
  | { readonly state: 'refused'; readonly reason: RevocationRefusal }

/** What a host's feed holds of its last acknowledgement. */
export interface RevocationAcknowledged {
  readonly at_ms: number
  readonly revision: number
  readonly pending_workers: number | null
}

/** A host's feed, as this computer read it. */
export interface RevocationFeed {
  readonly read: boolean
  readonly problem: string | null
  /** The feed answers that it removed the host: nothing published there reaches it. */
  readonly removed: boolean
  /** Whether the host has written anything in this feed. */
  readonly host_wrote_here: boolean
  readonly last_acknowledgement: RevocationAcknowledged | null
  readonly outstanding: number
  /** How often a host reads its feed while it is online, in seconds. */
  readonly poll_interval_seconds: number | null
}

/** One device of a host. */
export interface RevocationDevice {
  readonly reference: string
  readonly name: string
  readonly platform: 'macos' | 'windows' | 'linux' | 'ios' | 'android'
  /** Whether it holds the right to manage the host. */
  readonly manages_host: boolean
  /** Whether it is this computer, which does not revoke itself. */
  readonly this_computer: boolean
  readonly standing: RevocationStanding
  /**
   * When the feed last said the standing, in UTC milliseconds, for a standing native code keeps
   * from an earlier read because it could not read the feed this time. Null for one read now.
   */
  readonly stale_since_ms: number | null
}

/** One host this computer can revoke devices on. */
export interface RevocationHost {
  readonly reference: string
  readonly name: string
  readonly route: RevocationRoute
  readonly contact: RevocationContact
  /** When the devices below were listed, in UTC milliseconds. */
  readonly listed_at_ms: number | null
  /** When the host says it last read its feed, in UTC milliseconds. */
  readonly host_synchronised_at_ms: number | null
  /**
   * Whether the host says that its reading of the feed is not current: its last attempt failed,
   * its last synchronisation is older than the bound, or its age cannot be told.
   */
  readonly host_feed_stale: boolean
  readonly devices: readonly RevocationDevice[]
  /** The host's feed, for a host reached through one. */
  readonly feed: RevocationFeed | null
}

/** Why this computer's reading of its own mailbox stopped before it read the mailbox through. */
export type MailboxStop = 'unreachable' | 'refused' | 'waiting' | 'capacity' | 'records' | 'full'

/**
 * This computer's reading of its own mailbox, where a host says that its feed changed. A host's
 * acknowledgement is read from its feed whatever the mailbox does, so a stop here costs no answer
 * to a revocation.
 */
export interface MailboxView {
  /** When the mailbox was last read through, in UTC milliseconds; null before the first time. */
  readonly last_read_ms: number | null
  /** How many announcements from the hosts this computer is paired with it has taken. */
  readonly announcements: number
  /** Why the last reading stopped before it read the mailbox through; null when it did not. */
  readonly stopped: MailboxStop | null
  /**
   * What the service named, as it wrote it, when the reading stopped for want of managed capacity:
   * the paths that still work. Empty for every other stop.
   */
  readonly alternatives: readonly string[]
}

/** Every host this computer can revoke devices on. */
export interface RevocationView {
  /** The ceremony this computer offers, which names the revoke button. */
  readonly ceremony: CeremonyKind
  /** The service a request for a paired host is published at; null when there is none to publish at. */
  readonly feed_origin: string | null
  readonly mailbox: MailboxView
  readonly hosts: readonly RevocationHost[]
  /**
   * False when native code could not read the list of paired hosts: `hosts` then holds at most the
   * host on this computer, and says nothing of the paired hosts there are.
   */
  readonly hosts_known: boolean
}

/* ---- Voice ------------------------------------------------------------------------------------
 *
 * The page drives a voice call and never carries one. Section 15 ¶2 puts capture, playback and the
 * media path in native code, so what crosses this boundary is a request and an answer: the page
 * asks for a call, the native side makes the offer, sends it to the host and applies what comes
 * back, and the page is told what happened. A screen that held a peer connection would be the
 * `getUserMedia` path that paragraph forbids, wearing a different name.
 */

/** What the page asks for when it starts a call. */
export interface VoiceStartRequest {
  /**
   * Which provider the preparation the person was shown named. The device decides from it, before
   * the host has answered, whether it needs an account for the call: a call on the host owner's
   * own key is controlled through the host and holds none.
   */
  readonly provider: 'managed' | 'own_key'
  /** The sessions the call may reach, as the preparation the person was shown answered them. */
  readonly sessionIds: readonly string[]
  /**
   * The preparation the person was shown, as the host answered it. The host refuses a start whose
   * preparation no longer describes what the call would reach, do or be carried by.
   */
  readonly prepared: string
  /** Seconds of call to ask the service to authorise. */
  readonly durationSeconds: number
  /** Minor units to hold for reasoning and tools, or null to ask for none. */
  readonly reasoningBudgetMinor: string | null
  /**
   * An earlier start of this device to this host that this start names, because the host holds it:
   * the host then admits this start in its place. Only a "Start again" press sets it, and only to
   * a start the device keeps, which a notice or a refusal of the host named. A plain start sets
   * none.
   */
  readonly afterActionId?: string
  /**
   * The version of the managed rate the person was shown, as the host's preparation answered it.
   *
   * A start names it so the call runs under the terms the person saw. The service refuses a
   * version that is no longer current, and the answer carries the rate as it is now. A call on the
   * host owner's own key has no rate, so it names none.
   */
  readonly expectedRateVersion: string | null
}

/** One action a voice grant permits by default, as the person is shown it before allowing it. */
export interface VoiceScopeAction {
  readonly action: VoiceAction
  /** The sentence the protocol states the action in. */
  readonly sentence: string
  /** True when using it still takes a confirmation on an unlocked screen every time. */
  readonly needs_unlocked_screen: boolean
}

/** What allowing voice on this device permits when the person chooses nothing further. */
export interface VoiceScope {
  readonly actions: readonly VoiceScopeAction[]
  /**
   * What a person may add to that, each in the sentence that states it. Empty while no spoken
   * request reaches the host, so that nobody is asked to allow what cannot happen.
   */
  readonly optional: readonly VoiceScopeAction[]
}

/**
 * What allowing voice came to: the sentences the grant states, what it could not carry, and what
 * the answer showed of the fence that replacing the grant owed. The device the grant is for is not
 * in it; native code holds that identity.
 */
export interface VoiceAllowed {
  readonly statement: VoiceGrantResult['statement']
  /** The actions asked for that this device's own access to the host does not include. */
  readonly not_held_by_device: readonly VoiceAction[]
  /**
   * The workers' status for the calls the replacement ended, read as a stop's is: that it owed no
   * fence, the barrier as the host's wait for it left it (without the names of the actions the
   * fence named; a worker still `pending` may yet take up what one of those calls sent), or that
   * the answer gave no status this build could read.
   */
  readonly fence: VoiceFence
}

/** What the page asks when the person allows voice for some of a host's sessions. */
export interface VoiceAllowRequest {
  /** The sessions a call may reach. A call is bound to sessions the grant names. */
  readonly sessionIds: readonly string[]
  /** The actions to permit, or null for the default scope. */
  readonly actions: readonly VoiceAction[] | null
  /**
   * The environment of the host what the person was shown was read from. The change is sent only
   * if the application is connected to that host now.
   */
  readonly environmentId: string
}

/** Which of the two local silences a control acts on. */
export type VoiceMute = 'microphone' | 'playback'

/**
 * What the native call is doing, as the local side alone can report it.
 *
 * Every field here is read from the call this device is holding, so it stays true when nothing can
 * be reached: KR-REQ-15.17 keeps local mute and closure working when the broker fails, and a
 * screen that learned its own mute state from a service would lose it at exactly the moment it
 * matters.
 */
export interface VoiceCallState {
  /** Whether this device is holding a call that is permitted. */
  readonly running: boolean
  /**
   * Whether this device holds a call that does not run: one being set up, before the host has said
   * whether it made it too, or one being given up. There may be no call to name yet, and it can be
   * ended without naming it.
   */
  readonly setting_up: boolean
  /** Whether what the device holds is being ended, so that nothing more can be asked of it. */
  readonly ending: boolean
  /** What the microphone is doing, in the native layer's own vocabulary. */
  readonly capture: string
  /** Whether the model's voice is coming out of this device. */
  readonly playing: boolean
  /**
   * The call's own control channel to the voice service: `none` when it holds none, `connecting`
   * while it opens its first socket, `connected`, or `unreachable` once an attempt has failed and
   * until a socket is held again. Whether the voice service is answering is read from here and
   * nowhere else.
   */
  readonly control: string
  /**
   * Milliseconds from the start of the call to the device's receipt of the news that audio was
   * played out of it for the first time. An estimate for the device runs, never drawn.
   */
  readonly first_audio_ms?: number
  /**
   * Whether the host the call belongs to is being reached: `none` with no call, `reachable`, or
   * `lost`. A different fact from this application's own connection, which follows the host the
   * person chose to browse.
   */
  readonly host: string
  /**
   * The call, as the host described it without the provider's answer. Present while the call runs
   * and while it is being set up, which is what a screen that was loaded again finds a call by.
   */
  readonly session: VoiceSessionDescriptor | null
  /** How the last call ended, until another starts. */
  readonly ended: VoiceEnded | null
  /** The delegations the provider announced, and what this version did with each. */
  readonly delegations: readonly VoiceDelegationRow[]
  /**
   * How the host's sender is getting on with the call's opening context, once the call has asked
   * for it: sending, done or stopped, with the counts and what stopped it, in words for a person.
   */
  readonly context?: VoiceContextView | null
  /**
   * What the call met that a person is told, each problem once, from the moment it was met until
   * another call begins: the screen shows them on the running call, and after it for the person who
   * starts the next. This is native code's own state for the screen, not a kept type.
   */
  readonly problems: readonly VoiceProblem[]
  /**
   * What this device could not finish and the host may still hold open, until the moment the call
   * would have closed. It outlives the call that left it.
   */
  readonly owed: readonly VoiceOwed[]
  /**
   * Whether any call that ended has still to say what the voice service did about it. While it is
   * true the service's answer may yet arrive as something owed, whatever call the device holds or
   * has since ended, and a screen keeps reading.
   */
  readonly finalising: boolean
}

/** What kind of problem a call met. */
export type VoiceProblemKind =
  | 'opening_context'
  | 'host_path'
  | 'no_such_call'
  | 'spoken_requests'

/** A problem a call met, in words for a person. */
export interface VoiceProblem {
  /**
   * `opening_context` when the call was not given all of the host's context as its opening context
   * (the host did not give it, the voice service took part of it, or the call ended first);
   * `host_path` when the host answered and would not say the call is still its own; `no_such_call`
   * when the last call found that the voice service has no such call for this account;
   * `spoken_requests` when the call can no longer hand a spoken request to the host, because what
   * was said may not all have been heard and read.
   */
  readonly kind: VoiceProblemKind
  /** What a person is told. */
  readonly words: string
  /** Whether what it says no longer holds: the host that would not vouch for the call answered since. */
  readonly over: boolean
}

/** What the host did about the end of a call, kept apart from what happened on this device. */
export type VoiceHostEnd =
  | { readonly kind: 'revoked'; readonly fence: VoiceFence; readonly broker_notified: boolean }
  | { readonly kind: 'not_held'; readonly words: string }
  | { readonly kind: 'refused'; readonly words: string }
  | { readonly kind: 'not_told'; readonly words: string }
  | { readonly kind: 'not_needed' }

/** How a call ended. */
export interface VoiceEnded {
  /** Why, as a word the screen branches on. */
  readonly cause: string
  /** Why, in words for a person. */
  readonly words: string
  /** Whether the call's media was stopped on this device. */
  readonly closed_locally: boolean
  /** What the host did. */
  readonly host: VoiceHostEnd
  /**
   * What the voice service did: `pending` while its closure is awaited, then `closed`,
   * `closed_by_service`, `closed_by_host`, `closed_over_http` or `not_confirmed`; `unknown` when
   * the host never said whether it made a call, so the service may hold one this device cannot
   * name; `not_needed` when the host never created a call. A call the host controls on its owner's
   * own key has no voice service: its end is `closed_by_host`, `left_to_host` when the host did not
   * confirm the provider's closure, and `host_unknown` when the host never said whether it made
   * the call.
   */
  readonly broker: string
}

/** Where the host's sender stands with a call's opening context, as native code words it. */
export interface VoiceContextView {
  /** `sending`, `done` or `stopped`. */
  readonly state: string
  /** How many parts the host has sent. */
  readonly appended: number
  /** How many parts it has to send, or 0 while it has not said. */
  readonly of: number
  /** How many parts the host sent and did not learn whether the provider took. */
  readonly unconfirmed: number
  /** What stopped it, for `stopped`. */
  readonly stopped_by: string | null
  /** What a person is told. */
  readonly words: string
}

/** A delegation the provider announced, and the answer this version gives it. */
export interface VoiceDelegationRow {
  /** The provider's identifier. Correlation data, never authority. */
  readonly delegation_id: string
  /**
   * Where in the call it happened, in milliseconds from its start, or null when the voice service
   * did not say: a delegation listed when the control attached.
   */
  readonly offset_ms: number | null
  /**
   * What became of it. `not_done` for every delegation while this version acts on no spoken
   * request. A call that hands spoken requests to the host, which only a test or the debug build's
   * probe makes, also says `collecting`, `asking`, `refused`, `not_sent`, `performed`, `admitted`,
   * `confirmation_required`, `cancelled`, `host_refused` and `unknown`.
   */
  readonly state: string
  /** Whether the model was told what became of it. */
  readonly told: boolean
  /** Why, for a state that names a cause; absent while this version acts on nothing. */
  readonly cause?: string
}

/** Something this device could not finish, which the host may still hold open. */
export interface VoiceOwed {
  /**
   * `revocation` when a call's grant may still be live; `start_unknown` for a start never answered
   * and `start_unconfirmed` for a start whose creation the host could not confirm, which are the
   * only start entries the device shows; `service_close` when the voice service has not confirmed
   * that it closed a call; `host_close` when a call on the host owner's own key was left to the
   * host to close at the provider.
   */
  readonly kind: string
  /** What a person is told. */
  readonly words: string
  /** The action a start was sent under, for the start entries. */
  readonly action_id: string | null
  /** The call whose grant may be live, for `revocation`. */
  readonly voice_session_id: string | null
  /** The moment the grant ends by itself, in milliseconds since the epoch. */
  readonly until_ms: number
  /** What the list of hosts names the host this is owed to by. */
  readonly host_reference: string
  /** The name the host gives people. */
  readonly host_name: string
}

/**
 * What the host's answer to ending a call showed of the fence its withdrawal owed: that it owed
 * none (`not_owed`, the word native code gives it), the barrier of the workers it waited for
 * (without the names of the actions the fence named), or that the answer gave no status this build
 * could read, so whether every worker holds the revision that refuses what the call sent is not
 * known here. The grant is revoked in each. A page that meets a kind it does not know reads it as
 * `unreadable`, never as `not_owed`.
 */
export type VoiceFence =
  | { readonly kind: 'not_owed' }
  | { readonly kind: 'barrier'; readonly barrier: NonNullable<VoiceStopResult['barrier']> }
  | { readonly kind: 'unreadable' }

/** What ending a call did, locally and on the host. */
export interface VoiceClosure {
  /** Whether this device's own call was closed. True whenever a call was running. */
  readonly closed_locally: boolean
  /**
   * What the host's answer showed of its fence, or null when there was no answer to read: the host
   * could not be told, or its answer was not one to a stop.
   */
  readonly fence: VoiceFence | null
  /** Why the host could not be told or its answer not read, when it could not. */
  readonly host_failure: HostError | null
  /**
   * Whether the host answered that it holds no call of this device by that name. A stop from this
   * device can end nothing more there; the answer says nothing of a grant or of the workers' fence.
   */
  readonly not_held: boolean
}

/** A link the backend is willing to open. */
export interface ApprovedLink {
  readonly scheme: string
  readonly url: string
  readonly host: string | null
}

/** Names one quiet item: the session, the question and the revision the person was shown. */
export interface LinkItemParams {
  readonly session_id: SessionId
  readonly question_id: QuestionId
  readonly expected_revision: QuestionRevision
}

/** What `linkItemOpen` is given: the item, and the address line the page drew from its facts. */
export interface LinkItemOpenParams extends LinkItemParams {
  readonly drawn: string
}

/**
 * What the page draws of one item whose address this phone offers. The host is ASCII and lower
 * case, and the registrable domain is the span of it from byte `domain_start` up to `domain_end`.
 * The page marks that span, draws the whole host, and says nothing of who owns the domain.
 */
export interface LinkFacts {
  readonly session_id: SessionId
  /** The computer's environment, which names the computer the session runs on. */
  readonly environment_id: EnvironmentId
  readonly question_id: QuestionId
  /** The revision these facts were read at. */
  readonly revision: QuestionRevision
  /** When the item ends if nothing else ends it. */
  readonly expires_at_ms: TimestampMs
  readonly host: string
  readonly domain_start: number
  readonly domain_end: number
  /** The port, when it is not the default one for `https`. */
  readonly port: number | null
  /** The path's shortened form. It holds no query and no fragment. */
  readonly path: string
  /** The address line as it is drawn: the host, the port when there is one, and `path`. */
  readonly drawn: string
}

/**
 * Why this phone does not offer an item or does not open it. The first group is the address's own:
 * the page says a sentence by kind, offers Dismiss and shows no address. The second is the item's
 * state on the computer. The third is what an open can come to: `no_browser` means the phone has no
 * default browser that takes the address (the system's choice for a web address is none, its chooser,
 * a forward to another profile, an activity that cannot be used (not exported, disabled, suspended,
 * or not among the listed matches), or an application that takes some web addresses and not every
 * one), so the item stays and the person can press again after choosing one;
 * `hand_off_failed` means the platform did not take the address. iOS never answers `no_browser`.
 */
export type LinkRefusalKind =
  | 'not_https'
  | 'bytes_outside_the_set'
  | 'unparsable'
  | 'credentials'
  | 'bad_label'
  | 'trailing_dot'
  | 'ip_address'
  | 'punycode'
  | 'unknown_suffix'
  | 'no_registrable_domain'
  | 'own_callback'
  | 'no_address'
  | 'ended'
  | 'changed'
  | 'unreachable'
  | 'not_an_item'
  | 'mismatch'
  | 'busy'
  | 'no_browser'
  | 'hand_off_failed'

/** A refusal. It carries its kind alone: a refused address never reaches the page in any form. */
export interface LinkRefusal {
  readonly kind: LinkRefusalKind
}

/**
 * What `linkItemView` answers. `consumed` says that the address was handed over once already and that
 * the end of the item on the computer was not confirmed: it gives no facts, so no address, the page
 * offers no Open for it, and the card stays with Dismiss. A page that shows the item anew, after the
 * sheet was closed, learns it from this answer.
 */
export type LinkItemView =
  | { readonly outcome: 'facts'; readonly facts: LinkFacts }
  | { readonly outcome: 'consumed' }
  | { readonly outcome: 'refused'; readonly refusal: LinkRefusal }

/**
 * What `linkItemOpen` answers. `ended` false means the platform took the address and the end of
 * the item on the computer was not confirmed: the card stays with Dismiss, and nothing opens again.
 */
export type LinkItemOpened =
  | { readonly outcome: 'opened'; readonly ended: boolean }
  | { readonly outcome: 'refused'; readonly refusal: LinkRefusal }

/** What `linkItemDismiss` answers. */
export type LinkItemDismissed =
  | { readonly outcome: 'ended' }
  | { readonly outcome: 'refused'; readonly refusal: LinkRefusal }

/** A completed, verified attachment, as `upload.finish` published it. */
export type { AttachmentHandle }

/** One image the person explicitly imported. */
export interface ImportedImage {
  readonly url: string
  readonly media_type: string
  readonly bytes: number[]
}

/** One thing an export deliberately does not carry. */
export interface Omission {
  readonly kind: string
  readonly detail: string
  readonly count: number
}

/** What an export wrote. */
export interface Written {
  readonly path: string
  readonly byte_len: number
  readonly omissions: readonly Omission[]
}

/** The terminal size an export records. */
export interface ExportDimensions {
  readonly columns: number
  readonly rows: number
}

/** One node as an archive carries it. */
export interface ArchivedNode {
  readonly id: string
  readonly revision: string
  readonly body: unknown
  readonly at_ms: number
}

/** One recorded slice of terminal output. */
export interface RecordedFrame {
  readonly at_ms: number
  readonly text: string
}

/** The file a person chose for the read check, as the page is told of it: its name and no path. */
export interface ChosenFile {
  readonly name: string
}

/** What the application holds for the read check, as the page is told of it. */
export interface HeldFile {
  /**
   * The platform's file dialog is open. Its answer may replace the file held, so nothing is known
   * of the file the next run reads, and no run is allowed. On some platforms the window does not
   * wait for the dialog: a screen opened again meanwhile reads this.
   */
  readonly dialog_open: boolean
  /** The file chosen that no run has taken, or none. */
  readonly file: ChosenFile | null
}

/**
 * The answer of a mutation: the receipt, and the method's own result when the host returned one.
 *
 * The receipt is what makes an input state "applied", so it travels beside the value rather than
 * being folded into it.
 */
export interface Settled<T = unknown> {
  readonly receipt: Receipt | null
  readonly value: T | null
  /**
   * The action's durable identity.
   *
   * It exists from the moment the request is submitted, before any receipt, so a submission whose
   * outcome is unknown is still one the interface can ask about rather than resubmit.
   */
  readonly action_id: string | null
  /**
   * Whether the answer to the request was lost: the connection ended after it was sent, so the host
   * may hold no receipt for it, or one that can still become a refusal. False is the worker's own
   * word, an outcome it could not establish included. Absent is read as lost: only a word the host
   * gave settles an outcome as final.
   */
  readonly answer_lost?: boolean
}

/** What the page names to release an action from the connection's book of unresolved ones. */
export interface ActionSettleParams {
  readonly session_id: string
  readonly action_id: string
}

/** What a person's answer to a question came to. */
export type AnswerOutcome =
  /**
   * The worker took it. `leftover` is true when an answer kept earlier for the question could not
   * be removed afterwards; it stays kept, and is never sent again.
   */
  | {
      readonly outcome: 'taken'
      readonly resolution: QuestionResolveResult
      readonly leftover: boolean
    }
  /** The host did not confirm that it took it, so a copy is kept on this device. */
  | { readonly outcome: 'kept'; readonly draft: KeptAnswer }
  /**
   * The host took a send of an answer to this question, one the kept record carried. When
   * `refused` is null nothing was sent now; otherwise this press sent `refused`, which the host
   * refused because the question was answered. It claims no order of the two sends. The copy kept
   * is retired by an answer, and stays until it is dismissed by a send of a kept answer.
   */
  | { readonly outcome: 'landed'; readonly action_id: string; readonly refused: string | null }
  /**
   * The host has an earlier send of an answer to this question and has not finished with it.
   * Nothing was sent now, and the copy stays kept.
   */
  | { readonly outcome: 'waiting'; readonly action_id: string }
  /**
   * An earlier send of an answer to this question ended with an outcome the host could not
   * establish, and nothing has shown it yet. Nothing was sent or kept; the next press names the
   * send it carries.
   */
  | { readonly outcome: 'held'; readonly action_id: string }

/** Whether a stored draft still goes where it was written for, or waits for a person's choice. */
export type StoredMark = 'open' | 'conflicted' | 'orphaned'

/** A draft as this device's store keeps it. */
export interface StoredDraft {
  readonly id: string
  /** The version of it that the next save names. */
  readonly revision: string
  readonly sessionId: string
  readonly applicationInstanceId: string | null
  readonly agentBindingRevision: string | null
  readonly state: StoredMark
  readonly text: string
  /** The completed uploads on it, without their previews. */
  readonly attachments: readonly AttachmentHandle[]
  /** The draft this one was kept beside: when two windows changed the same draft, or when another device wrote it. */
  readonly copyOf: string | null
  /** True when the copy is another device's draft, brought down. */
  readonly fromAnotherDevice?: boolean
  readonly createdAtMs: string
  readonly updatedAtMs: string
}

/** The drafts of the store, and how many of its files could not be read. */
export interface StoredDrafts {
  readonly drafts: readonly StoredDraft[]
  readonly unreadable: number
  /** The removals an earlier run began and could not finish, each naming the version to remove. */
  readonly pendingRemovals: readonly DraftDiscardRequest[]
  /**
   * Whether every place that can say a draft was sent was read. While it is `unknown` no stored
   * draft is put in a composer by itself: it can be the text of a message that was sent.
   */
  readonly sources: 'known' | 'unknown'
  /** What the list of removals is: readable, unreadable now, or damaged (the one state a person can set aside). */
  readonly ledger: 'ok' | 'unreadable' | 'damaged'
}

/** A message sent over a channel that confirms nothing, as this device keeps it apart from the drafts. */
export interface StoredChannelMessage {
  readonly actionId: string
  readonly holdId: string | null
  /** The page's own identity for the submission. */
  readonly localId: string
  readonly sessionId: string
  readonly applicationInstanceId: string | null
  readonly agentBindingRevision: string | null
  readonly environmentId: string | null
  /** What the person called the host when it was sent. */
  readonly hostName: string
  /** The whole text, only in a read that asked for it. */
  readonly text?: string
  readonly sentAtMs: string
}

/** The record of a send whose outcome nobody could establish, which holds the next message to its session. */
export interface StoredHold {
  readonly holdId: string
  /** The action, once the host's answer named one. */
  readonly actionId: string | null
  readonly localId: string
  readonly sessionId: string
  readonly applicationInstanceId: string | null
  readonly agentBindingRevision: string | null
  readonly environmentId: string | null
  readonly hostName: string
  readonly sentAtMs: string
  /** The exact stored records the press wrote for the sent text. */
  readonly drafts: readonly DraftDiscardRequest[]
}

/** How many files of one kind could not be read: another layout, or not now. */
export interface UnreadableCount {
  readonly layout: number
  readonly now: number
}

/** What the store of channel messages holds, and what it holds to. */
export interface ChannelMessageList {
  readonly messages: readonly StoredChannelMessage[]
  readonly holds: readonly StoredHold[]
  /** The names of records of this layout whose bytes do not parse, which a person can remove. */
  readonly damagedHolds: readonly string[]
  readonly unreadableMessages: UnreadableCount
  readonly unreadableHolds: UnreadableCount
  readonly used: { readonly entries: number; readonly bytes: number }
  readonly limits: { readonly entries: number; readonly bytes: number; readonly holds: number }
}

/** A message to keep, whole, before the draft that held it goes. */
export interface ChannelMessageKeep {
  readonly actionId: string
  /** The record of the send this ends, removed with the keep. */
  readonly holdId: string | null
  readonly localId: string
  readonly sessionId: string
  readonly applicationInstanceId: string | null
  readonly agentBindingRevision: string | null
  readonly environmentId: string | null
  readonly hostName: string
  readonly text: string
  readonly sentAtMs: string
  /** The stored records that held the text: at most two. */
  readonly drafts: readonly DraftDiscardRequest[]
}

/**
 * What to remove: the messages with these identities, and no others. A message kept after the
 * window listed them is not named, so it stays.
 */
export interface ChannelMessageRemoval {
  readonly actionIds: readonly string[]
}

/** A record of a send to make, before the send. */
export interface ChannelHoldCreate {
  readonly holdId: string
  readonly localId: string
  readonly sessionId: string
  readonly applicationInstanceId: string | null
  readonly agentBindingRevision: string | null
  readonly environmentId: string | null
  readonly hostName: string
  readonly sentAtMs: string
  readonly drafts: readonly DraftDiscardRequest[]
}

/** What setting the ledger aside did: whether it moved, and whether the move is known to be on disk. */
export interface LedgerSetAside {
  readonly moved: boolean
  readonly confirmed: boolean
}

/** A save: a new draft when `id` is null, else a replacement of the version `expectedRevision`. */
export interface DraftSaveRequest {
  readonly id: string | null
  readonly expectedRevision: string | null
  readonly sessionId: string
  readonly applicationInstanceId: string | null
  readonly agentBindingRevision: string | null
  readonly state: StoredMark
  readonly text: string
  readonly attachments: readonly AttachmentHandle[]
}

/** What a save did: kept the draft, or kept this window's version as a copy beside another's. */
export interface DraftSaved {
  readonly outcome: 'stored' | 'copied'
  /** For a copy, the draft it sits beside. */
  readonly of: string | null
  /** The draft as stored: the one saved, or the copy. */
  readonly draft: StoredDraft
}

/** A retarget of the version `expectedRevision` of a draft. */
export interface DraftRetargetRequest {
  readonly id: string
  readonly expectedRevision: string
  readonly sessionId: string
  readonly applicationInstanceId: string | null
  readonly agentBindingRevision: string | null
}

/** A discard of the version `expectedRevision` of a draft. */
export interface DraftDiscardRequest {
  readonly id: string
  readonly expectedRevision: string
}

/** One answer a person gave that the host did not confirm it took. */
export interface KeptAnswer {
  /** Where the answer goes. */
  readonly target: ActionTarget
  readonly session_id: string
  readonly question_id: string
  /** The revision of the question the person was shown. */
  readonly question_revision: string
  readonly answer: QuestionAnswer
  /** When it was given, which names this copy of the answer among any kept for the question. */
  readonly drafted_at_ms: string
}

/** What the host said of one earlier send of a kept answer. */
export interface EarlierSend {
  readonly action_id: string
  readonly state: 'unknown' | 'refused' | 'no_record' | 'unreadable'
  readonly code: string | null
}

/** Where a kept answer stands against its question. */
export type Standing =
  /**
   * The question is pending at the revision the person answered, so the answer can be sent.
   * `earlier` is what the host said of the sends already made; an uncertain one is what a send
   * names.
   */
  | {
      readonly standing: 'offered'
      readonly earlier: readonly EarlierSend[]
      /** The uncertain send the next send names: the newest by the host's record of it, if any. */
      readonly quote: string | null
    }
  /** The host has an earlier send of the answer and has not finished with it. */
  | { readonly standing: 'waiting'; readonly action_id: string }
  /** The host took an earlier send of the answer while its reply was lost. */
  | { readonly standing: 'taken'; readonly action_id: string }
  /** The question ended, and the host could not be asked what became of an earlier send. */
  | { readonly standing: 'unsettled' }
  /** The session lists no such question, and nothing says the session ended. */
  | { readonly standing: 'unlisted' }
  /** The question ended while the answer was kept. */
  | { readonly standing: 'ended'; readonly state: Question['state'] }
  /** The question is pending at a revision the person was not shown. */
  | { readonly standing: 'moved'; readonly revision: string }
  /** The session ended, and the question with it. */
  | { readonly standing: 'gone' }

/** A kept answer, the question as the worker lists it now when it does, and where it stands. */
export type SettledAnswer = {
  readonly draft: KeptAnswer
  readonly question: Question | null
} & Standing

/** The answers kept on this device, and how many environments' answers could not be read. */
export interface KeptAnswerList {
  readonly answers: readonly KeptAnswer[]
  readonly unreadable: number
}

/** Names one kept answer, as the person was shown it. */
export interface KeptRef {
  readonly questionId: string
  readonly draftedAtMs: string
  /** The send whose outcome the host could not establish that the page showed, when it showed one. */
  readonly acknowledged?: string
}

/** The largest file the page may hand native code as bytes, as native code bounds it. */
export const MAX_HANDED_BYTES = 64 * 1024 * 1024

/**
 * The largest file the page may hand native code on Android, as native code bounds it there: a call
 * on Android carries its body as text in the web view's own string and the bridge's copies of it, so
 * the bound is half of the largest file an Android emulator carried whole, 96 MiB (a file of 128 MiB
 * ended the application), so that a phone with less memory keeps a margin (`MAX_HANDED_BYTES` in
 * `transfers.rs`).
 */
export const MAX_HANDED_BYTES_ANDROID = 48 * 1024 * 1024

/**
 * A file the platform gave the page: the name it came with, its size, and its content, as bytes or,
 * on Android, as base64 text. The framework's Android bridge cannot carry a raw body: it would send
 * the bytes as a JSON array of numbers, which native code does not take.
 */
export type HandedFile =
  | { readonly name: string; readonly bytes: Uint8Array }
  | { readonly name: string; readonly base64: string; readonly byteLen: number }

/** The size of a handed file in bytes, whichever form its content is in. */
export function handedLength(file: HandedFile): number {
  return 'bytes' in file ? file.bytes.length : file.byteLen
}

/**
 * One upload this device holds open on a host it is paired with, as `uploads_open` reads it. The
 * application owns the upload between calls, so a screen reads where it stands from here, and finds
 * the ones a restart left.
 */
export interface OpenUpload {
  /** What the upload is called to the commands: the key the page chose, or one made for it. */
  readonly key: string
  /**
   * `sending` while chunks go out or the host is asked, `paused` when the connection ended,
   * `waiting` for one kept from before that the host has not been asked about, `published` for one
   * sent in full and not yet bound to a draft, `cancelAsked` for one the person cancelled and the host
   * has not yet been told, and the last three for one that cannot go on.
   */
  readonly state:
    | 'sending'
    | 'paused'
    | 'waiting'
    | 'published'
    | 'cannotResume'
    | 'unrecoverable'
    | 'failed'
    | 'cancelAsked'
  /** The session the file is for, when it is for one. */
  readonly sessionId: string | null
  readonly fileName: string
  readonly byteLen: number
  /** The chunks the host has acknowledged. */
  readonly acknowledgedChunks: number
  /** The chunks the file has. Zero until the host has been asked. */
  readonly chunks: number
  /** What the driver is doing while it runs. */
  readonly stage: 'starting' | 'sending' | 'resuming' | 'publishing' | 'published' | null
  /** The handle, once the upload is published. */
  readonly handle: AttachmentHandle | null
  /** The approved words that say what is wrong, when something is. */
  readonly said: string | null
}

/** What a cancel did, from the host's own answer. */
export interface UploadCancelled {
  readonly key: string
  /**
   * `published` when the upload was already sent in full and the host keeps it, and `asked` when the
   * cancel is kept and not yet finished: nothing more of the file is sent, and the next contact with
   * the host finishes it.
   */
  readonly state: 'cancelled' | 'published' | 'forgotten' | 'asked'
  /** The bytes the host released, a decimal string, from its answer and nothing else. */
  readonly releasedByteLen: string | null
  readonly handle: AttachmentHandle | null
  /** For `asked`, the words that say why the cancel is not finished, when something went wrong. */
  readonly said: string | null
}

/** What binding a file to the draft a paired device keeps for a session answers. */
export interface PairedBound {
  readonly draftId: string
  readonly revision: string
}

/** The draft and files in display order when the person pressed the control. */
export interface ShownDraft {
  readonly draftId: string
  readonly revision: string | null
  readonly transferIds: readonly string[]
}

/** A paired draft operation belongs to the opening that displayed its files. */
export interface DraftPress {
  readonly opening: string
  readonly expected: ShownDraft
}

/** Only native code verifies which files this account may review. The result is for Clear alone. */
export interface DraftReview {
  readonly draftId: string
  readonly revision: string
  readonly attachments: readonly {
    readonly handle: Pick<AttachmentHandle, 'transfer_id' | 'original_file_name' | 'byte_len'>
  }[]
}

// Remove can name an unresolved draft. A prompt needs a known content revision.
export interface PromptDraft extends ShownDraft {
  readonly revision: string
}

type ComposerPrompt = AgentPromptParams & (
  | { readonly draft_id: null; readonly expected?: never; readonly localId?: never }
  | { readonly draft_id: string; readonly expected: PromptDraft; readonly localId: string }
)

/** What setting the text of that draft answers: the text the host holds, from its answer. */
export interface PairedText {
  readonly draftId: string
  readonly revision: string
  readonly text: string
}

/** A session's live agent instances, and every request its agents' broker is still arbitrating. */
export interface SessionAgents {
  readonly instances: AgentInstanceList
  readonly resources: readonly PendingResource[]
}

/** What an invitation would carry, in the host's own terms and words. */
export interface GrantNotices {
  /** The actions its role and choices compile to. The host authorises from these, never a role. */
  readonly actions: readonly ActionRight[]
  /** Every notice those actions carry, with the one sentence that states it. */
  readonly notices: readonly { readonly notice: AuthorityNotice; readonly sentence: string }[]
}

/** What an attempt to share, accept, take back or hand over does. */
export type AttemptKind = 'invite' | 'redeem' | 'revoke' | 'transfer'

/** Where an attempt stands. */
export type AttemptPhase = 'asking' | 'composed' | 'unfinished' | 'checking' | 'closed'

/** How an attempt ended. */
export type AttemptOutcome =
  | 'happened'
  | 'refused'
  | 'not_done'
  | 'not_accepted'
  | 'had_ended'
  | 'unknown'

/**
 * One attempt to share, accept, take back or hand over, as native code keeps it.
 *
 * The record exists from before the request is sent until the page removes it, and survives a
 * restart, so an action whose answer was lost is still one the person can ask the host about.
 */
export interface AttemptView {
  /** The action, which names the attempt. */
  readonly action_id: string
  readonly kind: AttemptKind
  readonly phase: AttemptPhase
  /** How it ended, once it has. */
  readonly outcome: AttemptOutcome | null
  /** One line that says what it was. */
  readonly label: string
  /** Whether the person hid it. Hiding releases nothing. */
  readonly hidden: boolean
  /**
   * Whether it closed with something still owed to the person that the host's result carries (the
   * screen the host kept with a live invitation, how far the workers have got with a revocation),
   * and the host can be asked for it until the record is removed.
   */
  readonly follow_up: boolean
  readonly session_id: string | null
  /** The device invited, or the one that receives control. */
  readonly device_id: string | null
  /** The grant it writes, revokes or accepts. */
  readonly grant_id: string | null
  /** The grant it takes away: the one a revocation names, the one a hand-over gives up. */
  readonly revoked_grant_id: string | null
  /** When it was composed, by this computer's clock. For display only. */
  readonly composed_at_ms: string
  /**
   * The earliest moment, by this computer's clock, at which a read of the host that finds nothing
   * can close it. Null once it is over, and once that moment has passed without an answer: the
   * attempt can then be asked about, and nothing says until when it might still happen.
   */
  readonly can_happen_until_ms: string | null
  /** How many times the host has been asked again. */
  readonly repeats: number
  /**
   * What the host said when it refused, or could not say what became of the request, in its words,
   * while that is known.
   */
  readonly refusal: string | null
  /**
   * The host's result, in the method's own shape, for an attempt that was carried on after the
   * command that sent it returned and ended with the result. Null after a restart.
   */
  readonly result: unknown
}

/** What a command that sends one of the four actions answers with. */
export interface Attempted<T = unknown> {
  readonly attempt: AttemptView
  /** The host's own result, when the host gave it. */
  readonly value: T | null
}

/** The attempts kept for the host this application is connected to. */
export interface Attempts {
  readonly attempts: readonly AttemptView[]
  /** Files the application keeps that this build does not read. They are never changed. */
  readonly unreadable: number
}

/** What the page is told once the person has answered the dialog for deleting a copy. */
export interface RetainedAsked {
  /** Whether the person said yes. */
  readonly confirmed: boolean
  /** Finishes the deletion once, when they did. */
  readonly token: string | null
  /** How long the token lasts, in milliseconds. */
  readonly lasts_ms: number
}

/** What the page is told once the deletion of a copy has been asked for. */
export interface RetainedFinished {
  /** True once the service confirmed it holds the copy no longer. */
  readonly deleted: boolean
  /** Where privacy mode stands, for a copy the host listed. */
  readonly report: PrivacyReport | null
}

/** What the sheet is told once the host has put a hand-over to the owner devices. */
export interface HandoverAsked {
  /** Names the hand-over in the commands that follow. */
  readonly reference: string
  readonly expires_at_ms: string
  /** The attempt that holds the hand-over's place. */
  readonly attempt: AttemptView
  readonly from_device_id: string
  readonly from_device_name: string
  readonly to_device_id: string
  readonly to_device_name: string
  readonly session_number: number | null
}

/** Where a hand-over stands: waiting for an owner device, answered, or gone. */
export interface HandoverState {
  readonly state: 'waiting' | 'answered' | 'gone'
  readonly expires_at_ms: string
  /** The names the host's description of the plan carries, once it has been read. */
  readonly plan: {
    readonly from_device_name: string
    readonly to_device_name: string
  } | null
}

/** What this device is offered and holds. */
export interface Held {
  readonly offers: readonly ShareOffer[]
  readonly shares: readonly HeldShare[]
}

/** One event the host pushed. */
export interface HostEvent {
  /** The stream it belongs to. */
  readonly stream_id: string
  /** Its sequence within that stream. */
  readonly sequence: string
  /** The event body. */
  readonly body: unknown
}

/** A file the person dropped, pasted or picked. */
export interface DroppedFile {
  readonly name: string
  readonly media_type: string
  readonly byte_len: number
  /** The bytes, where the platform gave them to the page rather than to the backend. */
  readonly bytes?: Uint8Array
  /** The path, where the platform gave the backend a path instead. */
  readonly path?: string
}

/**
 * The commands the interface may call.
 *
 * One method per command, named for what the person is doing rather than for the wire. Nothing
 * here takes a method name: a screen cannot reach an operation this list does not carry.
 *
 * A command about one session takes, last, the opening of the screen making it. On a host this
 * device is paired with, the host serves a session only on the connection opened for it, so the
 * command goes over the link of that opening; a command that names none goes over a link kept for
 * calls made outside any screen. On the host on this computer the opening is not used.
 */
export interface HostPort {
  /** Whether a host connection is live, and why not when it is not. */
  connectionState(): Promise<ConnectionState>
  /**
   * What the connection's state went through above `after`, in order, or its whole current state
   * when the page is further behind than native code keeps.
   */
  connectionSince(after: number): Promise<ConnectionSince>
  /**
   * Follows the connection's state: `show` is given the latest state once the port has one and then
   * every revision after it, each once and in order, and `failed` is given the failure when the port
   * can read no state and has heard none. The returned function stops following, and no call is made
   * after it. A view that follows its state uses this and reads nothing itself.
   */
  watchConnection(
    show: (state: ConnectionState, resynced: boolean) => void,
    failed: (failure: unknown) => void
  ): () => void
  /**
   * Calls `listener` when what a view's reads depend on changes: the host, whether it is connected,
   * its environment, the rights, whether it is paired, whether its grant answers to an organisation,
   * a replacement or a new connection. It is not called for the host's contact, for the reason, for
   * the mark of a slow try, for the other hosts or for the inbox's epoch, and never for the state the
   * registration finds.
   * Resolves once the port has a state, from a read or from the first change it hears, with the
   * function that stops the listener: a read made after that cannot miss a change. A failed read of
   * the first state does not reject it.
   */
  onConnection(listener: (state: ConnectionState) => void): Promise<() => void>
  /** The latest state the port has taken in, or null before it has one. */
  connectionLatest(): ConnectionState | null

  /**
   * Opens a session for a screen and says what the host decided it may do. A refusal is the host's
   * own, as a failure. The commands the screen makes about the session carry `opening`; a command
   * of an opening that was replaced or left is refused with `STALE_SESSION` and reaches nothing.
   */
  openSession(request: OpenRequest): Promise<SessionStanding>
  /**
   * Leaves an opening: its commands are refused from now on, and what is in flight on its link
   * answers before the link closes. A token that is not the session's current opening is ignored.
   */
  leaveSession(sessionId: string, opening: string): Promise<void>
  /**
   * Calls `listener` with each change of an opened session's standing. Resolves once the listener
   * is registered, with the function that stops it.
   */
  onStanding(listener: (event: StandingEvent) => void): Promise<() => void>
  /** New local generation after a phone pause. It can only cancel a pending shortcut. */
  onShortcutPause(listener: (foreground: number) => void): Promise<() => void>

  hostInfo(): Promise<HostInfoResult>
  environmentList(): Promise<EnvironmentListResult>

  /**
   * What may actually be done on one environment's desktop.
   *
   * One document per environment: the desktop itself, one record per capability with the state,
   * what produced it, what it was established about and what makes it stale, what a logout does to
   * each execution profile, and the host's sleep setting. First-start setup is built on this, and
   * it is a read: asking for it grants nothing and changes nothing.
   */
  environmentCapabilities(params: unknown): Promise<EnvironmentCapabilitiesResult>

  /** The identity an operating system would record a permission against. */
  setupIdentity(): Promise<SetupIdentity>

  /**
   * Opens one of the platform's settings panes by name.
   *
   * The interface names a pane the application already knows. It never names an address, and this
   * opens a settings pane rather than pressing anything inside it: a grant that needs System
   * Settings cannot be enabled programmatically and this does not pretend to.
   */
  openSettingsPane(pane: string): Promise<SettingsPane>

  sessionList(params: unknown): Promise<SessionListResult>
  sessionRead(params: unknown): Promise<SessionReadResult>
  /**
   * Creates a session in the environment the parameters name. A managed shell the host cannot
   * qualify is refused with `SHELL_INTEGRATION_UNSUPPORTED`; the host never starts a stock shell in
   * its place.
   */
  sessionCreate(
    params: SessionCreateParams,
    subject: SessionSubject
  ): Promise<Settled<SessionCreateResult>>
  sessionClose(
    params: SessionCloseParams,
    subject: SessionSubject,
    opening?: string
  ): Promise<Settled<SessionCloseResult>>
  /**
   * What one session is called and what it is doing: the title and where it came from, the
   * generated activity line when there is one, and how current it is.
   *
   * The parameters name a session and nothing else. A description cannot be asked for, chosen a
   * model for or produced from here; this reads what the host has, filtered for this device.
   */
  sessionDescribe(params: SessionDescribeParams): Promise<SessionDescribeResult>
  /**
   * What session descriptions offer on this host: the exact size and the sources before anything
   * is fetched, how a fetch is going, the two settings, and why nothing is offered when nothing
   * is. A read: asking grants nothing and changes nothing.
   */
  descriptionSetup(): Promise<DescriptionSetup>
  /**
   * Turns descriptions on or off, or whether they may run on battery. A null leaves a setting as
   * it is. Both apply at once on the host, which answers with its setup as it now stands.
   */
  descriptionConfigure(params: DescriptionConfigureParams): Promise<Settled<DescriptionSetup>>
  /**
   * Starts the fetch of the selected profile's files, or stops one that is running. The page names
   * the action and nothing else: what is fetched and from where are the host's own.
   */
  descriptionDownload(params: DescriptionDownloadParams): Promise<Settled<DescriptionSetup>>
  /**
   * Starts the disclosed checks in a session's worker, and answers where they stand: running, or
   * why nothing was started. The page names the environment and nothing else; the file the read
   * check reads is not the page's to name. It is the one `chooseAuthorisedFile` returned, which
   * this run uses up. A run takes about two minutes, so the answer to this is not its result:
   * `environmentCapabilities` carries that.
   */
  environmentCapabilitiesCheck(
    params: EnvironmentCapabilitiesParams
  ): Promise<Settled<CapabilityChecks>>
  /**
   * Asks the person, in the platform's own file dialog, which file the read check should read, and
   * answers with the file's name, or null when the dialog was closed with no choice, which leaves
   * an earlier choice as it was. The path stays in native code: the page is never given it and
   * never names one.
   */
  chooseAuthorisedFile(): Promise<ChosenFile | null>
  /**
   * Which file the application holds for the next run of the read check: the name of the one the
   * person chose that no run has taken, or none, and whether the dialog that may replace it is
   * open. Native code is the one place that knows, so the page asks it when it opens and each time
   * it is told that the file held changed (`onAuthorisedFileChanged`), and says what it answers.
   * Asking changes nothing.
   */
  heldAuthorisedFile(): Promise<HeldFile>
  /**
   * Tells `listener` each time what the application holds for the read check changes: the file
   * dialog opens or closes, or a run takes the file. The listener asks `heldAuthorisedFile` again.
   * Resolves, with the function that stops it, once the listener is registered.
   */
  onAuthorisedFileChanged(listener: () => void): Promise<() => void>

  /**
   * What the session's worker says of a launch at its root editor now, read on the link every
   * agent read uses. That link never holds the session's input, so it never reads it as held
   * here: the buttons that start something are drawn from the read of a terminal view's own link.
   * A host that does not serve the read is answered as `not_served`.
   */
  launchSurface(params: ShellLaunchSurfaceParams, opening?: string): Promise<LaunchSurfaceReading>
  /**
   * The launch commands saved on the host and the revision of the list, read on the connection for
   * the host alone. A host of a release that does not serve the list is answered as `not_served`,
   * and a connection without `host.manage` as `refused`.
   */
  launchCommands(): Promise<LaunchCommandsReading>
  /**
   * Saves a launch command, or replaces the one with the same label, against the revision of the
   * list the person saw. Answered with the host's own result: `applied` is false where the list
   * had moved on, and the result then holds the list as it stands. Refused on a host this device
   * is paired with, which takes no change to its list from here.
   */
  launchCommandSave(
    params: ShellLaunchCommandsSaveParams
  ): Promise<Settled<ShellLaunchCommandsSaveResult>>
  /** Removes the launch command with a label, as a save is made: against the list the person saw. */
  launchCommandRemove(
    params: ShellLaunchCommandsRemoveParams
  ): Promise<Settled<ShellLaunchCommandsRemoveResult>>

  /**
   * A session's live agent instances, and every request its agents' broker is still arbitrating.
   *
   * Read on the session's own worker, as every page of one snapshot: the page is given the
   * instances and the requests, never parts of two states.
   */
  sessionAgents(sessionId: string, opening?: string): Promise<SessionAgents>
  /**
   * Whether the host serves a conversation in a session. The answer holds a state and no text: a
   * session is `served` once a qualified package routes an agent's own words for one of its
   * instances, and `absent` for a shell, an agent in a terminal alone and the time before an agent
   * starts. A refusal, including a worker of an earlier release that does not serve the method, is
   * no answer and is never read as `absent`.
   */
  sessionConversation(sessionId: string, opening?: string): Promise<AgentConversationResult>
  /** What one agent instance can do now, with the evidence behind each capability. */
  agentCapabilities(
    params: AgentCapabilitiesParams,
    opening?: string
  ): Promise<AgentCapabilitiesResult>
  /**
   * One part of an agent instance's semantic history, from the node the parameters name, filtered
   * as this device's authority requires.
   */
  agentSnapshot(params: AgentSnapshotParams, opening?: string): Promise<AgentSnapshotResult>
  /**
   * What an agent instance says of its own terminal commands: the commands that a person types at the
   * agent's input line, listed for a build that the agent's package is qualified for. The answer is the
   * host's document, which the page reads with `readTerminalCommands` and takes nothing from where it is
   * outside the shape. It is the same right and the same link as the capabilities read.
   */
  agentTerminalCommands(params: AgentCapabilitiesParams, opening?: string): Promise<unknown>
  /**
   * What an installed decoder read of one approval request and the decisions it offered, with the
   * request's original bytes.
   */
  approvalInspect(
    params: AgentApprovalInspectParams,
    opening?: string
  ): Promise<AgentApprovalInspectResult>
  /**
   * The agent mutations. Each names the session, the instance and the binding revision it was
   * prepared against in its own parameters, and nothing else: native code builds the envelope from
   * exactly those, so the two cannot disagree.
   */
  /**
   * Sends a prompt. `supersedes` makes it the explicit later request that follows an outcome nobody
   * could establish: it names that earlier action and the revision of its record the person was
   * shown, and the host admits it only when both are true of what it holds. It is for a prompt and
   * for nothing else the page sends.
   */
  composerSubmit(
    params: ComposerPrompt,
    opening?: string,
    supersedes?: Supersession,
    mark?: string
  ): Promise<Settled<AgentMutationResult>>
  composerQueue(
    params: ComposerPrompt,
    opening?: string,
    mark?: string
  ): Promise<Settled<AgentMutationResult>>
  composerSteer(params: AgentSteerParams, opening?: string): Promise<Settled<AgentMutationResult>>
  composerInterrupt(
    params: AgentCancelParams,
    opening?: string
  ): Promise<Settled<AgentMutationResult>>
  approvalRespond(
    params: AgentApprovalRespondParams,
    opening?: string
  ): Promise<Settled<AgentApprovalRespondResult>>
  /**
   * Invokes one action a package registered for the session's agent, on the session's own worker.
   *
   * The parameters are the method's own: the package, the action, the instance and the binding
   * revision the person saw, and the action's arguments as the encoded object the host hashes into
   * the action's token. The host checks the action's rights against this device's grant.
   */
  pluginActionInvoke(
    params: PluginActionInvokeParams,
    opening?: string
  ): Promise<Settled<PluginActionInvokeResult>>

  /**
   * The drafts this device keeps, and how many files in its store could not be read.
   *
   * Native code keeps them in a store of its own that outlives the application. A store that
   * cannot be opened refuses, and the page keeps its drafts in the window and says so.
   */
  deviceDrafts(): Promise<StoredDrafts>
  /** Keeps a draft: makes it, or replaces the version the request names. */
  deviceDraftSave(request: DraftSaveRequest): Promise<DraftSaved>
  /** Points a draft at a session and conversation a person chose, which clears its mark. */
  deviceDraftRetarget(request: DraftRetargetRequest): Promise<StoredDraft>
  /** Throws away a draft, if it is still the version the request names. */
  deviceDraftDiscard(request: DraftDiscardRequest): Promise<{ readonly removed: boolean }>
  /**
   * Records a removal that could not be made, so that the next start makes it: a prompt the host
   * took does not return as a draft because the store refused once.
   */
  deviceDraftMarkRemoval(request: DraftDiscardRequest): Promise<void>

  /**
   * The messages sent over a channel that confirms nothing, and the records of sends under way, as
   * this device keeps them. A read without `withText` leaves the text out. The store refuses
   * `STORAGE_UNAVAILABLE` when its folder cannot be read as one and when the folder, or the data
   * directory that holds the list of removals, cannot be made durable. A file that cannot be read
   * now refuses nothing: it is counted apart, and the drafts' own read says so (`sources`).
   */
  deviceChannelMessages(request: { readonly withText: boolean }): Promise<ChannelMessageList>
  /** Keeps a message whole, durably, before the draft that held it is removed. */
  deviceChannelMessageKeep(request: ChannelMessageKeep): Promise<{ readonly resumed: boolean }>
  /** Removes the messages named by their identities, and no others. Nothing else removes one. */
  deviceChannelMessageRemove(request: ChannelMessageRemoval): Promise<{ readonly removed: number }>
  /** Records a send before it is made, so that a restart still holds the next message to its session. */
  deviceChannelHoldCreate(request: ChannelHoldCreate): Promise<void>
  /** Gives a record of a send the action the host named. */
  deviceChannelHoldUpdate(request: { readonly holdId: string; readonly actionId: string }): Promise<void>
  /** Removes a record of a send. A record that is not there is already removed. */
  deviceChannelHoldClear(request: { readonly holdId: string }): Promise<void>
  /** Sets a damaged list of removals aside, as a file of its own, and starts a rebuilt one. */
  deviceDraftsLedgerSetAside(): Promise<LedgerSetAside>

  /**
   * Every command below that acts for an account (a draft, an upload, a prompt that names a draft)
   * takes, last, the mark of the account the page acted under, which native code compares with the
   * account signed in at the command's entry on a host that answers to an organisation. The page
   * passes it through {@link stampedPort}; a case that drives the port itself may leave it out.
   */
  draftCreate(params: unknown, subject: SessionSubject, mark?: string): Promise<Settled>
  /**
   * Sends one dropped file to the host and answers with the verified handle.
   *
   * The page never holds the bytes. The platform gave the backend a path when the person dropped
   * the file on the window; this names that path back, and the backend refuses any other.
   */
  attachmentUpload(path: string, subject: SessionSubject, mark?: string): Promise<AttachmentHandle>
  /**
   * Sends one file the platform gave the page rather than a path, pasted onto the window or
   * picked on a phone, and answers with the verified handle.
   *
   * The page hands the bytes to native code, which sends them through the same upload a dropped
   * file takes. A file larger than {@link MAX_HANDED_BYTES} is refused there.
   */
  attachmentUploadBytes(
    file: HandedFile,
    subject: SessionSubject,
    transferKey?: string,
    mark?: string
  ): Promise<AttachmentHandle>
  draftAddAttachment(params: unknown, subject: SessionSubject, mark?: string): Promise<Settled>
  /**
   * The uploads this device holds open on the host it is paired with, read from the application:
   * the ones sending, the ones paused for want of a connection, the published ones not yet bound to
   * a draft, and the ones a restart found. Progress is read by asking again.
   */
  uploadsOpen(mark?: string): Promise<readonly OpenUpload[]>
  /**
   * Cancels an open upload by its key, and answers from the host's own answer. An upload the host
   * has published is never cancelled: the answer says it is kept, with its handle.
   */
  uploadCancel(transferKey: string, mark?: string): Promise<UploadCancelled>
  /** Ends the draft this device keeps for the session on a paired host, because its files were dropped. */
  draftEnd(subject: SessionSubject, sessionId: string, press: DraftPress, mark?: string): Promise<void>
  /**
   * Removes this phone's own copy of the draft as it was shown, an unconfirmed one included. It asks
   * the host for nothing and waits for no answer: the host keeps its draft. The press names the action
   * of the marker it saw on the draft, or null when it saw none: a draft whose marker is another stays.
   */
  draftRemoveLocal(sessionId: string, expected: ShownDraft, marker: string | null, mark?: string): Promise<void>
  /** A null reply confirms completion of a previously submitted Clear. */
  draftRead(subject: SessionSubject, sessionId: string, press: DraftPress, mark?: string): Promise<DraftReview | null>
  /**
   * Sets the text of the draft this device keeps for the session on a paired host, which the prompt
   * that names the draft then sends.
   */
  draftSetText(
    subject: SessionSubject,
    sessionId: string,
    edit: { readonly text: string; readonly expected: PromptDraft },
    mark?: string
  ): Promise<PairedText>

  /**
   * One page of a session's retained output, from the cursor and within the byte bound the
   * parameters name. A live session's is read on its own worker, and an ended one's from the host's
   * archive. Over a host the application is paired with, a screen reads it under its opening, which
   * names the session's own link and the grant the output is narrowed to.
   */
  historyPage(params: HistoryPageParams, opening?: string): Promise<HistoryPageResult>
  /**
   * One page of a session's pictures, newest first, as the host lists them: the files that prompts
   * of the session carried, each with the thumbnail the host made. Over a host the application is
   * paired with, a screen reads it under its opening, which names the grant the list is read under.
   * A host of a release that does not list them answers `not_served`.
   */
  sessionImages(params: SessionImagesParams, opening?: string): Promise<SessionImagesReading>
  /**
   * The receipt an action stands at now.
   *
   * A request whose answer never came, or came as only its identity, is not asked again: what the
   * host recorded of it is read, under the same authority, and no request is dispatched twice.
   * Over a host the application is paired with, a screen reads it under its opening, which names
   * the session's own link.
   */
  actionRead(params: ActionReadParams, opening?: string, purpose?: 'pairedDraft'): Promise<ActionReadResult>
  /**
   * Lets the session's connection stop counting an action whose outcome the host's own word ended
   * for good. Nothing is sent to the worker, whose receipt stays as it was; past the connection's
   * bound of unresolved actions it refuses every new mutation, so a transport that confirms
   * nothing releases what it can never settle. The opening is the one the action's call used.
   */
  settleAction(params: ActionSettleParams, opening?: string): Promise<void>
  /**
   * One page of the host's inbox, under the key of the owner that read it. It fails with
   * `READ_SUPERSEDED` when the choice, the connection or the host's record changed while the host
   * was asked, and then carries no data.
   */
  attentionRead(params: AttentionReadParams): Promise<Keyed<AttentionReadResult>>
  /**
   * The numbers of the host's sessions, under the key of the owner that read them. It takes no
   * parameters and writes of contact only what `session_list` does: that an answer arrived and could
   * not be read, and that one was read. It fails with `READ_SUPERSEDED` as `attentionRead` does.
   */
  sessionNumbers(): Promise<Keyed<SessionListResult>>
  /** Records that items were seen, each at the revision shown. An environment's, not a session's. */
  attentionAcknowledge(params: AttentionAcknowledgeParams): Promise<Settled<AttentionAcknowledgeResult>>
  /** Which completed turns and change sets wait for review, at which versions. */
  reviewRead(params: ReviewReadParams): Promise<ReviewReadResult>
  /** Records that one exact version was reviewed. It approves nothing and changes no file. */
  reviewAcknowledge(params: ReviewAcknowledgeParams): Promise<Settled<ReviewAcknowledgeResult>>
  /**
   * A session's questions, read on the session's own worker. What is read is what a later answer
   * is checked against: an answer names a question and the revision the person was shown.
   */
  questionRead(params: QuestionReadParams, opening?: string): Promise<QuestionReadResult>
  /**
   * Answers a question, or keeps the answer on this device when the worker cannot be reached. A
   * kept answer has not been sent, and nothing sends it but {@link HostPort.questionSendKept}.
   *
   * When an earlier send of an answer to the question ended with an outcome the host could not
   * establish, nothing is sent until the page names that send in `acknowledged`, which it does
   * once it has shown the person the outcome ({@link AnswerOutcome} `held`).
   */
  questionAnswer(
    params: QuestionAnswerParams,
    opening?: string,
    acknowledged?: string
  ): Promise<AnswerOutcome>
  /** Every answer kept on this device, oldest first, whatever host it was given to. */
  questionKept(): Promise<KeptAnswerList>
  /**
   * Where each answer kept for one session stands against the questions the session lists now.
   * Reads and says; it sends and removes nothing.
   */
  questionSettle(sessionId: string, opening?: string): Promise<readonly SettledAnswer[]>
  /** Sends one kept answer, for a person who chose to, after the question is read again. */
  questionSendKept(which: KeptRef, opening?: string): Promise<AnswerOutcome>
  /**
   * Dismisses one kept answer, if it is still the one the person was shown. Answers whether it was
   * removed.
   */
  questionDismissKept(which: KeptRef): Promise<boolean>
  /**
   * The facts of one quiet item that asks this phone to open a web address, or the reason this
   * phone does not offer it. The page draws the facts and never holds the address: the question
   * that `questionRead` returns for an item carries none.
   */
  linkItemView(params: LinkItemParams, opening?: string): Promise<LinkItemView>
  /**
   * Opens the address of one item on this phone, once. It takes the line the page drew
   * (`LinkFacts.drawn`), reads the item again on the computer, and opens the address native code
   * kept only where the computer says the item is still pending and the line is the one native code
   * draws. After a good hand-off it ends the item on the computer.
   */
  linkItemOpen(params: LinkItemOpenParams, opening?: string): Promise<LinkItemOpened>
  /** Ends one item on the computer. It refuses every question that is not an item. */
  linkItemDismiss(params: LinkItemParams, opening?: string): Promise<LinkItemDismissed>
  /** The devices paired with this host, which is who an invitation can go to. */
  deviceList(params: DeviceListParams): Promise<DeviceListResult>
  /**
   * What an invitation with this role and these choices would carry: the actions they compile to,
   * and every notice those actions carry in the one sentence that states it. It reaches nothing.
   */
  grantNotices(selection: RoleSelection): Promise<GrantNotices>
  /**
   * The lines on a session's screen, as an invitation that includes the live view would carry
   * them. It reaches the session's own worker, on the machine that runs it.
   */
  sessionScreenPreview(params: {
    readonly session_id: string
    readonly selection: RoleSelection
  }): Promise<SessionScreenPreviewResult>
  /**
   * Issues an invitation. The request is kept before it is sent, so an answer the host gave and
   * the connection lost is something to ask the host about, never something to send again.
   */
  grantCreate(
    params: GrantCreateParams,
    subject: SessionSubject
  ): Promise<Attempted<GrantCreateResult>>
  grantList(params: GrantListParams): Promise<GrantListResult>
  /** Takes a share back, or withdraws an invitation nobody has accepted. */
  grantRevoke(params: GrantRevokeParams): Promise<Attempted<RevocationResult>>
  /** Accepts an invitation that names this device. */
  grantRedeem(params: GrantRedeemParams): Promise<Attempted<GrantRedeemResult>>
  /** What this device is offered and holds, every page of both lists. */
  grantHeld(): Promise<Held>
  /**
   * Asks the owner devices to confirm handing a session's control to another device. Nothing that
   * changes who holds the session is sent.
   */
  transferAsk(params: GrantTransferParams, subject: SessionSubject): Promise<HandoverAsked>
  /** Whether an owner device has answered the confirmation a hand-over waits for. */
  transferAnswered(reference: string): Promise<HandoverState>
  /** Sends the hand-over an owner device confirmed, once. */
  transferFinish(reference: string): Promise<Attempted<GrantTransferResult>>
  /** Stops waiting for an owner device's confirmation. */
  transferCancel(reference: string): Promise<void>
  /** The attempts kept for the host this application is connected to. */
  attemptsList(): Promise<Attempts>
  /**
   * Asks the host what became of an attempt, once, with the exact request that was sent. It is the
   * person's choice and is never made by the application itself.
   */
  attemptAsk(actionId: string): Promise<Attempted>
  /**
   * Takes an attempt out of view, or shows it again. Hiding releases nothing, a hand-over still
   * being confirmed is cancelled and not hidden, and an attempt that is over is removed.
   */
  attemptSetHidden(actionId: string, hidden: boolean): Promise<AttemptView>
  /**
   * Deletes the record of an attempt that is over, or cancels a hand-over that was never sent.
   * Refuses an attempt that can still happen.
   */
  attemptRemove(actionId: string): Promise<void>

  pluginList(params: PluginListParams): Promise<PluginListResult>
  catalogueList(params: CatalogueListParams): Promise<CatalogueListResult>

  changesetRead(params: ChangesetReadParams): Promise<ChangesetReadResult>

  /**
   * Where privacy mode stands, and what has already left the host: the archives and notifications
   * it sent and the devices that may hold a copy. They are listed and not erased.
   */
  privacyStatus(): Promise<PrivacyReport>

  /**
   * The copies the sync service kept of writes it refused this computer, listed as privacy mode
   * lists what the host sent. They are read from this computer's own records, so they are listed
   * whether or not a host is connected.
   */
  retainedSyncCopies(): Promise<readonly PrivacyExported[]>

  /**
   * The settings saved with this computer's recovery bundle, listed as a copy that left this
   * device, or null when the bundle holds none. It reads the service. Removing them is
   * `retainedDeleteAsk` and `retainedDeleteFinish`, under the reference listed here.
   */
  retainedSavedSettings(): Promise<PrivacyExported | null>

  /**
   * Asks the person, in a dialog native code raises, whether to delete the copy listed under
   * `reference`. The page cannot answer it. A yes returns the token that finishes the deletion
   * once; a no returns none. Refuses a reference no one deletable copy is listed under, and a
   * copy the host lists when this application is not connected to the host on this computer.
   */
  retainedDeleteAsk(reference: string): Promise<RetainedAsked>
  /**
   * Asks for the deletion of the copy the person said yes to, with the token that yes returned. The
   * token works once, and not after a cancel or once it has run out.
   */
  retainedDeleteFinish(token: string): Promise<RetainedFinished>
  /** Drops a confirmation that was not used. */
  retainedDeleteCancel(token: string): Promise<void>

  /**
   * Opens a raw terminal view of one session, `grid` in size. Native code attaches it to the
   * session and holds its screen; every state it is in reaches `listener`, and nothing else does.
   * Resolves with the view as soon as native code holds it, before the host has answered anything.
   * A session identifier native code cannot parse, a size outside a terminal's bounds, or an
   * `anchor` that is not one native code minted is refused with `INVALID_ARGUMENT`, and nothing
   * opens. With an `anchor` the view asks the host for that place before it shows anything.
   */
  openTerminalView(
    sessionId: string,
    grid: TerminalGrid,
    listener: (state: TerminalViewState) => void,
    opening: string | undefined,
    anchor: TerminalAnchor | null
  ): Promise<TerminalView>

  /**
   * What a voice session started now would be, before one exists.
   *
   * Section 15 ¶12 wants the provider and the selected context scope shown before voice starts.
   * This is the read that can answer it: it creates no provider session, reserves nothing and
   * sends no context, so a person can be told what a call would be and then decline it.
   */
  voicePrepare(params: unknown): Promise<VoicePrepareResult>

  /**
   * What allowing voice permits by default, from the protocol's own table, so the question the
   * person is asked is worded as the host states it.
   */
  voiceScope(): Promise<VoiceScope>

  /**
   * Allows voice on this device for some of the host's sessions. Native code names the device; the
   * answer states every action the grant permits and every one the device's own grant could not
   * carry.
   */
  voiceAllow(request: VoiceAllowRequest, subject: SessionSubject): Promise<Settled<VoiceAllowed>>

  /**
   * Starts a call.
   *
   * The offer is the native layer's, which is why the page passes a request rather than protocol
   * parameters: an offer written by anything that could run in this page would name a transport
   * this page does not have.
   */
  voiceStart(request: VoiceStartRequest, subject: SessionSubject): Promise<Settled<VoiceStartResult>>

  /**
   * Ends the call and revokes its grant.
   *
   * The local call closes first and the host is told after, so hanging up works when nothing can
   * be reached (KR-REQ-15.17). The answer says both halves separately rather than reporting a
   * revocation that may not have happened.
   */
  voiceStop(voiceSessionId: string | null, subject: SessionSubject): Promise<VoiceClosure>

  /** Reads the context the host selected for this call, to be sent on as a bounded request. */
  voiceContext(params: unknown): Promise<VoiceContextResult>

  /** Silences the microphone or the speaker on this device. Reaches no service and cancels nothing. */
  voiceSetMuted(what: VoiceMute, muted: boolean): Promise<VoiceCallState>

  /** What the native call is doing right now. */
  voiceCallState(): Promise<VoiceCallState>
  /**
   * Hides the notice of an earlier start this device keeps. Local: it reaches no host, stops no
   * call and says nothing about one. The device keeps the start, so a later refusal can name it.
   */
  voiceDismissStart(actionId: string): Promise<void>

  /**
   * Takes a host this computer is paired with, named by its pairing-screen reference, as the one
   * this application's commands go to. Resolves once the first attempt to reach it has ended, with
   * where the connection stands.
   */
  hostsUse(reference: string): Promise<ConnectionState>

  /**
   * Forgets a host this computer is paired with, named by its pairing-screen reference: it is no
   * longer listed, used or tried. A local action that reaches no host, so it works for one that has
   * revoked this computer. Resolves with where the connection stands: unchanged unless the host
   * was the one in use, and then there is none until another is chosen.
   */
  hostsForget(reference: string): Promise<ConnectionState>
  /**
   * The inbox of each paired host that is not the one in use, each read over a connection of its
   * own, all at once: the inbox is one across hosts. A host that cannot be reached holds up no
   * other. How contact with each stands, out of contact since when or refused with the host's words,
   * is told in the connection's state as each visit ends, not in this answer.
   */
  inboxHosts(): Promise<InboxHosts>

  /** Where each paired host's notifications stand. */
  pushView(): Promise<PushView>
  /**
   * Turns notifications on for the host `reference` names, and starts the steps that make this
   * phone a place the host can send them to: native code asks the system, asks the notification
   * service, answers its challenge and hands the host what it needs. Resolves with where they
   * stand at once; later changes arrive through {@link HostPort.onPush}.
   *
   * A host whose last registration has an outcome nobody knows ({@link PushHostView.unknown}) is
   * registered again only on the person's request, which names that registration by its action
   * (`afterUnknown`): native code reads what the host recorded of it first, and sends nothing for a
   * request that names another or none.
   */
  pushEnable(reference: string, afterUnknown?: string): Promise<PushView>
  /**
   * Chooses whether the notifications of the host `reference` name show what needs the person
   * (`on`) or only that something does. Resolves with where they stand at once: the choice is
   * recorded and the host is told; a host that cannot be told shows the words, and the choice
   * stays recorded.
   */
  pushPreviews(reference: string, on: boolean): Promise<PushView>
  /** Looks again at where notifications stand, and mends what changed since the last look. */
  pushRefresh(): Promise<PushView>
  /**
   * The screen a tap on a notification opened the application on, once: `attention`, or null when
   * the application was not opened by a tap since it last asked.
   */
  notificationRoute(): Promise<string | null>
  /**
   * Tells `listener` each time where notifications stand changes. Resolves, with the function that
   * stops it, once the listener is registered: nothing published before then reaches it.
   */
  onPush(listener: (view: PushView) => void): Promise<() => void>

  /** Everything the pairing screen shows. */
  pairingView(): Promise<PairingView>
  /** Changes the service codes go through, before an attempt starts. */
  pairingSetOrigin(origin: string): Promise<PairingOrigin>
  /** Starts pairing with a code the person typed. Native code parses it and never hands it back. */
  pairingStartCode(code: string): Promise<void>
  /** Reads an invitation from the pasteboard in native code, and holds it. */
  pairingPaste(): Promise<IntakeView>
  /**
   * Shows the phone's scanner and reads an invitation from the code it sees, in native code, and
   * holds it. Resolves when the scanner closes.
   */
  pairingScan(): Promise<IntakeView>
  /**
   * Shows the system's picker and reads an invitation from the code in the picture the person
   * chose, in native code, and holds it. Resolves when the picker closes.
   */
  pairingScanPhoto(): Promise<IntakeView>
  /**
   * Keeps a phone's screen on while the value to compare with the host's shows, and lets it sleep
   * again when the value goes. A computer has nothing to keep on.
   */
  pairingKeepAwake(on: boolean): Promise<void>
  /**
   * What the system says of this application's use of the camera. A phone that cannot say answers
   * `prompt`, which lets the system ask; a computer has no permission to ask for and answers
   * `granted`.
   */
  cameraAccess(): Promise<CameraAccess>
  /** Opens this application's page in the system's settings, where the camera is allowed. */
  openAppSettings(): Promise<void>
  /**
   * Tells `listener` each time the platform's Back reaches the page: each press of the Back key and
   * each Back gesture of a phone that has them. Returns the function that stops it. A device with no
   * Back never calls it.
   */
  onPlatformBack(listener: () => void): () => void
  /**
   * Moves the application to the background and leaves it running, as the platform's Back does at the
   * first screen. A computer has no such move and does nothing.
   */
  leaveApp(): Promise<void>
  /** Starts pairing with the invitation read from the pasteboard. */
  pairingStartRead(): Promise<void>
  /** Ends the attempt on this computer, or drops a pasted invitation. */
  pairingStop(): Promise<void>
  /**
   * Tells `listener` each time the pairing screen's state changes: its view, or, while this
   * device's pairing records are not open, the words that stand in its place. Resolves, with the
   * function that stops it, once the listener is registered: nothing published before then
   * reaches it.
   */
  onPairing(listener: (view: PairingView | PairingUnavailable) => void): Promise<() => void>

  setupList(sessionId: string, opening: string): Promise<SetupList>
  setupAsk(reference: string): Promise<OwnerView>
  setupFinish(reference: string): Promise<SetupFinish>
  setupCancel(visit: string): Promise<void>

  /** The confirmations this computer's hosts ask for. */
  ownerConfirmations(): Promise<OwnerView>
  /**
   * Reviews one confirmation: native code checks it, the platform's own ceremony asks the person,
   * and only a confirmed ceremony signs it. The page names the reference and nothing else.
   */
  ownerConfirmationReview(reference: string): Promise<ReviewOutcome>
  /**
   * The devices of every host this computer can revoke on, each with where a revocation of it
   * stands. Every host and every feed is asked.
   */
  revocationView(): Promise<RevocationView>
  /**
   * Revokes the device `device` names on the host `host` names, once the person confirms with the
   * platform's own ceremony, and answers with the view as it then stands. The page names references
   * native code gave it and nothing else; a host other than the one on this computer is reached
   * through its feed, so the answer says the request was sent and not that it was carried out.
   */
  revocationRevoke(host: string, device: string): Promise<RevocationView>
  /**
   * Tells `listener` each time the confirmations change. Resolves, with the function that stops
   * it, once the listener is registered: nothing published before then reaches it.
   */
  onConfirmations(listener: (view: OwnerView) => void): Promise<() => void>

  openExternal(url: string): Promise<ApprovedLink>
  importRemoteImage(url: string): Promise<ImportedImage>
  exportSemanticJson(request: {
    path: string
    sessionId: string
    exportedAtMs: number
    dimensions: ExportDimensions
    nodes: readonly ArchivedNode[]
    omissions: readonly Omission[]
  }): Promise<Written>
  exportAsciicast(request: {
    path: string
    title: string
    startedAtUnixSeconds: number
    dimensions: ExportDimensions
    frames: readonly RecordedFrame[]
    omissions: readonly Omission[]
  }): Promise<Written>

  /** Asks the platform where to write an export. `null` means the person cancelled. */
  chooseExportPath(suggestedName: string): Promise<string | null>

  /** Where this device stands with an account. */
  accountStatus(): Promise<AccountView>

  /**
   * Signs this device in, and settles when the attempt ends.
   *
   * The backend hands the passkey ceremony to the system browser on reach.kala.to. The page names
   * nothing: not the address the browser opens, and never a code or a token. What comes back is
   * where the device stands.
   */
  accountSignIn(): Promise<AccountView>

  /**
   * Signs this device in again, asking for the right to write the account's backup storage as
   * well, which keeping a recovery bundle takes. Settles when the attempt ends.
   */
  accountSignInForRecovery(): Promise<AccountView>

  /** Ends the sign-in that is waiting for the browser. */
  accountSignInCancel(): Promise<void>

  /** Signs this device out, and tells the service. */
  accountSignOut(): Promise<AccountView>

  /** The account's usage, and nothing about money. */
  accountUsage(): Promise<UsageView>

  /**
   * The computers the account lists, as rows with no key, each marked when this device is paired
   * with it. A row is information for the person: it reaches no pairing, grant, connection or owner
   * action. A rejected call is shown as a read that could not be done.
   */
  accountMachines(): Promise<MachinesView>

  /**
   * Removes a listed computer from the account's list, named by the reference its row had in the
   * latest read. A reference that no latest read gave, and a sign-in other than the one that read
   * the row, are refused before any request goes.
   */
  accountMachineRemove(reference: string): Promise<RemovalView>

  /**
   * Which managed services this application holds a client of, and what a person can do instead
   * of each it does not. Nothing is asked of any service.
   */
  accountServices(): Promise<readonly ServiceLine[]>

  /**
   * What deleting the account would do, as the service says it. Nothing is changed. The page
   * names nothing: not the address, a token or a receipt.
   */
  accountDeletionView(): Promise<DeletionViewAnswer>

  /** Asks the service to email the code that confirms the deletion to the account's own address. */
  accountDeletionSendCode(): Promise<DeletionSendAnswer>

  /**
   * Confirms the deletion with the code from the email and the organisations the person accepted
   * losing, by the identifiers the service named. A closed account is signed out here before the
   * answer comes back.
   */
  accountDeletionConfirm(
    code: string,
    acknowledged: readonly string[]
  ): Promise<DeletionConfirmAnswer>

  /**
   * How the removal is going, for the deletion this device holds a record of. `following` says the
   * page is showing the result of a deletion and asks how it goes; a page that has only opened is
   * told of a deletion that has not closed the account, and of nothing else.
   */
  accountDeletionStatus(following: boolean): Promise<DeletionStatusAnswer>

  /**
   * Closes the step of a confirmation that has no answer: it is not offered again. The device keeps
   * the receipt and goes on looking, so a closure that lands later is settled. Answers `none` once
   * it has, and a problem when another window is working on the deletion.
   */
  accountDeletionHide(): Promise<DeletionStatusAnswer>

  /**
   * Says that the page has shown the result of the deletion: the device lets go of its record once
   * what it has to settle is settled. No look at how the removal goes does that, since the answer of
   * a look can be one nobody sees. Answers `none`, and a problem when another window is working on
   * the deletion.
   */
  accountDeletionResultShown(): Promise<DeletionStatusAnswer>

  /**
   * Tells `listener` where the device stands each time that changes by itself. Resolves, with the
   * function that stops it, once the listener is registered: nothing published before then
   * reaches it.
   */
  onAccount(listener: (view: AccountView) => void): Promise<() => void>

  /** The sync service this computer is set to use. */
  syncServiceView(): Promise<SyncServiceView>
  /** Chooses another sync service. The page names an origin, and nothing else. */
  syncServiceSet(origin: string): Promise<SyncServiceView>

  /** The person's settings, and where settings sync stands. Nothing is sent to any service. */
  settingsView(): Promise<SettingsView>
  /**
   * Keeps the person's choice of colour mode on this computer and, when settings sync is on, sends
   * it. The choice is kept whether or not the sync service can be reached; `sync.problem` says
   * when it could not.
   */
  settingsSetColourMode(mode: ColourMode): Promise<SettingsView>
  /** Turns settings sync on. Native code starts the collection and seals the settings in it. */
  settingsSyncTurnOn(): Promise<SettingsView>
  /** Brings this computer and the sync service to the same settings now, when sync is on. */
  settingsSyncNow(): Promise<SettingsView>
  /**
   * Turns the keeping of drafts in step on or off. Refused while settings sync is off, since drafts
   * travel in its collection.
   */
  settingsDraftsSet(enabled: boolean): Promise<SettingsView>
  /**
   * Asks every host who it lists, brings this computer and the service to the same settings, and
   * on a computer that shares none, looks for settings other devices share with it.
   */
  settingsDevicesRefresh(): Promise<SettingsView>
  /**
   * Gives the device `reference` names the key of the shared settings, once the person confirms on
   * this computer with the platform's ceremony. Refused when they do not.
   */
  settingsDeviceShare(reference: string): Promise<SettingsView>
  /** Takes the device `reference` names out of the shared settings. Needs no confirmation. */
  settingsDeviceRemove(reference: string): Promise<SettingsView>
  /** Joins the settings the offer `reference` names, once the person confirms on this computer. */
  settingsJoin(reference: string): Promise<SettingsView>
  /** Lets go of the outcomes the page has shown. */
  settingsDevicesDismiss(): Promise<SettingsView>
  /** The versions of the settings to choose between, or null when two devices changed none. */
  settingsConflicts(): Promise<SettingsChoice | null>
  /**
   * Records which version the person keeps and sends it. Every other version is let go, here and
   * at the sync service. Refused when nothing waits for a choice.
   */
  settingsConflictResolve(keep: SettingsKeep): Promise<SettingsView>
  /**
   * Tells `listener` the settings each time they change by themselves: another device's change
   * was followed, a step ended, or content waits for a choice. Resolves, with the function that
   * stops it, once the listener is registered.
   */
  onSettings(listener: (view: SettingsView) => void): Promise<() => void>
  /**
   * Tells `listener` each time where recovery stands may have changed with no action of the
   * person's: a step that saves the settings ended, or the settings changed. The listener reads
   * recovery again. Resolves, with the function that stops it, once the listener is registered.
   */
  onRecovery(listener: () => void): Promise<() => void>

  /** Where recovery stands, and what stops the next step. Nothing is sent to any service. */
  recoveryView(): Promise<RecoveryView>
  /** Makes the recovery seed in native code and puts the first bundle at the sync service. */
  recoveryTurnOn(): Promise<RecoveryView>
  /** Ends a write to the recovery bundle that was not answered, so the next one can go. */
  recoverySettle(): Promise<RecoveryView>
  /**
   * Turns the saving of this computer's settings with the recovery bundle on again, after the
   * person removed them.
   */
  recoveryResumeSettings(): Promise<RecoveryView>
  /**
   * Restores this computer's settings with the recovery kit. Native code raises the open panel for
   * the kit and, from a file, the one for an exported bundle file; it reads them and puts the
   * settings back only where this computer has chosen none. The page names no path and is told no
   * key.
   */
  recoveryRestoreSettings(fromFile: boolean): Promise<SettingsRestored>
  /**
   * Writes the recovery kit to `path`, which must be one `chooseExportPath` returned. Native code
   * writes it; nothing the kit holds reaches the page.
   */
  recoverySaveKit(path: string): Promise<KitSaved>
  /**
   * Covers the host on this computer with this computer's recovery, so that this computer's kit
   * opens the archives the host makes. Native code reads the host's status, commits the bundle
   * naming the host's archive and sets the host up with the bytes that landed; the page names only
   * whether a replacement of a setup under another kit is asked for. The answer says the host is
   * covered only after the host has said it is set up, and otherwise says why nothing was changed.
   */
  recoveryCoverHost(replace: boolean): Promise<HostCoverView>
  /**
   * Writes the recovery kit to `path` as a QR code, an SVG, for printing. `path` must be one
   * `chooseExportPath` returned. Native code draws and writes it; nothing the code holds reaches
   * the page.
   */
  recoverySaveKitQr(path: string): Promise<KitSaved>
  /** The archives the recovery bundle names at the sync service, each with its newest generation. */
  recoveryArchives(): Promise<readonly RecoveryArchive[]>
  /**
   * Writes an offline copy to `path`, which must be one `chooseExportPath` returned: the recovery
   * bundle and, when `archive` names one, that archive's newest generation, as ciphertext that only
   * the kit opens. Nothing decrypted is written.
   */
  recoveryExportOffline(path: string, archive: string | null): Promise<ExportSaved>

  /**
   * Tells `listener` each event the host publishes. Resolves, with the function that stops it,
   * once the listener is registered: nothing published before then reaches it. The connection's
   * own changes are the connection feed's (`watchConnection`).
   */
  subscribe(listener: (event: HostEvent) => void): Promise<() => void>

  /**
   * Tells `listener` the files the platform hands this window, as they are dropped. Resolves, with
   * the function that stops it, once the listener is registered.
   */
  onFilesDropped(listener: (files: readonly DroppedFile[]) => void): Promise<() => void>
}

/**
 * A view's listeners, from their registration until they stop, and the reads made meanwhile.
 *
 * A view reads the state its listeners follow only while every one of them is registered, so no
 * change they would hear can fall between a read and them, and it shows a read's answer only while
 * the watch runs and no newer read has been started. `read` holds a view to both: it starts nothing
 * before every listener is registered or once the watch has ended, and it answers the check each
 * answer is shown under.
 */
export interface Watch {
  /** Ends the watch: every listener stops, and no read started in it is answered after this. */
  readonly stop: () => void
  /**
   * Starts a read. Until every listener is registered, and once the watch has ended, there is none
   * to start and this answers null. Otherwise it answers a check that stays true while this is the
   * newest read started and the watch has not ended.
   */
  readonly read: () => (() => boolean) | null
  /**
   * A reader of its own, for a view that reads two things on two cadences: its reads are numbered
   * apart from `read`'s and from every other reader's, so a read of one thing never outdates the
   * read of another. It starts a read on the same terms as `read` and answers the same check.
   */
  readonly reader: () => () => (() => boolean) | null
}

/**
 * Listens, and then reads.
 *
 * Every listener the port offers resolves once it is registered. This registers all of
 * `registrations` and, once every one of them is, calls `listening`, where a view starts its first
 * read. `stop` stops them all, including one whose registration completes after it, and `listening`
 * is never called after it. The first registration that fails ends the watch at once, as `stop`
 * does, and goes to `failed`.
 */
export function watch(
  registrations: readonly Promise<() => void>[],
  listening: () => void = () => undefined,
  failed: (failure: unknown) => void = () => undefined
): Watch {
  let stage: 'registering' | 'listening' | 'ended' = 'registering'
  let unregistered = registrations.length
  const stops: (() => void)[] = []
  const stop = () => {
    stage = 'ended'
    for (const each of stops.splice(0)) each()
  }
  const registered = () => {
    if (stage !== 'registering') return
    stage = 'listening'
    listening()
  }
  if (unregistered === 0) void Promise.resolve().then(registered)
  for (const registration of registrations) {
    void registration.then(
      (unlisten) => {
        if (stage === 'ended') {
          unlisten()
          return
        }
        stops.push(unlisten)
        unregistered -= 1
        if (unregistered === 0) registered()
      },
      (failure: unknown) => {
        if (stage === 'ended') return
        stop()
        failed(failure)
      }
    )
  }
  const reader = () => {
    let newest = 0
    return () => {
      if (stage !== 'listening') return null
      newest += 1
      const started = newest
      return () => stage === 'listening' && started === newest
    }
  }
  return { stop, read: reader(), reader }
}

/**
 * Follows one state whose every change carries the state itself.
 *
 * `listen` registers for its changes and `read` asks for it once that registration is complete,
 * so no change falls between the two. `show` is given every change heard, and the read's answer
 * only when no change was heard after the read began: a change heard after that is newer than the
 * answer, and one heard before it is older, so the answer stands over it. `failed` is given a
 * failure to read on the same terms, and a failure to register where no change was heard. The
 * returned function stops following, including a registration that completes after it was called.
 */
export function follow<T>(
  listen: (listener: (value: T) => void) => Promise<() => void>,
  read: () => Promise<T>,
  show: (value: T) => void,
  failed: (failure: unknown) => void
): () => void {
  let stopped = false
  let events = 0
  const following: Watch = watch(
    [
      listen((value) => {
        if (stopped) return
        events += 1
        show(value)
      })
    ],
    () => {
      const current = following.read()
      if (current === null) return
      // The count of changes is taken as the read begins.
      const began = events
      const answered = (settle: () => void) => {
        if (current() && events === began) settle()
      }
      // A port can refuse before it returns a promise; that refusal is an answer like any other.
      void (async () => {
        try {
          const value = await read()
          answered(() => {
            show(value)
          })
        } catch (failure: unknown) {
          answered(() => {
            failed(failure)
          })
        }
      })()
    },
    (failure) => {
      if (events === 0) failed(failure)
    }
  )
  return () => {
    stopped = true
    following.stop()
  }
}

/** A raw terminal view's grid: the cells its surface holds at its cell size. */
export interface TerminalGrid {
  readonly columns: number
  readonly rows: number
}

/**
 * What a raw terminal view is, as native code publishes it on the view's own channel.
 *
 * Waiting: attached, with no complete screen to draw, before the first or between the host's reset
 * or resynchronisation and the next. Showing: attached, with a complete screen. Ended: the view is
 * over, for a reason in the host's words or the link's, and every move the page made with it is
 * settled. The attachment's summary, which says how the host presents the view and why, rides on
 * the first two, and so does `settled`: the newest of the page's moves it may take as settled,
 * which native code says only with a screen that holds it. So does `control`: whether the view
 * controls the program, told at once whenever it changes.
 */
export type TerminalViewState =
  | {
      readonly state: 'waiting'
      readonly attachment: AttachmentSummary
      readonly settled: number
      readonly control: TerminalControl
    }
  | {
      readonly state: 'showing'
      readonly attachment: AttachmentSummary
      readonly screen: TerminalScreen
      readonly settled: number
      readonly control: TerminalControl
      /** Where the window is, to keep and give back; null at the live screen's first line and column. */
      readonly anchor: TerminalAnchor | null
      /** Where the window would be after a return to the live screen. */
      readonly live: TerminalAnchor | null
      /** What native code says of a restored place, when it is not the one the person left. */
      readonly note: TerminalNote | null
    }
  | { readonly state: 'ended'; readonly reason: string }

/**
 * A window's place in a session, minted by native code and kept by the page as it came: the page
 * reads none of it. A row and a generation are decimal strings, so the page never rounds them.
 */
export interface TerminalAnchor {
  readonly row: string | null
  readonly line: number
  readonly column: number
  readonly buffer: 'primary' | 'alternate'
  readonly columns: number
  readonly generation: string
  readonly fingerprint: string | null
}

/** What the page keeps of a terminal view's place: where the window was and where a return goes. */
export interface TerminalPlace {
  readonly anchor: TerminalAnchor | null
  readonly live: TerminalAnchor | null
}

/**
 * What native code says of the place a restored window landed at, when it is not the place the
 * person left: the row is older than the session keeps, the session changed under it, or the place
 * could not be restored.
 */
export type TerminalNote = 'gone' | 'different' | 'unavailable'

/**
 * Whether a view controls the program: it watches, and nothing of the person's reaches the program;
 * it is taking control, and waits for the session's answer; or it holds the session's input, and the
 * program gets its wheel and keys. `number` is the page's newest control request native code took,
 * and `ended` says why control last ended or was refused, until a newer request.
 */
export interface TerminalControl {
  readonly number: number
  readonly state: 'watching' | 'taking' | 'controlling'
  readonly ended: string | null
}

/**
 * Whether a wheel turn over a screen reaches its program: it reports the mouse in an encoding the
 * view writes, it does not report the mouse, or it reports it in an encoding the view does not
 * write.
 */
export type TerminalWheel = 'reaches' | 'unreported' | 'unwritable'

/**
 * What the page tells a view of the person: taking control or giving it back, numbered in the order
 * the page asks, or a turn of the program's wheel at a cell of the session's grid, a key, text or a
 * paste, each made under the page's take `take`. `turns` go towards the person when positive. A take that
 * names `only_if_free` is made only where native code's own read, on the view's link, shows no holder of the
 * input: it quotes that read's epoch, so a holder that came in since makes the host refuse it. A take that
 * leaves it out takes the input from whoever holds it.
 */
export type TerminalInput =
  | { readonly kind: 'take'; readonly number: number; readonly only_if_free?: never }
  | ({ readonly kind: 'take'; readonly number: number; readonly only_if_free: true } & PhoneShortcut)
  | { readonly kind: 'release'; readonly number: number }
  | ({ readonly take: number } & ProgramInput)

/**
 * What reaches the program while a view controls it: its wheel turned at a cell, a key named as the
 * platform reported it, text that came with no key, or a paste. The page never spells a byte:
 * native code spells each in the encoding the program negotiated.
 */
export type ProgramInput =
  | {
      readonly kind: 'wheel'
      /** The cell's column in the session's grid, from 0. */
      readonly column: number
      /** The cell's line of the live screen, from 0. */
      readonly line: number
      readonly turns: number
      readonly shift: boolean
      readonly alt: boolean
      readonly control: boolean
    }
  | ({ readonly kind: 'key'; readonly event: KeyAction } & TypedKey)
  /** Text an input method, a software keyboard or dictation committed, with no control character. */
  | { readonly kind: 'text'; readonly text: string }
  /** Text the person pasted, as it was on the pasteboard. */
  | { readonly kind: 'paste'; readonly text: string }

/** Whether a key went down, repeated while held, or came up. */
export type KeyAction = 'press' | 'repeat' | 'release'

/**
 * The keys of the numeric keypad native code knows, by the code the platform gives their place on
 * the keyboard.
 */
export const KEYPAD_CODES = [
  'Numpad0',
  'Numpad1',
  'Numpad2',
  'Numpad3',
  'Numpad4',
  'Numpad5',
  'Numpad6',
  'Numpad7',
  'Numpad8',
  'Numpad9',
  'NumpadDecimal',
  'NumpadComma',
  'NumpadDivide',
  'NumpadMultiply',
  'NumpadSubtract',
  'NumpadAdd',
  'NumpadEqual',
  'NumpadEnter'
] as const

/** A key of the numeric keypad, by its code. */
export type KeypadCode = (typeof KEYPAD_CODES)[number]

/** One key as its platform reported it, named rather than spelled. */
export interface TypedKey {
  /** The character it made, never a control character, or the name of a key that makes none. */
  readonly key: string
  /** The character it makes with nothing held, where the platform said; null where it did not. */
  readonly base: string | null
  /** The keypad key it is, or null for a key that is not on the keypad. */
  readonly keypad: KeypadCode | null
  readonly shift: boolean
  readonly alt: boolean
  readonly control: boolean
  readonly caps_lock: boolean
  readonly num_lock: boolean
}

/** The window the host drew for a view: its size in cells, and where it starts. */
export interface TerminalWindow {
  readonly rows: number
  readonly columns: number
  /** The first of the session's columns it shows. */
  readonly column: number
  /** The line of the live screen it starts at; 0 in the history. */
  readonly line: number
  /** How many rows above the live screen's first line it starts; 0 on the live screen. */
  readonly above: number
}

/** How many cells a window can still move each way before it reaches a limit. */
export interface TerminalRoom {
  /** Rows up, back into the session's history. */
  readonly up: number
  /** Rows down, as far as the live screen's last line that still fills the window. */
  readonly down: number
  readonly left: number
  /** Columns to the right, as far as the last that still fills the window. */
  readonly right: number
}

/**
 * One move of a view's window, numbered by the page in the order it makes them: by `across` columns
 * and `down` rows (to the right and down when positive), or back to the live screen.
 */
export type TerminalMove =
  | { readonly number: number; readonly across: number; readonly down: number }
  | { readonly number: number; readonly live: true }

/**
 * The arguments native code's commands take for a view's size, as the page's port sends them for
 * `grid`: the opening's and the resize's, beside the session or the view they name.
 */
export function viewSizeArguments(grid: TerminalGrid): { readonly columns: number; readonly rows: number } {
  return { columns: grid.columns, rows: grid.rows }
}

/**
 * The arguments native code's command for a move takes, as the page's port sends them for `move`,
 * beside the view it names. A move that has `live` goes back to the live screen, whatever else it
 * holds.
 */
export function viewMoveArguments(move: TerminalMove): {
  readonly number: number
  readonly across: number
  readonly down: number
  readonly live: boolean
} {
  return 'live' in move
    ? { number: move.number, across: 0, down: 0, live: true }
    : { number: move.number, across: move.across, down: move.down, live: false }
}

/** The part of a session's screen one view shows, as cells, never bytes. */
export interface TerminalScreen {
  /** The session's own size. */
  readonly dimensions: Dimensions
  /** The window the host drew for this view: its size, and where it starts. */
  readonly window: TerminalWindow
  /** How far the window can still move each way. */
  readonly room: TerminalRoom
  /** Exactly the window's rows, top to bottom. */
  readonly lines: readonly TerminalLine[]
  /** The cursor, or null when it is outside the window. */
  readonly cursor: TerminalCursor | null
  /** The session's palette, with where it came from. */
  readonly palette: PaletteState
  /** Whether the session had to shorten content to stay inside a bound. */
  readonly degraded: boolean
  /** How many runs and clusters could not be placed, and are blank or left out. */
  readonly replaced: number
  /** Whether a wheel turn over the screen reaches the program. */
  readonly wheel: TerminalWheel
}

/** One line of a view's window. */
export interface TerminalLine {
  /** The row's stable identifier in the session. */
  readonly row: string
  readonly soft_wrapped: boolean
  /** Whether the session left runs out of the row to keep it inside a page's bound. */
  readonly truncated: boolean
  /** What is drawn on the line, left to right. A cell no piece covers is blank. */
  readonly pieces: readonly TerminalPiece[]
}

/** Text drawn at one column of a line, never past its cells. */
export interface TerminalPiece {
  /** The column, in the window, of its first cell. */
  readonly column: number
  readonly cells: number
  readonly text: string
  /** How it is drawn, with the screen's reverse video already applied. */
  readonly rendition: CellRendition
  /**
   * The link it is inside, as inert metadata: nothing draws or opens it. Its parameters tell it
   * from another link to the same target.
   */
  readonly hyperlink: ProjectedHyperlink | null
}

/** The cursor, in the window's coordinates. */
export interface TerminalCursor {
  readonly column: number
  readonly line: number
  readonly visible: boolean
  /** The cursor-style number the session set. */
  readonly style: number
}

/** One open raw terminal view. */
export interface TerminalView {
  /**
   * Tells the view the page's grid is now `grid`. A size outside a terminal's bounds is refused
   * with `INVALID_ARGUMENT`, and the grid stays as it was.
   */
  resize(grid: TerminalGrid): Promise<void>
  /** Moves the view's window. A move native code cannot read is refused, and nothing moves. */
  move(move: TerminalMove): Promise<void>
  /**
   * Hands the view the person's input. Resolves once native code has taken it; an input the view may
   * not write, since it does not control the program under the take it names, is refused with
   * `LEASE_LOST`, as is any input once the view has ended, and a shape native code does not read
   * with `INVALID_ARGUMENT`. A key, text or paste that cannot reach the program as it reads keys now,
   * or before the view holds the session's screen, is refused with `INPUT_INCOMPATIBLE` and words
   * that say why, and the view keeps control.
   */
  input(input: TerminalInput): Promise<void>
  /** Retire phone shortcuts on this view without waiting for ordinary terminal input. */
  cancelShortcut(through: number): Promise<void>
  /**
   * Reads the launch surface on this view's own link, the one that holds the session's input once
   * the person takes control, so the answer says whether this view holds it. A view that has ended,
   * or is not attached yet, refuses.
   */
  launchSurface(): Promise<LaunchSurfaceReading>
  /**
   * Presses a launch on this view's own link, for the view's own session. The session installs the
   * command only while this view holds its input, and refuses a quote of a prompt that has moved
   * with `DRAFT_CONFLICT` before anything is typed; it can also refuse with `EDITOR_BUSY`, and say
   * `OUTCOME_UNKNOWN` when the editor could not confirm.
   */
  launch(press: LaunchPress): Promise<ShellLaunchResult>
  /** Closes the view. Resolves once it has ended: nothing it publishes arrives after. */
  close(): Promise<void>
}

/**
 * What a read of a launch surface came to: what the session's worker answered, or that the host is
 * of a release that does not serve the read, or so is its session's worker.
 */
export type LaunchSurfaceReading =
  | {
      readonly state: 'served'
      readonly surface: ShellLaunchSurfaceResult
      readonly foreground: number
      readonly contact?: string
      readonly host_revision?: number
      readonly session_revision?: number
    }
  | { readonly state: 'not_served' }

/**
 * What a read of a session's picture list came to: one page of it, or that the host is of a release
 * that does not list them.
 */
export type SessionImagesReading =
  | { readonly state: 'served'; readonly list: SessionImagesResult }
  | { readonly state: 'not_served' }

/**
 * What a read of the host's saved launch commands came to: the list, or that the host is of a
 * release that does not serve it, or that this connection does not hold the right to read it.
 */
export type LaunchCommandsReading =
  | { readonly state: 'served'; readonly list: ShellLaunchCommandsListResult }
  | { readonly state: 'not_served' }
  | { readonly state: 'refused' }

/** One press, with the foreground and contact that supplied its offer. */
export interface PhoneShortcut {
  readonly shortcut: number
  readonly expected_foreground: number
  readonly expected_contact: string
}

/**
 * A launch as a button presses it: the command its offer carries and the prompt generation and
 * buffer revision of the read the button was drawn from. The session is the view's own.
 */
export type LaunchPress = {
  readonly command: ShellLaunchSurfaceResult['offers'][number]['command']
  readonly expected_prompt_generation: string
  readonly expected_buffer_revision: string
} & (
  | { readonly shortcut?: never; readonly expected_take?: never; readonly expected_foreground?: never; readonly expected_contact?: never }
  | (PhoneShortcut & { readonly expected_take: number })
)

/** Whether a value is a host failure rather than an unexpected one. */
export function isHostError(value: unknown): value is HostError {
  return (
    typeof value === 'object' &&
    value !== null &&
    typeof (value as HostError).code === 'string' &&
    typeof (value as HostError).message === 'string'
  )
}

/**
 * Whether a failure came through the boundary (`receivedFailure`): it is what native code answered a
 * call with, and the line the boundary made is its mark. A failure with no such mark is a throw of
 * the page's own or of the platform's, and says nothing of what the host did. The mark does not tell
 * the host's own refusal from a failure of this application's native side, which has the same shape.
 */
export function cameThroughBoundary(value: unknown): value is HostError & { readonly line: string } {
  return isHostError(value) && typeof value.line === 'string'
}

/**
 * The message to show for a failure, whatever shape it arrived in, and never an empty one: a
 * failure that came with no words of its own is still a failure, and says so in these. A failure
 * that came through the boundary (`receivedFailure`) carries the line the boundary made, which says
 * after the host's words what the person can do about it where they do not say it; anything else
 * shows its words.
 */
export function failureMessage(value: unknown): string {
  return cameThroughBoundary(value) ? value.line : failureWords(value)
}

/**
 * The words of a failure, without the code the client library puts before a host's and without
 * what the boundary says after them, for a place that says what a person can do about it in its
 * own words, or where nothing can be done.
 *
 * The client library says a host's refusal as its code, a colon and the host's words. The words are
 * for the person and the code is not, so the code goes: section 23 has the interface translate a
 * code into a direct action, and not show the code by default.
 */
export function failureWords(value: unknown): string {
  const failure = isHostError(value) ? value : null
  const own = failure !== null ? failure.message : value instanceof Error ? value.message : ''
  const codeFirst = failure === null ? '' : `${failure.code}: `
  const words = codeFirst !== '' && own.startsWith(codeFirst) ? own.slice(codeFirst.length) : own
  return words.trim().length > 0 ? words : FAILED_WORDS
}

/** What is said of a failure that has no words of its own, and where a sheet shows none of an engine's. */
export const FAILED_WORDS = 'That did not work. Try again.'

/** The protocol code of a failure, or null when it did not carry one. */
export function failureCode(value: unknown): string | null {
  return isHostError(value) ? value.code : null
}

/** How the computer's version compares with this application's where it explains the failure, else null. */
export function failureVersionFit(value: unknown): VersionFit | null {
  return isHostError(value) && (value.versionFit === 'older' || value.versionFit === 'newer')
    ? value.versionFit
    : null
}

/** The earlier start that a failure names for "Start again", or null when it names none. */
export function failureStartAgainFor(value: unknown): string | null {
  return isHostError(value) && typeof value.startAgainFor === 'string' ? value.startAgainFor : null
}

/** The retry category of a failure, or null when the value is not a host's failure. */
export function failureRetry(value: unknown): string | null {
  return isHostError(value) && typeof value.retry === 'string' ? value.retry : null
}
