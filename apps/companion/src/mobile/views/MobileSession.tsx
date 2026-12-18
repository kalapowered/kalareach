/**
 * One session on a phone: the conversation, the raw terminal, the session's retained output, and
 * the composer under the first two.
 *
 * The conversation and the terminal share the draft, and each view keeps its own place, so
 * switching between them is switching the view and not starting again. The output has no composer under it: it fills
 * the room, and the draft is there when the conversation comes back. The composer gives local
 * feedback the instant the person sends something and waits for a receipt before it says anything
 * was applied, because a request that reached the host is not a prompt the agent took.
 *
 * The terminal view is the one with a rule in it. It opens in view mode, where a one-finger drag
 * moves the window across the session, up into its history and down its live screen: the screen
 * follows the finger, and comes to rest on the screen the host draws for the window's new place.
 * Control mode is the person's own take of the session's input, labelled as that, and brings a
 * window in the history back to the live screen. Then the program owns the touch, exactly as it owns
 * the wheel on a desktop: a one-finger drag turns its wheel once for each row the finger crosses, at
 * the session's cell under the finger, while it reads the wheel (while it reports no mouse the drag
 * moves the window instead, which never changes who holds the input, and a key sent from a window in
 * the history brings it back to the live screen first, as Live does alone), and the terminal keys and the
 * program's keyboard reach it: while the view controls the program the field is the program's
 * keyboard (`keyboard.ts`), the draft kept for when control ends. Only a pinch zooms, because
 * nothing on the wire carries a pinch, so zooming takes nothing from anyone. A finger that is down
 * when the view changes under it, another opening, mode or life, counts for nothing until it lifts.
 * In view mode a press is the view's alone: whatever the page has selected, the browser starts no
 * selection and no native drag of its own, so a drag always moves the window. Control mode leaves
 * the browser its own way with the text.
 */

import {
  useCallback,
  useEffect,
  useId,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
  type ReactNode
} from 'react'
import { flushSync } from 'react-dom'

import { promptTextProblem } from '@kalareach/protocol'

import { useApp, useKeptPlace, useSession, useWaitingHolds } from '../../app/state'
import { useSessionAgent } from '../../app/agent'
import { useAgentLabel } from '../session/useAgentLabel'
import { closeWaiter, useLaunchSurface } from '../../app/launch-surface'
import { useSessionImages } from '../../app/session-images'
import { useSessionOpening } from '../../app/opening'
import { useHeldConnection } from '../../app/rights'
import { AttachmentPaths } from '../../components/AttachmentPaths'
import { AttachmentThumb } from '../../components/AttachmentThumb'
import { BACK_LAYER, useBackItem } from '../../components/back-stack'
import { UploadRowView, type UploadActions } from '../components/upload-row'
import { useDraftReceipt } from '../useDraftReceipt'
import { laterBind, readKeptDraft, usePairedFiles, type PairedFiles } from '../usePairedFiles'
import { needsDraftClear, type UploadRow } from '../../model/paired-uploads'
import { CHANGED_BEFORE_REMOVE, DRAFT_GONE_FOR_TEXT, NO_DRAFT, SIGN_IN_AGAIN } from '../../model/transfer-words'
import {
  approvalNoticeFor,
  phoneAttachOffer,
  composerInstance,
  composerOffers,
  hasUnreadRequest,
  subjectOf,
  withheldTotal,
  type ComposerAction,
  type ComposerOffers
} from '../../model/agent'
import { claimWasLost, keptEntry } from '../../model/draft-book'
import { Badge, Banner, Button, CommitButton, Sheet, type PressGuard } from '../../components/ui'
import { StandingBanner } from '../../components/StandingBanner'
import { useAnnounced } from '../../components/announcements'
import { TechnicalWord } from '../../components/TechnicalWord'
import { isOver, rightsOf } from '../../model/openings'
import {
  failureCode,
  failureMessage,
  failureRetry,
  failureWords,
  watch,
  type LaunchSurfaceReading,
  type PromptDraft,
  type SessionSubject,
  type TerminalGrid
} from '../../host/port'
import {
  adoptFirstTarget,
  againstCurrent,
  connectionLost,
  edit,
  holdsUnsentFiles,
  notSubmittableBecause,
  sameTarget,
  startDraft,
  submittable,
  type DraftAttachment,
  type DraftTarget,
  type StoredRef
} from '../../model/drafts'
import {
  answered,
  answeredState,
  describeState,
  queued,
  submittedDraft,
  awaitsHost,
  hasSentTarget,
  INTERRUPT_LABEL,
  isInterruptSubmission,
  outWhileLost,
  reconnectBanner,
  applyReceipt,
  SEND_ANYWAY_WORDS,
  sendOutcomeOf,
  unconfirmedWords,
  unresolved,
  wasRefused,
  failed,
  leavesOutcomeUnknown,
  type Submission
} from '../../model/receipts'
import { PROMPT_METHOD, STEER_METHOD, type Supersession } from '../../model/receipt-reads'
import { claimOf, methodOf, rowOfPress, type Claim, type Hold, type MarkedPress } from '../model/press-claim'
import { draftMark, mayHaveFiles, readBeforeQuoting, useReceiptReads } from '../../app/receipts'
import { useLinkFit } from '../../markdown/link-fit'
import { useLinkPress } from '../../markdown/link-press'
import { portUnderMark } from '../../host/stamped'
import { leftBlankOnPhone } from '../../terminal/cells'
import {
  aboveLive,
  ASKING,
  modeOf,
  placeOf,
  presentationOf,
  WAITING,
  warningsOf,
  ZOOM_DEFAULT_INDEX,
  zoomBy
} from '../../terminal/modes'
import { useFocusWhenControlEnds, useOwnControl } from '../../terminal/focus'
import { moveFocus, useProgramKeyboard, type Latched } from '../../terminal/keyboard'
import { focusEscape, readingOf, SENTINEL } from '../../terminal/keys'
import { LIVE_RETURN_FAILED, LIVE_RETURN_FAILED_WORDS, useTerminalView } from '../../terminal/view'
import { SessionImagesPanel } from '../components/session-images'
import { AttachmentPicker } from '../components/picker'
import { AttachControl } from '../session/AttachControl'
import { BannerStack } from '../session/BannerStack'
import { useCompositionGuard } from '../session/composition-guard'
import { useAfterRelease } from '../session/use-after-release'
import { useDraftPlace } from '../session/use-draft-place'
import { fitField, movesToLineEnd, readCaretAfterKey, revealFieldCaret, tappedLineEnd } from '../session/field-fit'
import { LaunchChips } from '../session/LaunchChips'
import { AgentSetup, setupPrompt } from '../session/AgentSetup'
import { Palette } from '../session/Palette'
import { NO_LIVE_SCREEN_WORDS, emptyWordsOf, paletteOf } from '../session/palette-rules'
import { useAgentStart } from '../session/useAgentStart'
import { newShortcut, useLaunchChips } from '../session/useLaunchChips'
import { useSetupLook } from '../session/useSetupLook'
import { SETTLE_MS } from '../session/settle'
import { SendControl, createPressRecord, useTurnPress, type DroppedPress, type SendAction } from '../session/SendControl'
import { Stream } from '../session/Stream'
import { useStreamKeeper } from '../session/stream-keeper'
import { tapKey } from '../session/key-send'
import { useSayNewReply, useSayUnsent, useSessionSay } from '../session/announce'
import { PhoneTerminal } from '../session/PhoneTerminal'
import { TerminalDock } from '../session/TerminalDock'
import { TerminalTray } from '../session/TerminalTray'
import { watchCutEdges } from '../session/cut-edges'
import { keepEnd } from '../session/keep-end'
import { useTellTerminalGrid, useTerminalGrid } from '../session/useTerminalGrid'
import { useServed } from '../session/use-served'
import { useSessionView, type View } from '../session/view'
import { focusViewTab, ViewSwitch, viewTab } from '../session/ViewSwitch'
import '../session/session.css'
import { useCameraControl } from '../model/camera'
import { afterKey, held as holds, NO_LATCH, type Latch, type PressOrigin } from '../model/accessory'
import { ask } from '../model/call'
import { lastReplyOf, lastRowOf } from '../model/stream'
import type { ForegroundRequest } from '../model/session-status'
import { captionOf, type Where } from '../model/where'
import { describeMode } from '../model/gestures'
import { ComputerGlyph } from '../places/parts'
import { lostWords, presentationLabel, statusLineOf } from '../model/terminal-status'
import { holdOnEdge, putBack, type Position } from '../model/keyboard'
import { readHanded } from '../model/handover'
import { admit, describeBytes, type Picked } from '../model/media'
import { useChannelMessages } from '../../app/channel-messages'
import { useBook } from '../../app/drafts'
import type { Lifecycle } from '../useLifecycle'
import { minimumTarget, type Surface } from '../platform'
import { ApprovalOffer } from '../../views/Approvals'
import { outputVersions } from '../../views/OutputVersions'
import { RetainedOutput } from '../../views/Output'

/** What the view slot shows: a view, or the kept output over it. */
type Pane = 'semantic' | 'terminal' | 'output'

/** How long nothing about the keyboard or the page's pan has changed before the field's place is worked out once more. */
const KEYBOARD_SETTLE_MS = 150

/**
 * What is said of a press on Send or Stop that the button's change dropped. It names no control and gives no
 * instruction: the press may have been a double tap whose first tap was the one that counted, or it may have
 * met a control that was gone by the release.
 */
const DROPPED_WORDS = 'That press did nothing: the button had just changed.'
const EDITED_WORDS = 'The draft changed, so this press sent nothing.'

/** What a prompt row says while nobody knows whether the host took it. */
const UNCONFIRMED_SUMMARY = 'Unconfirmed. Sending again could run it twice.'
/**
 * What a send says where no agent is bound to the session: nothing from the phone reaches it. The screen
 * draws no field for it, and no hint beside one, so the words are only a send's refusal.
 */
const NO_BINDING_REASON = 'Messages from the phone do not reach this session. Choose Terminal.'

/** Actions made so far by this window, which keeps two apart even if the random source repeats itself. */
let actionsMade = 0

/**
 * This device's identity for one submission.
 *
 * The session is in it because the submissions are held for the whole device: an outcome from one
 * session shown under another is a person told their message was applied when it was somebody
 * else's that was. The rest is a UUID and not the time: two actions made in one tick of the clock,
 * a queued prompt and an interrupt, are two records, and an answer settles only its own.
 */
function localId(sessionId: string): string {
  const random = globalThis.crypto as Crypto | undefined
  actionsMade += 1
  const key =
    typeof random?.randomUUID === 'function'
      ? random.randomUUID()
      : `${actionsMade.toString(36)}-${Math.random().toString(36).slice(2, 12)}`
  return `local:${sessionId}:${key}`
}

/** Whether a submission belongs to one session. */
function isForSession(id: string, sessionId: string): boolean {
  return id.startsWith(`local:${sessionId}:`)
}

// A first save assigns an ID without changing the draft. Once assigned, a different
// ID means another record even when the edit number and files have not changed.
function sameDraftRecord(before: string | undefined, after: string | undefined): boolean {
  return before === undefined || before === after
}

// An older row missing its method or target can be another Submit for this conversation.
function reviewedSubmit(pending: readonly Submission[], target: DraftTarget): Submission | null {
  const possible = pending.filter(row => {
    if (row.composerAction === 'queue' && row.shown?.queued === true) return false
    return !hasSentTarget(row.sentTo) ||
      (row.sentTo?.applicationInstanceId === target.applicationInstanceId &&
        row.sentTo.agentBindingRevision === target.agentBindingRevision)
  })
  const prior = possible.length === 1 ? possible[0] : undefined
  return prior?.composerAction === 'submit' && prior.shown?.queued === false && hasSentTarget(prior.sentTo) &&
    prior.opening && prior.grantId === null && prior.state === 'unknown' ? prior : null
}

function StartFolderNotice({ path, onDismiss }: { readonly path: string; readonly onDismiss: () => void }): ReactNode {
  const title = 'Different start folder'
  const detail = 'The computer reported this path.'
  useAnnounced(`${title}. ${detail} ${path}`)
  return (
    <div className="banner warning ms-start-folder" data-testid="start-folder-notice">
      <div className="spacer">
        <strong>{title}</strong>
        <span>
          {' '}{detail}{' '}
          <bdi dir="ltr" style={{ whiteSpace: 'pre-wrap' }}><TechnicalWord text={path} /></bdi>
        </span>
      </div>
      <Button onClick={onDismiss}>Dismiss</Button>
    </div>
  )
}

// Other conflicts can name a superseded receipt. Leave those and uncertain outcomes to the receipt reader.
function draftChanged(failure: unknown): boolean {
  const code = failureCode(failure)
  if (code !== 'DRAFT_CONFLICT' || leavesOutcomeUnknown({ code, retry: failureRetry(failure) })) return false
  const words = failureWords(failure)
  return words === CHANGED_BEFORE_REMOVE || words === NO_DRAFT || words === 'the draft changed after it was confirmed'
}

function boundFiles(
  sessionId: string,
  files: readonly DraftAttachment[],
  rows: ReadonlyMap<string, UploadRow>,
  found: readonly UploadRow[]
): UploadRow[] {
  return [...files.map((file) => rows.get(file.localId)), ...found]
    .filter((row): row is UploadRow => row?.sessionId === sessionId && row.phase.kind === 'bound')
}

function ReviewFiles({ files, message }: {
  readonly files: readonly Pick<UploadRow, 'key' | 'name' | 'byteLen'>[]
  readonly message: string
}): ReactNode {
  useAnnounced(message)
  return (
    <div className="ms-file-review" style={{ overflowWrap: 'anywhere' }}>
      <p>{message}</p>
      {files.length === 0 ? <p>No files are attached.</p> : (
        <ol aria-label="Files on this draft" style={{ paddingInlineStart: 0 }}>
          {files.map((file, index) => (
            <li
              key={file.key}
              style={{ display: 'grid', gridTemplateColumns: 'max-content minmax(0, 1fr)', columnGap: '0.4em' }}
            >
              <span aria-hidden="true">{index + 1}.</span>
              <div>
                <bdi style={{ whiteSpace: 'pre-wrap' }}><TechnicalWord text={file.name} /></bdi>
                <div className="m-row-detail">{describeBytes(file.byteLen)}</div>
              </div>
            </li>
          ))}
        </ol>
      )}
    </div>
  )
}

function ClearDecision({ pending, onClear, target }: {
  readonly pending: boolean
  readonly onClear: () => void
  readonly target: number
}): ReactNode {
  const [settled, setSettled] = useState(false)
  useEffect(() => {
    const timer = window.setTimeout(() => setSettled(true), SETTLE_MS)
    return () => window.clearTimeout(timer)
  }, [])
  const guard = useTurnPress(settled && !pending ? 'clear' : null)
  return (
    <CommitButton
      tone="danger"
      disabled={!settled || pending}
      guard={guard}
      onCommit={onClear}
      style={{ minBlockSize: target, minInlineSize: target }}
    >
      Clear draft files
    </CommitButton>
  )
}

function DiscardMessage({ target, keep, discard }: {
  readonly target: number
  readonly keep: () => void
  readonly discard: () => void
}): ReactNode {
  const safe = useRef<HTMLButtonElement>(null)
  const [settled, setSettled] = useState(false)
  useLayoutEffect(() => { safe.current?.focus() }, [])
  useEffect(() => {
    const timer = window.setTimeout(() => setSettled(true), SETTLE_MS)
    return () => window.clearTimeout(timer)
  }, [])
  // Keep the alert and its button in place until the tap's click reaches Discard.
  const [confirmed, setConfirmed] = useState(false)
  const [released] = useAfterRelease(confirmed)
  useLayoutEffect(() => { if (released) discard() }, [released, discard])
  const guard = useTurnPress(settled && !confirmed ? 'discard' : null)
  return (
    <div style={{ display: 'grid', gap: 'var(--gap-2)' }}>
      <Button ref={safe} style={{ minBlockSize: target }} onClick={keep}>Keep editing</Button>
      <CommitButton style={{ minBlockSize: target }} tone="danger" disabled={!settled} guard={guard} onCommit={() => setConfirmed(true)}>
        Discard
      </CommitButton>
    </div>
  )
}

/** The session screen. */
export function MobileSession({
  sessionId,
  grantId = null,
  surface,
  lifecycle,
  connected,
  lostSince = null,
  unreadHost = null,
  initialPane,
  where,
  onViewChange,
  instanceAtRequest,
  onOpenKept,
  onBack
}: {
  readonly sessionId: string
  /** The share the screen runs under, or null for the pairing. */
  readonly grantId?: string | null
  /** A list caption or a different start path from the creation reply. */
  readonly where?: Where | { readonly differentFolder: string }
  readonly onViewChange?: (next: View) => void
  /** The instance the phone knew when it asked for the foreground, absent for a list caption. */
  readonly instanceAtRequest?: ForegroundRequest
  readonly surface: Surface
  readonly lifecycle: Lifecycle
  /**
   * The view the route into the screen names: only the terminal can be named. Where it names none,
   * the conversation shows first (see `view.ts`).
   */
  readonly initialPane?: 'terminal'
  /** Opens the list of kept drafts, where the shell has one. */
  readonly onOpenKept?: () => void
  /** Goes back to the place the session was opened from; a session opened by its address or started here leads to Sessions. */
  readonly onBack: () => void
  /** Whether the host is in contact, or null before the shell's first answer. */
  readonly connected: boolean | null
  /** When this phone first saw the host out of contact, on its own clock; null where the shell has not recorded it. */
  readonly lostSince?: number | null
  /** The title for a host that answered but whose reply the phone could not read. */
  readonly unreadHost?: string | null
}): ReactNode {
  const { port, account, say, drafts: book, paths, uploads, openings, receiptReads } = useApp()
  const camera = useCameraControl(port, say)
  const shown = useBook()
  const { drafts: composers, status: draftsStatus, problem: draftsProblem } = shown
  const channelShelf = useChannelMessages()
  const keptEntryLine = keptEntry(shown, channelShelf, useWaitingHolds(channelShelf.holds))
  // The session's agent, read from its own worker while this screen is open, into the session's
  // own store: nothing of another session is ever shown under this one.
  const { state: session } = useSession(sessionId)
  // The host opens the session for this screen, under the share it names or the pairing, and says
  // what it allows. Everything this screen asks about the session carries the opening's token.
  const { record: opened, retry } = useSessionOpening(sessionId, grantId)
  const token = opened?.token
  const standing = opened?.standing ?? null
  const standingOpen = standing?.state === 'open'
  const over = isOver(standing)
  // The live screen is drawn only where the grant includes it and the opening is not over. Until
  // the host has said, nothing is attached.
  const liveScreen = opened?.held?.includes_live_screen
  const showsLiveScreen = liveScreen === true && !over
  const gate = useMemo(
    () => ({ token: token ?? null, running: standingOpen }),
    [token, standingOpen]
  )
  const versions = useMemo(() => outputVersions(JSON.stringify([sessionId, token])), [sessionId, token])
  const promptAccess = useRef(0)
  const [accessCheck, setAccessCheck] = useState(0)
  const { unread, answered: agentRead, hasSuccessfulRead, turnConfirmed } =
    useSessionAgent(sessionId, { gate: { ...gate, accessCheck } })
  // Whether the host serves this session's conversation, read while the screen is open. The view is
  // the person's press, else the route, else the conversation (`view.ts`): nothing the host says moves
  // it. What the conversation shows waits for this to settle: the opening, the host's answer, and the
  // agent's first read under this opening (or the failure of either), inside one bound.
  const bound = session.agent.binding !== null
  const served = useServed(
    sessionId,
    { token: gate.token, running: gate.running, over },
    `${session.agent.instance ?? ''}|${session.agent.binding?.binding_revision ?? ''}`
  )
  // What the opening has answered, or waited out the bound for, settles the screen: the host's answer about the
  // conversation, and the agent's first read under this opening (or the failure of either). Both are the opening's,
  // not each visit of the conversation's: a later visit finds them as the last read left them, and only the
  // palette's own read of that visit (see `paletteRead`) is asked again.
  const settled = over || (served.settled && (agentRead || served.waited))
  const {
    view,
    output,
    change: changeView,
    openOutput: openOutputView,
    closeOutput: closeOutputView
  } = useSessionView(initialPane)
  const pane: Pane = output ? 'output' : view
  // The pictures the host lists for this session, read only while the person has the list open.
  const images = useSessionImages({ sessionId, token: token ?? null, running: standingOpen && !over })
  const read = session.loaded || unread !== null ? { refusal: unread } : null
  // What the person has opened in the conversation: kept here, since the stream is unmounted whenever another view shows.
  const keeper = useStreamKeeper()
  // The first confirmed agent leaves the list's foreground intact. After a switch, wait for
  // a session read started under the replacement, even if an earlier reply arrives now.
  const [seen, setSeen] = useState<{ opening: string; instance: string; waiting: boolean } | null>(null)
  const previous = seen?.opening === token ? seen : null
  const instance = session.agent.instance
  if (turnConfirmed && token !== undefined && instance !== null && instance !== previous?.instance) {
    setSeen({ opening: token, instance, waiting: previous !== null })
  } else if (
    previous?.waiting && instanceAtRequest && instanceAtRequest.instance === instance &&
    instanceAtRequest.unfinished === session.agent.unfinished
  ) {
    setSeen({ ...previous, waiting: false })
  }
  const caption = where && 'application' in where
    ? captionOf(previous?.waiting ? { ...where, application: null } : where)
    : null
  // The last row of the host's log: where a send that is made now stands among the rows.
  const lastRow = lastRowOf(session.conversation.nodes)
  // A new message from the agent is said once, here and not by the stream, so that it is said while the
  // terminal is shown too: the words that stand on the screen for it are not live. What the first good
  // read holds is the baseline: a refused read on an empty store has answered, and holds no history.
  useSayNewReply(lastReplyOf(session.conversation.nodes), session.loaded)
  const openLink = useCallback(
    (url: string) => {
      ask(() => port.openExternal(url)).catch((failure: unknown) => {
        say(failureMessage(failure), 'danger')
      })
    },
    [port, say]
  )
  const [zoom, setZoom] = useState(ZOOM_DEFAULT_INDEX)
  const [latch, setLatch] = useState<Latch>(NO_LATCH)
  // The opening a send is in flight under (the empty one is no opening): a new opening starts with
  // Send free, and what the earlier one left unsettled still holds it.
  const [busyUnder, setBusyUnder] = useState<string | null>(null)
  const busy = busyUnder === (token ?? '')
  // Whether an interrupt is on its way: a second press while it is names the turn it is ending.
  const interrupting = useRef(false)
  const dockStands = pane === 'terminal' && showsLiveScreen
  // Both buttons can open the tray without taking focus. Remember the actual button for Escape and Back.
  const [trayOpener, setTrayOpener] = useState<HTMLButtonElement | null>(null)
  // A refusal can remove the dock while Terminal stays selected. A replacement starts closed.
  if (!dockStands && trayOpener !== null) setTrayOpener(null)
  const trayOpen = trayOpener !== null
  const trayId = useId()
  // A press on the host's statement asks for the tray at the sentence: the statement's line cuts the sentence and the
  // tray holds all of it, so the tray opens scrolled to it (no motion). The control that opens the tray from the keys
  // opens it at its top.
  const noticeButton = useRef<HTMLButtonElement | null>(null)
  const sentenceRef = useRef<HTMLSpanElement | null>(null)
  const showSentence = useCallback((opener: HTMLButtonElement) => {
    const words = sentenceRef.current
    const tray = document.getElementById(trayId)
    if (words === null || tray === null) return
    const gap = Number.parseFloat(getComputedStyle(words).marginBlockStart) || 0
    // The sticky grip covers the top of the scroll area. Keep the first line below it.
    const grip = tray.querySelector('.ms-tray-grab')
    const top = Math.max(tray.getBoundingClientRect().top + tray.clientTop, grip?.getBoundingClientRect().bottom ?? 0)
    tray.scrollTop += words.getBoundingClientRect().top - (top + gap)
    // Keyboard activation moves the reading position into the tray. A tap leaves the program field alone.
    if (document.activeElement === opener) words.focus({ preventScroll: true })
  }, [trayId])
  // After the dock has set the tray's greatest height, which its own layout effect does first in the same commit.
  useLayoutEffect(() => {
    if (trayOpener !== null && trayOpener === noticeButton.current) showSentence(trayOpener)
  }, [trayOpener, showSentence])
  // What a press on the mark of more lines does, said to a screen reader as the mark's description.
  const markHint = useId()
  const modeButtonId = useId()
  const noControlId = useId()
  const sendId = useId()
  const interruptId = useId()
  const steerId = useId()
  const queueId = useId()
  const steerNoteId = useId()
  const attachAgainId = useId()
  const keysHelpId = useId()
  // Whether a software keyboard hides part of the session.
  const [keyboardUp, setKeyboardUp] = useState(false)
  const keyboardCover = useRef(false)
  // Whether the window is too low, with no keyboard over it, for the whole composer. The low-room state is the
  // composer's: it is counted in lines of the composer field's text, so a session with no composer field (a shell at
  // its prompt that the host serves no conversation) has none, at any size. There the row of agent starts, which is what
  // a person came to that screen for, stays while the terminal keeps its floor; with a keyboard up it gives way, and in a
  // short window its own measure weighs it (`session/launch-room.ts`).
  const [lowRoom, setLowRoom] = useState(false)
  // In the terminal view the composer stands in its short form until the person opens its whole form; whether its
  // field has the focus decides, with a keyboard up, whether the field or the keys stand.
  const [composerOpen, setComposerOpen] = useState(false)
  const [inComposer, setInComposer] = useState(false)
  // Whether the program's field has the focus: a hardware keyboard types into it with no software keyboard up.
  const [programFocus, setProgramFocus] = useState(false)
  // The field, and the number of lines of the draft that it does not show while it is short.
  const fieldRef = useRef<HTMLTextAreaElement | null>(null)
  const lineEnd = useRef<number | null>(null)
  const forgetLineEnd = () => { lineEnd.current = null }
  // Set by the field's change handler and cleared by the send control at the next drawing, which is the one
  // that shows the letter's change: Send taking Stop's place for it is the person's own act, and no press
  // waits for it (a draft that arrives from elsewhere does).
  const typedHere = useRef(false)
  // The press under way on Send or Stop. ONE record for the screen, outside the keyed mounts of the two
  // controls: a press that began in an earlier mount (another session shown under the finger) commits
  // nothing in the present one.
  const [sendPress] = useState(createPressRecord)
  // Give each dropped press a new key so a screen reader announces even two identical messages.
  const [dropped, setDropped] = useState<{ count: number; words: string } | null>(null)
  const onDropped = useCallback((reason: DroppedPress | null) => {
    setDropped((last) => reason === null ? null : {
      count: (last?.count ?? 0) + 1,
      words: reason === 'edit' ? EDITED_WORDS : DROPPED_WORDS
    })
  }, [])
  const [fit, setFit] = useState<{ readonly lines: number } | null>(null)
  // The fit of the field for the present form, for the one place that lays the text out again after a change of the mark.
  const refit = useRef<(() => void) | null>(null)
  const sessionRef = useRef<HTMLDivElement | null>(null)
  // The words of a dropped press are drawn only where they are whole in view, between the top of what a person sees and
  // the composer's top edge. Where they do not fit (the smallest screen at the largest text with a keyboard up leaves a
  // room of about 20 px for words that are 108 px high) no box is drawn: the line stays in the page for a screen reader
  // and the press does nothing once, as it does everywhere. The words are drawn to be measured and put away in the same
  // task, before anything is painted.
  const droppedRef = useRef<HTMLParagraphElement | null>(null)
  const fitDropped = useCallback(() => {
    const words = droppedRef.current
    if (words === null) return
    words.removeAttribute('data-unseen')
    if (words.textContent === '') return
    const box = words.getBoundingClientRect()
    const top = Math.max(0, words.closest('.m-main')?.getBoundingClientRect().top ?? 0)
    const bottom = window.visualViewport?.height ?? window.innerHeight
    const whole =
      box.top >= top - 0.5 && box.bottom <= bottom + 0.5 && box.left >= -0.5 && box.right <= window.innerWidth + 0.5
    if (!whole) words.setAttribute('data-unseen', '')
  }, [])
  useLayoutEffect(() => {
    fitDropped()
  }, [dropped, fitDropped])
  // While the words stand the room can change under them: a keyboard, the window, the page's scroll, the text's size.
  useEffect(() => {
    if (dropped === null) return undefined
    const element = sessionRef.current
    const observer = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(fitDropped)
    if (element !== null) observer?.observe(element)
    window.addEventListener('resize', fitDropped)
    window.visualViewport?.addEventListener('resize', fitDropped)
    document.addEventListener('scroll', fitDropped, { capture: true, passive: true })
    return () => {
      observer?.disconnect()
      window.removeEventListener('resize', fitDropped)
      window.visualViewport?.removeEventListener('resize', fitDropped)
      document.removeEventListener('scroll', fitDropped, { capture: true })
    }
  }, [dropped, fitDropped])
  // Where the focus goes as one of the composer's sheets closes when the control that opened it has
  // gone: the line of the newest send's state where it is drawn, or the composer's line while nothing has been
  // sent or the line is not drawn (a line that is not drawn shows no ring). Never the field, whose focus
  // raises the keyboard.
  const stateRef = useRef<HTMLParagraphElement | null>(null)
  const lineRef = useRef<HTMLDivElement | null>(null)
  const focusAfterSheet = useCallback(() => {
    const state = stateRef.current
    // Under the terminal the state stands in the group that scrolls: the group alone is scrolled to it, so that the
    // focus is not out of sight (the focus itself takes no scroll).
    const group = state?.closest<HTMLElement>('.ms-above') ?? null
    if (state !== null && group !== null) {
      const room = group.getBoundingClientRect()
      const at = state.getBoundingClientRect()
      if (at.bottom > room.bottom) group.scrollTop += at.bottom - room.bottom
      else if (at.top < room.top) group.scrollTop -= room.top - at.top
    }
    return state !== null && !state.hasAttribute('data-away') ? state : lineRef.current
  }, [])
  // The files the person took off the draft while they uploaded: what their uploads answer is
  // about files that are no longer there, and nothing is said about them.
  const removedFiles = useRef(new Set<string>())
  const target = minimumTarget(surface)
  // One scroll position per view, kept across a switch: coming back to a view you were reading
  // halfway down and finding the top of it is losing your place.
  const positions = useRef<Record<Pane, number>>({ semantic: 0, terminal: 0, output: 0 })
  const paneRef = useRef<HTMLDivElement | null>(null)
  useLinkPress(paneRef)
  useLinkFit(paneRef)

  // The clock is read once, when this screen opens. Reading it while rendering would make the
  // empty draft a different object on every render and the composer would lose what was typed.
  const [openedAtMs] = useState(() => Date.now())
  const held = composers.find((each) => each.target.sessionId === sessionId)
  // The conversation the session's agent is in now: what a draft is written for, and what it is
  // checked against before it is sent.
  const { instance: liveInstance, binding: liveBinding, capabilities } = session.agent
  const currentTarget: DraftTarget | null = useMemo(
    () =>
      liveInstance === null || liveBinding === null
        ? null
        : {
            sessionId,
            applicationInstanceId: liveInstance,
            agentBindingRevision: liveBinding.binding_revision
          },
    [sessionId, liveInstance, liveBinding]
  )
  // A draft keeps the conversation it was written for; one whose conversation moved on is
  // conflicted, and the person chooses whether it goes to the new one. Losing contact removes the
  // association, not the draft: that is derived here from the connection, as the desktop does, so
  // a host that stops answering while the phone stays in front detaches the draft as a suspension
  // does, and the text, the revision and the files are untouched.
  const draft = useMemo(() => {
    const against = againstCurrent(
      held ??
        startDraft(
          `draft-${sessionId}`,
          { sessionId, applicationInstanceId: null, agentBindingRevision: null },
          openedAtMs
        ),
      currentTarget
    )
    return connected === false ? connectionLost(against) : against
  }, [held, sessionId, openedAtMs, currentTarget, connected])
  // What a mutation about this session names: the session with its epoch, which the host reports
  // and this screen does not hold, so it is asked for when a file is picked or a path is asked for.
  const nameSession = useCallback(async (): Promise<SessionSubject> => {
    const read = await port.sessionRead({ session_id: sessionId })
    return { sessionId, sessionEpoch: read.session.session_epoch }
  }, [port, sessionId])
  const { rights: connectionRights, paired } = useHeldConnection()
  // What this screen may do is what the host decided for its opening.
  // Nothing is offered before the screen has an opening to ask the host about.
  const rights = useMemo(
    () => (opened === undefined ? null : rightsOf(opened, connectionRights)),
    [opened, connectionRights]
  )
  // Taking the program's input is the right the host checks for it; the host decides again.
  const canControl = rights?.includes('terminal.input') === true
  const [folderDismissed, setFolderDismissed] = useState(false)
  const showFolder = !folderDismissed && grantId === null && connected === true &&
    standing?.state === 'open' && standing.via !== 'share' && rights?.includes('session.view') === true
  // A file needs the host on this phone's own computer and the rights, and nothing of the agent.
  const fileOffer = useMemo(
    () => phoneAttachOffer({ connected: connected === true, paired, rights: rights === null ? null : new Set(rights) }),
    [connected, paired, rights]
  )
  // What the conversation does not show, said above what it does.
  const historyNotes = useMemo(() => {
    const notes: string[] = []
    if (session.agent.unfinished.size > 0) {
      notes.push(
        'An agent that ran here earlier is no longer read. Anything it wrote after this device last read it is not shown.'
      )
    }
    if (session.agent.gap) {
      notes.push('Some of this agent’s earlier entries were no longer kept when this device read them.')
    }
    const withheld = withheldTotal(session.agent.withheld)
    if (withheld > 0) {
      notes.push(
        `At least ${withheld} ${withheld === 1 ? 'entry is' : 'entries are'} outside what this device may see.`
      )
    }
    return notes
  }, [session.agent.unfinished, session.agent.gap, session.agent.withheld])
  // An agent that asks for approvals in its terminal says so here as it does in the desktop window.
  // Before the shell has heard from the host the screen does not say the device is not connected.
  const approvalNotice = useMemo(
    () =>
      connected === null
        ? null
        : approvalNoticeFor({
            instance:
              session.agent.instances?.find(
                (each) => each.application_instance_id === liveInstance
              ) ?? null,
            capabilities,
            binding: liveBinding,
            unread: hasUnreadRequest(session.agent.resources, liveInstance),
            connected,
            rights: rights === null ? null : new Set(rights)
          }),
    [
      session.agent.instances,
      session.agent.resources,
      liveInstance,
      capabilities,
      liveBinding,
      connected,
      rights
    ]
  )
  // What the agent and the host allow of each composer action now. An opening that is over allows
  // none of them.
  const offers = useMemo((): ComposerOffers => {
    const asked = composerOffers({
      known: session.agent.instances !== null,
      instance: composerInstance(session.agent.instances, liveInstance),
      binding: liveBinding,
      capabilities,
      rights: rights === null ? null : new Set(rights),
      noBindingReason: NO_BINDING_REASON
    })
    if (!over) return asked
    const closed = { offered: false, reason: 'Nothing more can be sent to this session from here.' }
    return { ...asked, submit: closed, queue: closed, steer: closed, interrupt: closed }
  }, [over, session.agent.instances, liveInstance, liveBinding, capabilities, rights])
  const submitOffer = offers.submit

  /**
   * Records what the person typed on top of the draft as it is stored now.
   *
   * The field's last render is not the newest draft: a rebind the host's answer set off may have
   * bound it since, and writing the render's copy back would undo that. The text is the person's,
   * and everything else is whatever the store holds, seen against the conversation the agent is in
   * now, as the field sees it: an empty draft goes with that conversation, and one that holds text
   * for another is conflicted.
   */
  const typeInto = useCallback(
    (text: string) => {
      book.setDrafts((drafts) => {
        const stored = drafts.find((each) => each.draftId === draft.draftId)
        const base = stored === undefined ? draft : againstCurrent(stored, currentTarget)
        const next = edit(base, text, Date.now())
        return [...drafts.filter((each) => each.draftId !== draft.draftId), next]
      })
    },
    [book, draft, currentTarget]
  )

  // A press on a control that takes the focus from the field keeps what the field showed in the draft,
  // until a prompt is sent from it.
  const guard = useCompositionGuard(fieldRef, typeInto, sessionId, draft.text)
  const guardCommitted = guard.committed
  const rememberField = useDraftPlace(fieldRef, busy && pane === 'semantic' && !keyboardUp, draft.attachments.length)

  /** Changes the files on this session's draft, whatever else changed it meanwhile. */
  const changeFiles = useCallback(
    (change: (files: readonly DraftAttachment[]) => readonly DraftAttachment[]) => {
      book.setDrafts((drafts) => {
        const stored = drafts.find((each) => each.draftId === draft.draftId)
        const base = stored ?? draft
        const next = { ...base, attachments: change(base.attachments) }
        return [...drafts.filter((each) => each.draftId !== draft.draftId), next]
      })
    },
    [book, draft]
  )

  /**
   * Sends a picked file to the host and keeps it on the draft.
   *
   * The platform gave the file to the page, so the page hands its bytes to native code, which
   * sends them through the same upload a dropped file takes. The file is on the draft from the
   * moment it is picked and stays there, uploading, uploaded or failed, until the person removes
   * it; no prompt is sent without it meanwhile.
   */
  const upload = useCallback(
    (picked: Picked, file: File) => {
      const localId = `file-${Date.now()}-${Math.random()}`
      changeFiles((files) => [
        ...files,
        {
          localId,
          transferId: null,
          name: picked.name,
          byteLen: picked.byteLen,
          mediaType: picked.mediaType,
          presentedAsImage: false,
          upload: 'uploading',
          acceptedUpstream: false,
          handle: null
        }
      ])
      const settle = (change: Partial<DraftAttachment>) => {
        changeFiles((files) =>
          files.map((each) => (each.localId === localId ? { ...each, ...change } : each))
        )
      }
      ask(() => readHanded(file, picked.name, surface))
        .then(async (handed) => {
          const naming = await nameSession()
          const handle = await port.attachmentUploadBytes(handed, naming)
          return { handle, naming }
        })
        .then(({ handle, naming }) => {
          settle({
            transferId: handle.transfer_id,
            name: handle.original_file_name,
            byteLen: Number(handle.byte_len),
            mediaType: handle.declared_media_type,
            presentedAsImage: handle.presented_as_image,
            upload: 'uploaded',
            handle
          })
          if (removedFiles.current.has(localId)) return
          say(`${handle.original_file_name} is uploaded and kept with this draft.`, {
            tone: 'success',
            held: { result: 'Uploaded', file: handle.original_file_name }
          })
          void paths.attach(sessionId, naming, handle)
        })
        .catch((failure: unknown) => {
          settle({ upload: 'failed' })
          if (removedFiles.current.has(localId)) return
          say(`${picked.name} was not uploaded: ${failureMessage(failure)}`, {
            tone: 'danger',
            held: { result: 'Failed', file: picked.name }
          })
        })
    },
    [changeFiles, nameSession, paths, port, say, sessionId, surface]
  )

  // One list for as long as the submissions and the session stand, so that what is drawn from it is not drawn again for
  // a render that changed neither (a key typed in the composer).
  const { submissions } = lifecycle.state
  const mine = useMemo(
    () => submissions.filter((submission) => isForSession(submission.localId, sessionId)),
    [submissions, sessionId]
  )

  // What the earlier prompts say of their drafts. The host keeps a draft that a recorded prompt named, and refuses to
  // clear it; a prompt that it performed leaves none.
  const prompts = useMemo(() => paired ? mine.map((row) => ({
    draftId: submittedDraft(row)?.draftId ?? null,
    files: mayHaveFiles(row, null) !== false,
    waiting: awaitsHost(row),
    applied: row.state === 'applied'
  })) : [], [mine, paired])
  // Remove from phone deletes the draft's marker, which can hold the only copy of the action of a press that stopped
  // before its row learnt it. The press goes on only when a row of this session that waits on the host names the
  // action, or the marker's press made a row that takes it, and the device has kept the rows; or the host has
  // settled the action. Anything else leaves the marker where it is.
  const { keepSubmissions } = lifecycle
  const holdAction = useCallback((actionId: string, original: MarkedPress | null): Hold => {
    const live = { applicationInstanceId: liveInstance, agentBindingRevision: liveBinding?.binding_revision ?? null }
    const claimed: { current: Claim } = { current: { kind: 'open' } }
    const kept = keepSubmissions((all) => {
      claimed.current = claimOf(
        all.filter((row) => isForSession(row.localId, sessionId)), actionId, original, live, receiptReads.read(actionId)
      )
      const { current } = claimed
      return current.kind === 'link'
        ? all.map((row) => row.localId === current.row.localId ? { ...row, actionId, fromMarker: true as const } : row)
        : all
    })
    const { kind } = claimed.current
    if (kind === 'open') return 'open'
    return kind === 'settled' || kept ? 'kept' : 'unsaved'
  }, [keepSubmissions, liveBinding, liveInstance, receiptReads, sessionId])

  // Over a host this phone is paired with the application owns each upload, and the composer shows
  // where it stands and what the person can do about it.
  const pairedFiles = usePairedFiles({
    busy,
    prompts,
    holdAction,
    active: paired && connected === true,
    alreadyApplied: (saved) => mine.some((entry) => {
      if (entry.state !== 'applied' || isInterruptSubmission(entry)) return false
      if (saved.submittedActionId !== null) return entry.actionId === saved.submittedActionId
      // An older window can leave an applied note but no proof of the subsequent files.
      return entry.shown?.files !== false && entry.text === draft.text &&
        entry.storedDraftId === draft.stored?.id &&
        !laterBind(entry, saved)
    }),
    sessionId,
    draft,
    nameSession,
    changeFiles,
    removed: removedFiles,
    surface
  })

  const { remember: rememberDraft, checkNotes } = pairedFiles
  const { setSubmissions, resumed } = lifecycle
  const pendingNotes = useMemo(() => mine.filter(entry => entry.state === 'applied' && entry.noteCheck), [mine])
  const canCheckNotes = paired && connected === true && standing?.state === 'open' && standing.via === 'pairing' &&
    grantId === null && rights?.includes('session.view') === true && rights.includes('files.upload') && rights.includes('agent.prompt')
  useEffect(() => {
    if (!canCheckNotes || !token) return
    const due = pendingNotes.filter(entry =>
      entry.noteCheck?.changes === account.changes && entry.noteCheck.cycle === uploads.cycle)
    if (!due.length) return
    return checkNotes(due, saved => {
      for (const entry of due) {
        if (saved.draftId !== null && !laterBind(entry, saved)) continue
        book.sendSettled(entry.localId, 'applied', {
          sessionId, text: entry.text, storedDraftId: entry.storedDraftId, storedDraftRevision: entry.storedDraftRevision,
          sentTo: entry.sentTo, pairedDraft: submittedDraft(entry) ?? null, pairedRemoved: saved.draftId === null
        })
      }
      // A retained or changed copy now requires review. A later manual Clear
      // must not turn this decision into permission to delete the note.
      setSubmissions(current => current.map(row => due.some(entry =>
        entry.localId === row.localId && entry.noteCheck === row.noteCheck
      ) ? { ...row, noteCheck: undefined } : row))
    })
  }, [pendingNotes, checkNotes, canCheckNotes, token, sessionId, account, uploads, book, setSubmissions, resumed])

  // Files bound to the draft the device keeps on a paired host go with the prompt that names it.
  const carriesFiles =
    paired &&
    draft.attachments.length > 0 &&
    draft.attachments.every((file) => pairedFiles.rows.get(file.localId)?.phase.kind === 'bound')
  // The kept draft's files are shown once its reconciliation has succeeded; until then a prompt that
  // names the draft is held (the Send button is off) and a text-only prompt is not.
  const filesShown = useSyncExternalStore(uploads.subscribe, () => uploads.ready(sessionId))
  const holdsDraft =
    paired &&
    [...pairedFiles.rows.values()].some((row) => row.sessionId === sessionId && row.phase.kind === 'bound')
  // A complete list can still have no revision after a lost answer. It can be cleared, never sent.
  const recovering = holdsDraft && filesShown && pairedFiles.interrupted
  const storedFiles = paired && draft.attachments.some((file) => file.upload === 'uploaded' && file.handle !== null)
  const mayCheck = paired && filesShown && connected === true && standing?.state === 'open' &&
    standing.via === 'pairing' && rights?.includes('session.view') === true && rights.includes('files.upload')
  const { submittedActionId, settleApplied } = pairedFiles
  // Stop still has its own status and ordinary receipt lookup. It never owns a draft.
  const pendingPrompts = unresolved(mine).filter(row => awaitsHost(row) && !isInterruptSubmission(row))
  const filesFor = (entry: Submission) => mayHaveFiles(entry, filesShown ? holdsDraft : null)
  const inFlight = pendingPrompts.filter(filesFor)
  const interrupted = paired && (pendingPrompts.some(entry => filesFor(entry) === null) ||
    inFlight.some(entry => entry.state === 'unknown' && entry.actionId === null))
  const tracked = submittedActionId
    ? mine.find(entry => entry.actionId === submittedActionId)
    : paired ? inFlight.filter(entry => entry.actionId !== null).at(-1) : undefined
  const receiptId = submittedActionId ?? tracked?.actionId ?? null
  // Only the press ID that native saved can link an interrupted local row to a receipt.
  // A different opening can have the same exact draft and attachment list.
  const original = pairedFiles.original
  const matches = original ? mine.filter(row => row.localId === original.localId) : []
  const candidate = matches.length === 1 ? matches[0] : undefined
  // The same checks let Remove from phone give the row the action before the marker goes (`holdAction`).
  const correlated = tracked ? null : rowOfPress(mine, original, {
    applicationInstanceId: liveInstance, agentBindingRevision: liveBinding?.binding_revision ?? null
  })
  const authorised = paired && connected === true && standing?.state === 'open' && standing.via === 'pairing' &&
    rights?.includes('session.view') === true && rights.includes('files.upload') && rights.includes('agent.prompt') &&
    grantId === null
  // Losing permission to read the receipt cannot authorise a repeat.
  const onTrackedReceipt = useRef<(
    localId: string, receipt: Parameters<typeof applyReceipt>[1], statusOnly: boolean, original?: Submission
  ) => void>(null)
  const restored = useDraftReceipt(
    sessionId, token, pairedFiles.discardPending ? null : receiptId,
    authorised && (tracked !== undefined || !candidate || agentRead), tracked?.state === 'applied', tracked !== undefined,
    (receipt, statusOnly) => {
      if (tracked && awaitsHost(tracked)) {
        onTrackedReceipt.current?.(tracked.localId, receipt, statusOnly)
      } else if (correlated && !statusOnly && (receipt.state === 'applied' || receipt.state === 'refused' ||
        receipt.state === 'rejected') && receipt.method === methodOf(correlated)) {
        onTrackedReceipt.current?.(correlated.localId, receipt, false, correlated)
      } else if (receipt.state === 'applied' && !statusOnly) {
        settleApplied(receipt.action_id, tracked, (pairedRemoved) => {
          if (tracked?.state === 'applied' && tracked.actionId === receipt.action_id) {
            book.sendSettled(tracked.localId, 'applied', {
              sessionId, text: tracked.text, storedDraftId: tracked.storedDraftId,
              storedDraftRevision: tracked.storedDraftRevision, sentTo: tracked.sentTo,
              pairedDraft: submittedDraft(tracked) ?? null, pairedRemoved
            })
          }
        })
      }
    }
  )
  // A restored row stays unknown until a final result. Check the live reads as well,
  // including inline messages and the native marker of an interrupted file prompt.
  const receiptIds = [...pendingPrompts.map(row => row.actionId), receiptId].filter((id): id is string => !!id)
  const receiptVersion = useSyncExternalStore(receiptReads.subscribe, () => receiptReads.version(receiptIds))
  const processing = receiptReads.processing(receiptIds)
  const processingWords = 'The host is still processing the earlier prompt.'
  const { remember: checkedHere } = restored
  const restoringFiles = restored.held || interrupted
  const lockFiles = restoringFiles && (!tracked || !authorised || interrupted)
  const canOverride = restored.canRelease && !interrupted && pendingPrompts.every(row => row.actionId === receiptId)
  const receiptWarning = !authorised && restoringFiles ? 'The earlier prompt is unconfirmed. Reopen with permission to check it.'
    : processing ? processingWords
    : restored.warning ?? (interrupted ? 'The earlier prompt is unconfirmed. Sending again could run it twice.' : null)
  const checkFiles = mayCheck && (!restored.held || pairedFiles.discardPending) && (pairedFiles.checkRequired || pairedFiles.interrupted)
  const checkPress = useTurnPress(checkFiles && !busy && !pairedFiles.checking
    ? JSON.stringify([sessionId, token, pairedFiles.checkTarget]) : null)
  const clearNotice = pairedFiles.heldAfterDelivery ? 'Check the saved files before sending again.' : pairedFiles.discardPending
    ? pairedFiles.discardUnknown ? 'Clear is pending. An earlier Clear is unconfirmed.' : 'Clear is pending.'
    : pairedFiles.discardUnknown ? 'An earlier Clear is unconfirmed.' : pairedFiles.checkRequired ? 'Check the changed draft files.'
      : pairedFiles.interrupted ? 'The host has not confirmed this draft. Your text and files stay here.' : null
  // Remove from phone needs no host answer, receipt or review: the draft's own state offers it.
  const removePress = useTurnPress(pairedFiles.canRemove && !busy && !pairedFiles.checking
    ? JSON.stringify([sessionId, token, pairedFiles.removal.target]) : null)
  const clearing = mayCheck ? pairedFiles.review : null
  if (!mayCheck && pairedFiles.review) pairedFiles.dismissReview()

  // A review belongs to this opening and account. Keep no copy of the file names.
  const [review, setReview] = useState<{ current: () => boolean } | null>(null)
  const currentReview = review !== null && review.current() && filesShown && connected === true && paired &&
    standing?.state === 'open' && rights?.includes('session.view') === true
  const reviewing = currentReview && standing.via === 'pairing' && grantId === null &&
    rights.includes('files.upload') && rights.includes('agent.prompt')
  // A share or a restricted pairing cannot review the other opening's list.
  const withheld = currentReview && !reviewing
  if (review !== null && !currentReview) setReview(null)
  const heldForFiles = (lockFiles && !canOverride) || withheld || pairedFiles.checkRequired || (holdsDraft && pairedFiles.shown === null) ||
    ((holdsDraft || storedFiles) && !filesShown)

  // A draft written before the agent was read keeps the first conversation it learns, so that a
  // later move is a conflict rather than a new conversation the text follows.
  // It is applied to the draft as the book holds it when this runs, not to the copy this render
  // saw: a write that was answered since has given the draft its stored version, and putting the
  // older copy back would undo that.
  useEffect(() => {
    if (held === undefined) return
    book.setDrafts((drafts) =>
      drafts.map((each) =>
        each.draftId === held.draftId ? adoptFirstTarget(each, currentTarget) : each
      )
    )
  }, [held, currentTarget, book])

  // A surface read can reach the page before the loss and recovery it followed.
  // These are separate feeds. Never compare a host revision with a session revision.
  const quoted = useRef<{ token: string; shortcut: number; host: number; session: number } | null>(null)
  const claim = useCallback((read: LaunchSurfaceReading | null) => {
    if (!token || read?.state !== 'served' || read.host_revision === undefined || read.session_revision === undefined) return null
    const attempt = newShortcut(read)
    if (attempt) quoted.current = { token, shortcut: attempt.shortcut, host: read.host_revision, session: read.session_revision }
    return attempt
  }, [token])
  const olderLoss = useCallback((state = port.connectionLatest(), resynced = false) => {
    const record = openings.get(sessionId)
    const stamp = quoted.current
    if (!state || !record || stamp === null || record.token !== token || stamp.token !== token) return false
    const own = record.standing
    const lostSession = own?.state !== 'open' || !own.actions.includes('terminal.input') || !own.includes_live_screen
    const lostHost = resynced || !state.connected || state.contact.state === 'out_of_contact' ||
      (record.held?.via !== 'share' && !state.rights?.includes('terminal.input'))
    if (lostSession && record.sessionRevision > stamp.session) return false
    if (lostHost && state.revision > stamp.host) return false
    return lostSession || lostHost
  }, [openings, port, sessionId, token])
  // A return to live can finish between a late loss and its recovery. Only the press
  // that already quoted the recovery may finish then. Manual input still needs current rights.
  const mayControl = useCallback((pending: number | null) =>
    canControl || (pending !== null && quoted.current?.shortcut === pending && olderLoss()), [canControl, olderLoss])

  // The terminal's grid: as many cells as its surface shows at the current zoom.
  const grid = useTerminalGrid()

  // The terminal's surface is drawn, and its view is open, while the pane is the terminal and the
  // opening includes the live screen: this is the one condition for both, and for the watch on the
  // surface below. The view closes when the person goes back to the conversation, when the opening
  // ends or is replaced, or when the session changes.
  const terminalShown = pane === 'terminal' && showsLiveScreen
  const {
    state: terminal,
    frame,
    slow,
    resize,
    again,
    openingKey,
    currentVisit,
    shift,
    room,
    moving,
    movingSlow,
    roomNow,
    pan,
    live,
    movable,
    atLive,
    control,
    takeControl,
    cancelShortcut,
    lookAround,
    toProgram,
    controlTake,
    currentShortcut,
    refuse,
    unsent,
    launch,
    inputs,
    stamp,
    note,
    closed: terminalClosed
  } = useTerminalView(
    port,
    sessionId,
    grid.measure,
    terminalShown,
    token,
    mayControl,
    useKeptPlace(sessionId)
  )
  const mode = modeOf(control)
  const controlling = control?.state === 'controlling'
  // Control taken and control ended are each said once, here: the words that stand on the screen for
  // them (the view's mode words) are not live.
  useSessionSay(controlling, 'control-taken', 'control-ended')
  const cannotControl = rights !== null && !canControl && !over
  // A lease the person holds is given back when the opening no longer lets them type: the keys, the
  // program's keyboard and the wheel all stop with it, and the view says so.
  useEffect(() => {
    if (controlling && rights !== null && !rights.includes('terminal.input') && !olderLoss()) lookAround()
  }, [controlling, rights, lookAround, olderLoss])
  const viewEnded = terminal?.state === 'ended'
  // While the view controls the program, the field's place holds the program's keyboard.
  const typingToProgram = pane === 'terminal' && controlling && canControl
  // The person types to the program while its field has the focus, with a software keyboard or a hardware one. A field
  // that goes from the page does not always say that it lost the focus, so the focus is forgotten with the field.
  const inProgram = typingToProgram && programFocus
  const [typedToProgram, setTypedToProgram] = useState(typingToProgram)
  if (typedToProgram !== typingToProgram) {
    setTypedToProgram(typingToProgram)
    if (!typingToProgram) setProgramFocus(false)
  }

  // What a press on a terminal key begins under: this session and the control held now. A press that
  // ends under another one (the control lost and taken again between) sends nothing.
  const pressOrigin = useCallback((): PressOrigin => ({ session: sessionId, take: controlTake() }), [sessionId, controlTake])

  // What the terminal keys hold for the next key, which that key takes: a modifier held for one key
  // is let go as it does. Kept at each commit and as each key takes it, so no key reads it stale.
  const latchNow = useRef(latch)
  useLayoutEffect(() => {
    latchNow.current = latch
  }, [latch])
  const takeLatch = useCallback((): Latch => {
    const now = latchNow.current
    const next = afterKey(now)
    if (next.ctrl !== now.ctrl || next.alt !== now.alt || next.shift !== now.shift) {
      latchNow.current = next
      setLatch(next)
    }
    return now
  }, [])
  const latched = useCallback((): Latched => {
    const now = takeLatch()
    return { control: holds(now, 'ctrl'), alt: holds(now, 'alt') }
  }, [takeLatch])
  // A composition is sent only where it ends in the field that still has the focus under the control it
  // began with; each way out that the screen makes (a view or the output shown, the way back, the keyboard
  // lowered) drops what is open, in its own handler. The tray takes no focus and is no way out: a word
  // composed while it opens or closes is sent when it ends.
  const { attach, composing, toggle, drop } = useProgramKeyboard({
    controlTake,
    toProgram,
    refuse,
    apple: surface === 'ios',
    androidSwitchId: surface === 'android' ? modeButtonId : null,
    latched,
    dropLeftComposition: true
  })
  // A pane that changes by anything other than those handlers (the route) is a way out too.
  useEffect(() => {
    drop()
  }, [pane, drop])
  const change = useCallback(
    (next: View) => {
      drop()
      changeView(next)
      if (next !== view) onViewChange?.(next)
    },
    [drop, changeView, view, onViewChange]
  )
  const openOutput = useCallback(() => {
    drop()
    openOutputView()
  }, [drop, openOutputView])
  const goBack = useCallback(() => {
    drop()
    onBack()
  }, [drop, onBack])
  const terminalAttachmentSummary =
    terminal !== null && terminal.state !== 'ended' ? terminal.attachment : null
  const presented =
    terminalAttachmentSummary === null ? null : presentationOf(terminalAttachmentSummary)
  const terminalWaiting = terminal?.state === 'waiting'
  const terminalPosition =
    (terminalWaiting && (frame === null || slow)) || movingSlow
      ? WAITING
      : frame === null
        ? null
        : placeOf(frame)

  // Where the floor binds the body scrolls, and its end, where the program's last row is, stays in view.
  const bodyRef = useRef<HTMLDivElement | null>(null)
  useLayoutEffect(() => {
    const body = bodyRef.current
    if (body === null || pane !== 'terminal') return undefined
    return keepEnd(body)
  }, [pane])

  // The document measures how much of the screen a software keyboard covers (`--keyboard`). Under
  // the session there is already the shell's padding and its tab bar, which keeps clear of the
  // home indicator, and a keyboard covers those first: the composer is lifted by what it covers
  // beyond them and no more, and while it covers any of the session the terminal's bar yields to
  // the terminal, its keys and the field. The session's own height, in lines of the field's text,
  // decides with the keyboard whether the composer has its short form (`data-composer='line'`): a
  // session not laid out, with no height at all, is taken to be roomy.
  useLayoutEffect(() => {
    const element = sessionRef.current
    if (element === null) return
    const root = document.documentElement
    // The keyboard's height the composer's extra lift was worked out for.
    let liftedFor = 0
    let lastLineHeight = 0
    let wasOpen = false
    // Whether the last measure found a keyboard over the session.
    let wasUp = false
    let hadFiles = false
    let settleTimer = 0
    const moved: Position = { area: null, top: 0 }
    // Where an area is to be put back once the session has its whole layout again.
    let pending: Position = { area: null, top: 0 }
    const cover = (again = true) => {
      const style = getComputedStyle(root)
      const covered = parseFloat(style.getPropertyValue('--keyboard')) || 0
      // What lies under the session is measured in the shell's own terms, from where the session
      // ends to where the shell does, as the page lies unscrolled: the shell follows the visual
      // viewport when the page is panned, so a distance to the window's edge would count the pan,
      // and the session moves up by whatever its scrolling area has scrolled.
      const shell = element.closest<HTMLElement>('.m-shell')
      const edge = shell === null ? window.innerHeight : shell.getBoundingClientRect().bottom
      const scrolled = element.closest<HTMLElement>('.m-main')?.scrollTop ?? 0
      const under = Math.max(0, edge - (element.getBoundingClientRect().bottom + scrolled))
      element.style.setProperty('--under-session', `${under}px`)
      const native = root.hasAttribute('data-native-ime')
      const open = native || covered > 0
      const up = native || covered > under
      // Keep the last inset until the chat leaves its keyboard layout. Dropping it first
      // briefly enlarges the pane and the browser reports the clamp as a reader scroll.
      if (up) element.style.setProperty('--chat-keyboard', `${covered}px`)
      // A keyboard lowered with its field still holding the focus (Android's Back) ends the input method's
      // composition, and the field would send it: the word is dropped, as it is where the focus leaves.
      if (wasUp && !up && document.activeElement?.hasAttribute('data-program-keyboard') === true) drop()
      wasUp = up
      keyboardCover.current = up
      setKeyboardUp(up)
      // The window is low when the session holds fewer lines of the field's text than the style file's
      // room says: the composer then has its short form, as it has while a keyboard is up.
      const room = parseFloat(getComputedStyle(element).getPropertyValue('--composer-low-room'))
      const field = element.querySelector<HTMLElement>('.m-composer textarea:not([data-program-keyboard])')
      const line = field === null ? 0 : parseFloat(getComputedStyle(field).lineHeight)
      // A text-size change can leave both the frame and the count button the same width.
      // The line height comes from the type alone, so refitting cannot change it.
      if (line > 0 && line !== lastLineHeight) {
        lastLineHeight = line
        refit.current?.()
      }
      // What shows of the session is what lies above the keyboard, and no more than the session is. The part of the
      // session that the page has scrolled up under the top bar is not shown: the box's top is taken no higher than the
      // top of the area that scrolls it.
      const box = element.getBoundingClientRect()
      const scrollerTop = element.closest<HTMLElement>('.m-main')?.getBoundingClientRect().top ?? box.top
      const shows = Math.min(box.bottom, edge - covered) - Math.max(box.top, scrollerTop)
      setLowRoom(room > 0 && line > 0 && element.clientHeight > 0 && shows < room * line)
      // A session too tall for the room above the keyboard scrolls, and the field being typed into is
      // scrolled to rest on the keyboard's top edge, since the platform's own scroll to it is undone
      // with the shell's pan. What the areas that hold it cannot scroll by is room the composer lacks
      // under the field: it is added to the composer's lift, and taken from it again when the field
      // is higher than it need be. Once the keyboard is gone, what was scrolled is put back.
      if (covered !== liftedFor || open !== wasOpen) {
        wasOpen = open
        liftedFor = covered
        element.style.removeProperty('--lift-more')
        if (!open) {
          // The session is still laid out for the keyboard for one more render (the dock lies against
          // the terminal), and a position that room cannot hold is cut: what was cut is put back once
          // the session is whole again, below.
          pending = { area: moved.area, top: moved.top }
          putBack(moved)
        } else {
          pending = { area: null, top: 0 }
        }
      }
      if (!open && pending.area !== null && !element.hasAttribute('data-keyboard')) {
        pending.area.scrollTop = pending.top
        pending = { area: null, top: 0 }
      }
      // Only a field rests on the keyboard's edge. A press on a button takes the focus too, and a scroll
      // of the page then would carry the button from under the finger before it lifts. In the terminal
      // view no field is lifted: the foot rests on the keyboard by its own padding, and the body above
      // it is the one thing that scrolls.
      const typing = document.activeElement
      const scroller = element.closest<HTMLElement>('.m-main')
      // Undo the scroll to Remove only when the last file leaves the composer.
      // Later focus and resize events must keep the scroll to Send.
      const hasFiles = element.querySelector(':scope > .m-composer .m-attachments') !== null
      const removedLastFile = hadFiles && !hasFiles
      hadFiles = hasFiles
      if (removedLastFile && !open && scroller !== null && scrolled > 0 && element.dataset.pane === 'semantic') {
        const foot = element.querySelector(':scope > .m-composer')?.getBoundingClientRect()
        if (foot !== undefined && foot.bottom + scrolled <= scroller.getBoundingClientRect().bottom + 0.5) {
          scroller.scrollTop = 0
        }
      }
      if (
        open &&
        shell !== null &&
        scroller !== null &&
        element.getAttribute('data-pane') !== 'terminal' &&
        typing instanceof HTMLElement &&
        typing.matches('textarea, input') &&
        !typing.hasAttribute('data-no-lift') &&
        typing.closest('.m-composer') !== null
      ) {
        const more = parseFloat(element.style.getPropertyValue('--lift-more')) || 0
        // The foot of the composer's whole line rests on the keyboard's edge, not the foot of the field:
        // where the controls stand under the field they are what lies nearest the keyboard.
        const resting = typing.closest<HTMLElement>('.ms-composer-line') ?? typing
        // The keyboard's top edge, or the foot of the scrolling area when the keyboard is shorter
        // than what lies under it (a suggestion bar over the tab bar): the field is not taken
        // below what the area shows. What a scroll cannot close, because the area's range ends
        // a fraction short of the field's place (a whole-pixel engine), is closed by the lift.
        holdOnEdge(resting, Math.min(edge - covered, scroller.getBoundingClientRect().bottom), scroller, moved, more, (lift) =>
          element.style.setProperty('--lift-more', `${lift}px`)
        )
      }
      // A keyboard can scroll the controls during a resize, after a notice
      // has measured the previous layout but before the next scroll event.
      if (scroller !== null && scroller.scrollTop !== scrolled) {
        scroller.dispatchEvent(new Event('readerplacechange', { bubbles: true }))
      }
      // A keyboard takes some time to come up, and the platform pans the page and shrinks its
      // viewport in steps while it does: whatever was worked out in the middle of that is worked out
      // again once nothing has changed for a moment, so it is the final layout the field rests in.
      window.clearTimeout(settleTimer)
      if (again) settleTimer = window.setTimeout(() => cover(false), KEYBOARD_SETTLE_MS)
    }
    cover()
    const resized = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(() => cover())
    resized?.observe(element)
    // What the composer holds changes after the keyboard has settled. The field's rest is worked out again
    // for that, as it is for the keyboard. The body is watched, not the composer: the lift is the
    // composer's own padding, so working the rest out never changes what is watched.
    const body = element.querySelector('.m-composer-body')
    if (body !== null) resized?.observe(body)
    // The keyboard's measure is written on the document's own style.
    const written = new MutationObserver(() => cover())
    written.observe(root, { attributes: true, attributeFilter: ['style', 'data-native-ime'] })
    const onResize = () => cover()
    window.addEventListener('resize', onResize)
    // A field that takes the focus while a keyboard is up is lifted as one that was there before it.
    document.addEventListener('focusin', onResize)
    return () => {
      window.clearTimeout(settleTimer)
      // The shell's scrolling area outlives the session: what this session scrolled it by is undone, so the
      // next view does not open on it.
      putBack(moved)
      resized?.disconnect()
      written.disconnect()
      window.removeEventListener('resize', onResize)
      document.removeEventListener('focusin', onResize)
    }
    // A change of view starts the lift over. The terminal view works out no lift of its own, so what the conversation
    // worked out for its field (the extra lift, and the scroll that put the field on the keyboard's edge) must not
    // stand there when the keyboard's height is the same across the change: the cleanup puts the scroll back and
    // the run takes the extra lift off, in the same commit, before the view is drawn.
  }, [pane, drop])

  // Restoring the position happens after the view has drawn, which is the only moment the element
  // is tall enough to be scrolled to where it was. The conversation holds its own place (the end, or a row
  // and its offset), which a number of pixels cannot keep while rows come and change.
  useEffect(() => {
    const element = paneRef.current
    if (!element || pane === 'semantic') return
    element.scrollTop = positions.current[pane]
  }, [pane])

  const remember = () => {
    const element = paneRef.current
    if (element) positions.current[pane] = element.scrollTop
  }

  // Output sits above the selected view and below any sheet. Back and the close button return to the same pane.
  const closeOutput = () => {
    remember()
    drop()
    closeOutputView()
    paneRef.current?.focus({ preventScroll: true })
  }
  useBackItem(BACK_LAYER.page, output, closeOutput)

  const showTerminal = () => {
    remember()
    change('terminal')
  }

  // The switch's slot, where the focus of an armed start's show is put.
  const switchRef = useRef<HTMLDivElement | null>(null)
  // A start of the palette, and the palette's own act, show the terminal by the switch's own path and the focus
  // goes where the switch's act leaves it: on its Terminal tab. The control that held it goes with the
  // conversation, and the focus would be lost.
  const showTerminalOnTab = () => {
    showTerminal()
    focusViewTab(switchRef.current, 'terminal')
  }
  // After the armed start's launch the focus goes where the person turns to the program next: the terminal's own
  // keyboard. It moves only where it still stands on the Terminal tab (where the start's show put it) or on nothing,
  // so a person who put it elsewhere while the start waited keeps it there; and, as the row does, it moves after the
  // row has left, since the launch takes the row away.
  const programFocusOwed = useRef(false)
  const focusProgram = () => {
    programFocusOwed.current = true
  }

  // The conversation's palette of agent starts, read on the session's own link while it is wanted. A start
  // pressed there is made by the terminal: one owner arms it, shows the terminal, takes control only where
  // the terminal view's own read says that nobody holds the input, and makes the launch on the view's link.
  const paletteWanted = pane === 'semantic' && settled && !over && !bound && liveScreen !== false
  // Each visit of the conversation where the palette is wanted is a new one, and so is each return of contact within
  // it, counted while drawing so that no drawing of a visit holds the answer of an older one.
  const inContact = connected === true
  const [visit, setVisit] = useState({ wanted: false, contact: false, number: 0 })
  if (visit.wanted !== paletteWanted || visit.contact !== inContact) {
    const fresh = paletteWanted && (!visit.wanted || (inContact && !visit.contact))
    setVisit({ wanted: paletteWanted, contact: inContact, number: visit.number + (fresh ? 1 : 0) })
  }
  // Retire a pending confirmation synchronously. A lost right can return before React renders.
  const [setupOffline, setSetupOffline] = useState(false)
  const currentSetup = useRef(0)
  const [setupGeneration, setSetupGeneration] = useState(0)
  // Each visit of the setup has its own key. What its look found of the agents' programs belongs to that visit: the
  // answer of an earlier visit of the same opening stands only until this visit's own look answers or fails, so that no
  // start stays hidden after the visit that hid it.
  const setupKey = JSON.stringify([sessionId, token, visit.number, setupGeneration])
  const setupOpenings = useMemo(() => ({
    tokenOf: (id: string) => currentSetup.current === setupGeneration ? openings.tokenOf(id) : undefined
  }), [openings, setupGeneration])
  // Where the setup may be read: the sheet's rule, and the terminal view's own look is made under it too.
  const mayLook = inContact && !setupOffline && paired && standingOpen && standing.via === 'pairing' &&
    grantId === null && showsLiveScreen && rights?.includes('host.manage') === true
  // One look for each visit, shared by both views: the conversation's sheet makes it as part of its read, and where the
  // terminal view stands with no answer for the visit, the view makes it, so its row hides the agents whose program
  // was not found without the conversation having been shown. Until the look answers or fails, a visit draws from the
  // opening's last answer, and from none where the opening has none: then no start is drawn at all.
  const terminalLook = mayLook && pane === 'terminal' && !viewEnded && !over
  const { notFound, looked, report: reportNotFound } = useSetupLook({
    port,
    session: sessionId,
    opening: token,
    openings: setupOpenings,
    key: setupKey,
    makes: terminalLook,
    wanted: mayLook && (paletteWanted || terminalLook)
  })

  // The row of agent starts in the terminal's foot, read on the terminal view's own link. It draws the offers that the
  // palette draws: the ones whose program the setup's look did not find are left out of both.
  const chips = useLaunchChips({
    claim,
    launch,
    inputs,
    stamp,
    controlState: control?.state ?? null,
    controlNumber: control?.number ?? null,
    holdsRight: canControl,
    typing: typingToProgram,
    terminal: pane === 'terminal' && !viewEnded && !over,
    connected: connected === true,
    notFound,
    waiting: terminalLook && !looked
  })
  useEffect(() => {
    if (!programFocusOwed.current || chips.drawing.kind === 'row') return
    programFocusOwed.current = false
    const standing = document.activeElement
    if (standing !== null && standing !== document.body && standing !== viewTab(switchRef.current, 'terminal')) return
    switchRef.current
      ?.closest<HTMLElement>('.m-session')
      ?.querySelector<HTMLElement>('[data-program-keyboard]')
      ?.focus()
  })
  // What a read answers belongs to the function that made it: `visit.number` makes a new function for each visit and
  // each return of contact, so no start is lit before that read's own answer has arrived. A read first waits for the
  // close of the terminal view, whose link may still hold the input: for one cadence of the palette's reading at most,
  // and for each close once. The computer can still name the closed view as the holder for a short time.
  const [waitForClose] = useState(closeWaiter)
  const paletteRead = useMemo(
    () => token === undefined ? null : async () => {
      await waitForClose(terminalClosed())
      return port.launchSurface({ session_id: sessionId }, token)
    },
    // The number is not read in the function: it only makes the function new.
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [port, sessionId, token, terminalClosed, waitForClose, visit.number]
  )
  const paletteReads = useLaunchSurface(port, paletteWanted ? paletteRead : null, 0)
  const paletteReading = paletteWanted ? paletteReads.reading : null
  const start = useAgentStart({
    claim,
    olderLoss,
    openingKey,
    currentVisit,
    paletteReading,
    session: sessionId,
    opening: token ?? null,
    pane,
    over,
    viewEnded,
    control,
    canControl,
    connected: connected === true,
    unreadHost,
    inputsSubmitted: inputs.rendered.submitted,
    chips,
    takeControl,
    cancelShortcut,
    showTerminal: showTerminalOnTab,
    onLaunched: focusProgram,
    say
  })
  const { interrupt } = start
  useLayoutEffect(() => {
    let setupAllowed = false
    let inputAllowed = false
    const check = (state = port.connectionLatest(), resynced = false) => {
      const record = openings.get(sessionId)
      const offline = state?.contact.state === 'out_of_contact'
      setSetupOffline(offline)
      const rights = !offline && state?.connected && record && record.token === token ? rightsOf(record, state.rights) : null
      const input = rights?.includes('terminal.input') === true
      if ((resynced || !input) && !olderLoss(state, resynced)) interrupt()
      // Setup can be offered without terminal input when there are no launch offers.
      const permitted = Boolean(state?.paired && record?.standing?.state === 'open' &&
        record.standing.via === 'pairing' && record.standing.includes_live_screen && rights?.includes('host.manage'))
      if (setupAllowed && (!permitted || resynced || (inputAllowed && !input))) {
        currentSetup.current += 1
        setSetupGeneration(currentSetup.current)
      }
      setupAllowed = permitted
      inputAllowed = input
    }
    const stopOpening = openings.subscribe(check)
    const stopConnection = port.watchConnection(check, () => check(null))
    return () => {
      stopOpening()
      stopConnection()
    }
  }, [interrupt, olderLoss, openings, port, sessionId, token])

  useLayoutEffect(() => {
    // Registration is asynchronous. A previous cleanup must only remove its own listener.
    let current = true
    const pauses = watch([port.onShortcutPause((foreground) => {
      if (current) interrupt(foreground)
    })])
    return () => {
      current = false
      pauses.stop()
    }
  }, [interrupt, port])
  // What the bound agent says of its own terminal commands: the read is of the instance that is live now, and the
  // agent's name is the one its start control shows.
  const terminalRead = session.agent.terminalCommands
  const terminalCommands =
    terminalRead !== null &&
    terminalRead.instance === liveInstance &&
    terminalRead.reading.revision === liveBinding?.binding_revision
      ? terminalRead.reading
      : null
  const plugin = session.agent.instances?.find((each) => each.application_instance_id === liveInstance)?.plugin_id ?? null
  const agentName = useAgentLabel(
    port,
    currentTarget,
    token,
    plugin,
    // A cached list can precede the new session link. Name it only after this visit confirms the agent.
    turnConfirmed && terminalCommands?.state === 'listed'
  )
  const stale = paletteReading?.state === 'served' && paletteReading.foreground < start.foreground
  const staleTerminal = chips.reading?.state === 'served' && chips.reading.foreground < start.foreground
  const refreshTerminal = chips.again
  useEffect(() => {
    if (staleTerminal) refreshTerminal()
  }, [staleTerminal, start.foreground, refreshTerminal])
  const refreshPalette = paletteReads.again
  useEffect(() => {
    if (stale) refreshPalette()
  }, [stale, start.foreground, refreshPalette])
  const describesVersion = terminalCommands?.state === 'listed' || terminalCommands?.state === 'build_not_qualified'
  const offeredPalette = paletteOf({
    // A failed snapshot confirms neither the command list nor the version warning.
    settled: settled && (!describesVersion || turnConfirmed),
    over,
    liveScreen,
    bound,
    served: served.served,
    reading: paletteReading,
    unread: paletteWanted ? paletteReads.unread : null,
    holdsRight: canControl,
    connected,
    unreadHost,
    terminalCommands,
    agentName,
    notFound
  })

  const checked = stale && offeredPalette.kind === 'starts'
    ? { ...offeredPalette, lit: false, words: 'Checking the terminal.', act: false }
    : offeredPalette

  const setup =
    paletteWanted &&
    mayLook &&
    start.armed === null &&
    !chips.flying
      // A credential prompt can pause Android without taking it out of the foreground.
      ? stale || (paletteReads.reading === null && paletteReads.unread !== null)
        ? undefined
        : (checked.kind === 'no-offer' || (checked.kind === 'starts' && checked.lit))
          ? setupPrompt(paletteReads.reading)
          : null
      : null

  // Where the setup sheet is to make the visit's look, no start is drawn before the look has answered or failed: the
  // agents that it takes out would leave the others to move under the finger. The sheet mounts under `checked`, so
  // its look comes whatever is drawn here.
  const palette = mayLook && paletteWanted && setup !== null && !looked && checked.kind === 'starts'
    ? ({ kind: 'waiting' } as const)
    : checked

  const send = useCallback(
    (
      action: ComposerAction,
      text: string,
      retry?: {
        readonly quote: Supersession | null
        readonly mark: string | undefined
        readonly cycle: number
        readonly independent?: { target: DraftTarget; current: () => boolean; dispatched: () => void }
      }
    ) => {
      // A prompt, sent or queued, names the draft the device keeps when that draft holds files, so it
      // waits until the draft's files are shown: it would carry files the person has not seen. A
      // text-only prompt carries none and does not wait. A steer and an interrupt carry no files.
      // The new field sends its own text. It cannot claim the held note or name its files.
      const independent = retry?.independent
      if (independent && !independent.current()) return
      if ((action === 'submit' || action === 'queue') && receiptReads.processing(receiptIds)) return
      const prompts = !independent && (action === 'submit' || action === 'queue')
      if (action !== 'interrupt' && ((restoringFiles && !(retry && canOverride) && !independent) ||
        withheld || pairedFiles.checkRequired)) return
      // The file cards are drawn in composer order, followed by the uploads found on this device.
      const shown = prompts && paired
        ? boundFiles(sessionId, draft.attachments, pairedFiles.rows, pairedFiles.found)
        : []
      const pairedDraft = shown.length > 0
      if (pairedDraft && (pairedFiles.checking || !uploads.ready(sessionId))) return
      if (prompts && paired && !pairedDraft && [...uploads.snapshot().values()].some(
        (row) => row.sessionId === sessionId && row.phase.kind === 'bound'
      )) return
      const filesAtPress = shown.flatMap((row) => row.handle?.transfer_id ? [row.handle.transfer_id] : [])
      const expected = pairedFiles.shown && filesAtPress.length === shown.length && new Set(filesAtPress).size === shown.length
        ? { ...pairedFiles.shown, transferIds: filesAtPress }
        : null
      const fileTurn = pairedDraft ? uploads.promptTurn(sessionId) : null
      // Text that goes inline is held to what one prompt carries, as the desktop holds it: it is
      // kept where it is, and the person is told. A prompt that names the draft the device keeps
      // carries the draft's text, which the application answers for.
      if (action !== 'interrupt' && !pairedDraft && promptTextProblem(text) === 'too-long') {
        say('That is longer than one prompt carries. It is kept here.', 'danger')
        return
      }
      // An interrupt is the one action nothing else on this screen holds back, and it sends only once
      // at a time: its second press names the turn the first has already ended.
      if (action === 'interrupt') {
        if (interrupting.current) return
        interrupting.current = true
      }
      // A prompt that goes ahead empties the field when the host answers: that is no drop of marked text,
      // and nothing of what the field showed at the press is put back.
      if (prompts) guardCommitted()
      // The opening this send is made under. Its answer may come after the screen has opened the
      // session again, and then it settles its own record and nothing the new opening shows.
      const opening = openings.tokenOf(sessionId)
      const stillHere = () => openings.isCurrent(sessionId, opening)
      // What the action is made against. A prompt and a steer go to the conversation the person
      // wrote them for, at the binding revision they wrote them at: the host refuses them if that
      // conversation has moved on since. An interrupt carries no text, and names the conversation as
      // it is now.
      const { applicationInstanceId: instance, agentBindingRevision: revision } =
        action === 'interrupt'
          ? {
              applicationInstanceId: liveInstance,
              agentBindingRevision: liveBinding?.binding_revision ?? null
            }
          : independent?.target ?? draft.target
      // The session is in the identity, so one session's outcome is never shown under another.
      const submission: Submission = {
        composerAction: action,
        ...queued(
          localId(sessionId),
          action === 'interrupt' ? INTERRUPT_LABEL : text.slice(0, 60),
          receiptReads.stamp(),
          action === 'interrupt' ? '' : text
        ),
        sentTo: { applicationInstanceId: instance, agentBindingRevision: revision },
        opening,
        grantId: openings.get(sessionId)?.grantId ?? null,
        // What the conversation draws of this send: the row it followed and whether it carried files or was queued.
        // Written here once and read by nothing that decides about the send. An interrupt is no row.
        ...(action === 'interrupt'
          ? {}
          : {
              shown: {
                after: lastRow,
                files: !independent && (draft.attachments.length > 0 || pairedDraft),
                queued: action === 'queue'
              }
            })
      }
      // The revision the person submitted. Anything typed after it is a newer draft, and a late
      // answer about the older one must not take it away.
      const submittedRevision = draft.revision
      // A prompt is taken off the composer once the host has it; a steer leaves what was written
      // where it is, and an interrupt has nothing written. The stored draft of a prompt is brought up
      // to what is being sent and held as it is until the prompt ends, so a refusal or an outcome
      // nobody knows leaves it kept.
      const onStored = (note: StoredRef, previous: StoredRef | null) => {
        lifecycle.setSubmissions((current) => current.map((each) => {
          // A deliberate retry can claim the very edit still held for an earlier prompt.
          const repeated = retry && previous && each.shown?.files === false && each.storedDraftId === previous.id &&
            each.storedDraftRevision === previous.revision && each.text === text &&
            each.sentTo?.applicationInstanceId === instance && each.sentTo?.agentBindingRevision === revision
          return each.localId === submission.localId || repeated
            ? { ...each, storedDraftId: note.id, storedDraftRevision: note.revision }
            : each
        }))
      }
      // A paired note is told its store revision as an inline one is: a restart finds the edit it sent by it.
      const sending = prompts ? book.beginSend(sessionId, pairedDraft ? { paired: true, onStored } : { onStored }) : null
      const ended = { done: false }
      // The draft the text is kept in is named again whenever it changes, however the prompt ends and
      // after it has: it is what a restart finds the text by.
      const named = (storedDraftId: string | null) => {
        if (!pairedDraft || storedDraftId === null) return
        lifecycle.setSubmissions((current) =>
          current.map((each) => (each.localId === submission.localId ? { ...each, storedDraftId } : each))
        )
      }
      const end = (outcome: 'taken' | 'refused' | 'unknown') => {
        if (sending === null || ended.done) return
        ended.done = true
        book.endSend(sending, outcome, submission.localId, named)
      }
      // Local feedback first, and it says queued rather than sent, because it has not left yet.
      lifecycle.setSubmissions((current) => [...current, submission])
      if (action !== 'interrupt') setBusyUnder(opening ?? '')
      // A person who checked sends a prompt past an outcome nobody could establish as an explicit
      // later request: it names the earlier action and the revision of its record they were shown,
      // which is the one `sendAnyway` has just read. With nothing of that kind to name it names
      // nothing, and the host decides. Only a submitted prompt is quoted.
      const quote = action === 'submit' ? retry?.quote : undefined
      const turn = liveBinding?.turn_id ?? ''
      const wentWith = new Set(shown.map((row) => row.key))
      // The edit, the check and the prompt all use the account of the press.
      const mark = retry === undefined ? account.current : retry.mark
      const marked = portUnderMark(port, mark)
      const current = () => stillHere() && account.current === mark && fileTurn?.current() === true
      let readWarning: string | null = null
      let retained = false
      let boundLater = false
      const submittedUnder = { changes: account.changes, cycle: uploads.cycle }
      let noteUnread = false
      let sentCopy: Submission | undefined
      let filePromptRejected = false
      const submit = async () => {
        // A prompt is sent only once the stored draft is this window's to send: another window
        // that holds the same draft claims it first, and the other one sends nothing.
        const storedDraftId = sending === null ? null : await sending.claimed
        // What this submission is kept with across a restart names the draft its text is in.
        if (pairedDraft && storedDraftId !== null) {
          lifecycle.setSubmissions((current) =>
            current.map((each) => (each.localId === submission.localId ? { ...each, storedDraftId } : each))
          )
        }
        if (instance === null || revision === null) {
          // eslint-disable-next-line @typescript-eslint/only-throw-error -- refused as a command's failure is: data
          throw { code: 'UNSUPPORTED_CAPABILITY', message: NO_BINDING_REASON }
        }
        const target = { subject: subjectOf(sessionId, instance), binding_revision: revision }
        // The live-screen callback must send without waiting. Check the opening again there
        // because a drag can hold the dispatch after the draft read.
        const invoke = async (confirmed: PromptDraft | null) => {
          if (retry && (account.current !== mark || uploads.cycle !== retry.cycle)) throw new Error(SIGN_IN_AGAIN)
          if (independent && !independent.current()) throw new Error('The session changed. Nothing was sent.')
          if ((action === 'submit' || action === 'queue') && receiptReads.processing(receiptIds)) {
            throw new Error('The host is still processing the earlier prompt. Nothing was sent.')
          }
          if (action === 'interrupt') return await marked.composerInterrupt({ target, turn_id: turn }, opening)
          if (action === 'steer') return await marked.composerSteer({ target, turn_id: turn, text }, opening)
          if (confirmed !== null && !current()) return null
          if (confirmed && storedDraftId !== null) {
            const pairedDraft = { ...confirmed, noteId: storedDraftId }
            sentCopy = { ...submission, storedDraftId, pairedDraft }
            lifecycle.setSubmissions((entries) => entries.map((entry) =>
              entry.localId === submission.localId ? { ...entry, pairedDraft } : entry
            ))
          }
          const body = confirmed === null
            ? { draft_id: null, text }
            : { draft_id: confirmed.draftId, text: null, expected: confirmed, localId: submission.localId }
          try {
            const reply = action === 'queue'
              ? marked.composerQueue({ target, ...body }, opening)
              : marked.composerSubmit({ target, ...body }, opening, quote ?? undefined)
            independent?.dispatched()
            return await reply
          } catch (failure) {
            // An edit or a read can fail with the same code before we submit the prompt.
            filePromptRejected = confirmed !== null
            throw failure
          }
        }
        // The independent editor already waited for the live screen with its text still in place.
        const dispatch = (confirmed: PromptDraft | null) => independent ? invoke(confirmed) : atLive(() => invoke(confirmed))
        if (fileTurn === null) return await dispatch(null)

        // A native edit must start at the displayed revision and advance it exactly once.
        if (!stillHere() || expected === null) return null
        const subject = await nameSession()
        if (!stillHere()) return null
        let updated
        try {
          updated = await marked.draftSetText(subject, sessionId, { text, expected })
        } catch (failure) {
          // Only the edit was attempted. A lost reply invalidates the revision, and a missing
          // draft invalidates its file list. Neither leaves a prompt to supersede.
          const code = failureCode(failure) ?? ''
          if (leavesOutcomeUnknown({ code, retry: failureRetry(failure) })) {
            readWarning = 'The text change is unconfirmed. No prompt was sent.'
            return null
          }
          if (code === 'PERMISSION_DENIED' && failureWords(failure) === DRAFT_GONE_FOR_TEXT) return null
          throw failure
        }
        let confirmed
        try {
          confirmed = await readKeptDraft(marked, sessionId, subject)
        } catch (failure) {
          readWarning = failureMessage(failure)
          return null
        }
        if (
          !current() || !uploads.ready(sessionId) ||
          updated.draftId !== expected.draftId || updated.text !== text ||
          updated.revision !== String(BigInt(expected.revision) + 1n) ||
          confirmed.discardPending || confirmed.draftId !== updated.draftId || confirmed.revision !== updated.revision ||
          confirmed.held.length !== filesAtPress.length ||
          confirmed.held.some((handle, index) => handle.transfer_id !== filesAtPress[index])
        ) return null
        rememberDraft(updated.draftId, updated.revision)
        return await dispatch({ ...expected, revision: updated.revision })
      }
      ask(async () => {
        if (fileTurn === null) return await submit()
        // Reserve this session before the stored claim waits. A reopened screen can
        // reconcile its files only after the book has the refused claim back.
        const result = await fileTurn.run(async () => {
          try {
            const answer = await submit()
            if (answer !== null) {
              // Check inside this draft turn, before a later bind can replace the entry.
              if (answeredState(answer) === 'applied') {
                retained = true
                noteUnread = true
                const id = answer.action_id ?? answer.receipt?.action_id
                if (id && current()) checkedHere(id)
                try {
                  if (current()) {
                    const subject = await nameSession()
                    if (current()) {
                      const saved = await readKeptDraft(marked, sessionId, subject)
                      noteUnread = !current()
                      retained = noteUnread || saved.draftId !== null
                      boundLater = current() && !!sentCopy && laterBind(sentCopy, saved)
                    }
                  }
                } catch {
                  // A local read failure leaves the delivery result intact.
                  if (current()) say('Check the saved draft before sending again.', 'danger')
                }
              }
              return answer
            }
          } catch (failure) {
            if (!draftChanged(failure)) throw failure
          }

          // Return the claim before reconciling a refused or withheld prompt. Otherwise
          // the book keeps the old file list and its text as a separate draft.
          lifecycle.setSubmissions((entries) => entries.filter((entry) => entry.localId !== submission.localId))
          if (sending !== null && !ended.done) {
            ended.done = true
            // This press alone owns the token until holdSend. The book calls back in #end's
            // finally, even on a reset. Waiting for the whole book would block on other sessions.
            await new Promise<void>((resolve) => {
              book.endSend(sending, 'refused', submission.localId, () => resolve())
            })
          }
          return null
        })
        if (result !== null) return result

        // Reconciliation takes its own turn. No send follows it without another press.
        if (current()) {
          rememberField()
          await uploads.reconcile(sessionId)
        }
        if (stillHere()) {
          const warning = account.current === mark ? readWarning : SIGN_IN_AGAIN
          if (warning !== null) say(warning, 'danger')
          // The first read can fail before a successful refresh changes the files.
          if (current()) {
            const files = book.draft(sessionId).attachments
            const found = uploads.found(sessionId, new Set(files.map((file) => file.localId)))
            const now = boundFiles(sessionId, files, uploads.snapshot(), found)
            const changed = now.length !== filesAtPress.length ||
              now.some((row, index) => row.handle?.transfer_id !== filesAtPress[index])
            if (uploads.ready(sessionId) && changed) setReview({ current })
            else if (warning === null) say('Check the draft and try again.', 'danger')
          } else if (warning === null) {
            say('Check the draft and try again.', 'danger')
          }
        }
        return null
      })
        .then((answer) => {
          if (answer === null) return
          const state = answeredState(answer)
          // A restart can precede the first read. Keep the host's pending answer for this press, whether
          // or not its opening is still the screen's: the account and the cycle of the press decide.
          const receipt = answer.receipt
          const method = action === 'queue' ? 'agent.prompt.queue' : action === 'steer' ? STEER_METHOD : PROMPT_METHOD
          const pendingAnswer = state === 'sent' && receipt && !answer.answer_lost &&
            receipt.action_id === answer.action_id &&
            (action === 'submit' || action === 'queue' || action === 'steer') && receipt.method_version === 1 &&
            receipt.method === method && mark === account.current &&
            account.changes === submittedUnder.changes && uploads.cycle === submittedUnder.cycle
            ? receipt
            : undefined
          // The row with its action is written before the processing record that names the action: a
          // phone taken away between the two leaves a row that the first read after the restart resolves.
          flushSync(() => {
            lifecycle.setSubmissions((current) =>
              current.map((each) =>
                // A receipt says what became of it; the host's own result says it was performed; an
                // answer with neither is an outcome nobody knows, and says so.
                each.localId === submission.localId
                  ? { ...answered(each, answer), noteCheck: noteUnread ? submittedUnder : undefined }
                  : each
              )
            )
          })
          if (pendingAnswer) receiptReads.note(pendingAnswer)
          if (wasRefused(state)) {
            // The submission did not happen. The text stays exactly where it was. The toast is the
            // current opening's to show: an answer to a replaced one settles its record only.
            // An interrupt carries nothing the person wrote, so its refusal names the interrupt.
            if (stillHere()) {
              say(
                action === 'interrupt'
                  ? 'The host refused the interrupt.'
                  : independent ? 'The host refused the new message.' : 'The host refused it. What you wrote is still here.',
                'danger'
              )
            }
            end('refused')
            return
          }
          if (sending === null) return
          // The files that went with the prompt are the session's now, and no longer this composer's,
          // once the host performed it: the application ends its draft only then, so a prompt it
          // has only accepted, or whose outcome nobody knows, leaves the files bound to the draft.
          const performed = pairedDraft && state === 'applied'
          // Keep the whole paired draft until the host confirms the outcome.
          // The receipt still blocks another press while the host is working.
          if (pairedDraft && (!performed || retained)) {
            end('unknown')
            if (retained && !noteUnread && current()) {
              if (boundLater && sentCopy) {
                book.sendSettled(submission.localId, 'applied', {
                  sessionId, text: sentCopy.text, storedDraftId: sentCopy.storedDraftId, sentTo: sentCopy.sentTo,
                  pairedDraft: submittedDraft(sentCopy) ?? null, pairedRemoved: false
                })
              }
              void uploads.reconcile(sessionId)
            } else if (!performed && current()) {
              // The device's record of the draft now names the action of a prompt that the host holds without
              // performing. Read it, so that the first press of Remove from phone names the marker that it sees.
              void uploads.reconcile(sessionId)
            }
            return
          }
          if (performed) void uploads.completeSent(sessionId, wentWith)
          // Keep later edits. The files that went with an applied prompt still leave the composer.
          const left = { moved: false }
          book.setDrafts((drafts) =>
            drafts.map((each) => {
              if (each.draftId !== draft.draftId) return each
              // Moving a note changes its destination without advancing its edit number.
              const moved = each.revision === submittedRevision && !sameTarget(each.target, draft.target)
              const next = each.revision === submittedRevision && !moved
                ? edit(each, '', Date.now())
                : each
              if (!performed) return next
              const attachments = each.attachments.filter((file) => !wentWith.has(file.localId))
              if (attachments.length === each.attachments.length) return next
              left.moved = left.moved || moved
              return { ...next, attachments }
            })
          )
          // The host took the files, so they leave a note that was moved meanwhile too: say so.
          if (left.moved && stillHere()) say('The files that went with the prompt left the note you moved.')
          // A prompt the host has only accepted is not yet taken: it ends when a receipt says how.
          const final = sendOutcomeOf(state)
          if (final !== null) end(final)
          else book.holdSend(sending, submission.localId, named)
        })
        .catch((failure: unknown) => {
          if (claimWasLost(failure)) {
            // Nothing left this device: another window holds the draft, the book has said so, and
            // the text is kept. The entry for a send that never happened goes.
            lifecycle.setSubmissions((current) =>
              current.filter((each) => each.localId !== submission.localId)
            )
            end('refused')
            return
          }
          // A refusal of the earlier result's quote says the host's record is not what was shown:
          // it names the action the host holds as the newest, and the record is read again at
          // once, so the person sees what it says now and the next quote is that action's.
          if (failureCode(failure) === 'DRAFT_CONFLICT') receiptReads.noteRefusal(failureWords(failure))
          if (retry && failureCode(failure) === 'DRAFT_CONFLICT') receiptReads.askAgain(sessionId)
          // The host's own code, kept: an outcome the host could not establish is the one state
          // that must never be rounded up to a refusal, and rewriting the code would round it up.
          const code = failureCode(failure) ?? 'REQUEST_FAILED'
          const category = failureRetry(failure)
          const textQueue = action === 'queue' && offers.queue.offered && capabilities?.has('agent.prompt') === false &&
            code === 'UNSUPPORTED_CAPABILITY'
          const fileRefusal = filePromptRejected && category === 'configuration_change' &&
            (code === 'INVALID_ARGUMENT' || textQueue)
          const reason = {
            code,
            message: fileRefusal ? 'The computer may still have a record of these files.' : failureMessage(failure),
            retry: category
          }
          lifecycle.setSubmissions((current) =>
            current.map((each) => (each.localId === submission.localId ? failed(each, reason) : each))
          )
          if (stillHere()) {
            say(fileRefusal && current()
              ? textQueue
                ? 'Queue accepts text only. Tap Remove. If offered, choose Remove from phone.'
                : 'The file prompt failed. To send text only, tap Remove. If offered, choose Remove from phone.'
              : reason.message, 'danger')
          }
          // An outcome the host could not establish is never given back as a refusal, whether the
          // host says it by the code or by the category.
          end(leavesOutcomeUnknown(reason) ? 'unknown' : 'refused')
        })
        .finally(() => {
          if (action === 'interrupt') interrupting.current = false
          else if (stillHere()) setBusyUnder(null)
        })
    },
    [
      draft,
      lifecycle,
      book,
      port,
      account,
      say,
      sessionId,
      openings,
      receiptReads,
      receiptIds,
      paired,
      offers.queue.offered,
      capabilities,
      pairedFiles.rows,
      pairedFiles.found,
      pairedFiles.shown,
      pairedFiles.checking,
      pairedFiles.checkRequired,
      withheld,
      restoringFiles,
      canOverride,
      checkedHere,
      rememberDraft,
      uploads,
      nameSession,
      liveInstance,
      liveBinding,
      guardCommitted,
      rememberField,
      lastRow,
      atLive
    ]
  )


  // Focus that a terminal key, the program's keyboard or the mode button held when control or the
  // view ends goes to the mode button, which takes control again, or once the view has ended to
  // Attach again: a key that can no longer be pressed, a field that has gone, or a disabled button,
  // is no place to leave it. The same goes for Attach again, unless a pointer pressed it, once the
  // view is open again. While a software keyboard is up the bar holding the mode button is hidden,
  // and the focus goes there once it is back.
  const terminalEnded = terminal?.state === 'ended'
  // A view that ended while its session's opening stayed open lost only its own connection. When
  // the host says the session is open again, the view attaches again, with the last frame kept and
  // nothing typed sent again.
  const told = opened?.told ?? 0
  const attachedAt = useRef(told)
  useEffect(() => {
    if (!terminalEnded) {
      attachedAt.current = told
      return
    }
    if (told !== attachedAt.current && standingOpen) {
      attachedAt.current = told
      again()
    }
  }, [terminalEnded, told, standingOpen, again])
  const attachAgain = useOwnControl(attachAgainId, terminalEnded)
  useFocusWhenControlEnds({
    // The opening taking the right to type away, or the contact it stands on, turns the keys and the
    // program's keyboard off as the view's own end does, so it is a change of state here.
    state: terminalEnded ? 'ended' : `${control?.state ?? 'none'}${canControl ? '' : ' without the right'}`,
    heldFor: (element) =>
      element?.closest('.ms-dock') != null ||
      element?.matches('[data-program-keyboard]') === true ||
      element?.id === modeButtonId ||
      attachAgain.held(element),
    // An opening that is over has turned the terminal's controls off: the banner that says so is
    // where the focus goes.
    destination: () => {
      if (over) return document.querySelector<HTMLElement>('[data-testid="standing-banner"]')
      if (terminalEnded) return document.getElementById(attachAgainId)
      // The mode button takes control again where the right is there, and the move waits for it to be
      // able to. Where the right is not there the button stays off, and the pane, which takes the
      // focus by script, is where the person is not left on nothing.
      return canControl ? document.getElementById(modeButtonId) : paneRef.current
    }
  })

  // An old rights event can remove the focused field while the same shortcut still holds control.
  // Leave the pane in charge until rights return. Any intervening focus choice ends the move.
  const hadProgramFocus = useRef(false)
  const restoreProgram = useRef<{ shortcut: number; take: number } | null>(null)
  useLayoutEffect(() => {
    const lost = hadProgramFocus.current && !canControl
    hadProgramFocus.current = inProgram
    const paneElement = paneRef.current
    if (!paneElement || document.activeElement !== paneElement || !controlling || pane !== 'terminal') {
      restoreProgram.current = null
      return
    }
    if (!lost && !restoreProgram.current) return
    const shortcut = currentShortcut()
    if (lost && shortcut !== null && olderLoss()) {
      restoreProgram.current = { shortcut, take: control.number }
      const forget = () => { restoreProgram.current = null }
      document.addEventListener('focusin', forget, true)
      document.addEventListener('pointerdown', forget, true)
      return () => {
        document.removeEventListener('focusin', forget, true)
        document.removeEventListener('pointerdown', forget, true)
      }
    }
    const owed = restoreProgram.current
    restoreProgram.current = null
    if (owed && typingToProgram && shortcut === owed.shortcut && controlTake() === owed.take) {
      paneElement.closest('.m-session')?.querySelector<HTMLElement>('[data-program-keyboard]')?.focus()
    }
  }, [canControl, inProgram, controlling, control?.number, pane, currentShortcut, olderLoss, typingToProgram, controlTake])

  // A message that did not come to be done is said once, where the passing message of the send path did
  // not say it: that one speaks only while the screen holds the opening the press was made under.
  const openingIsCurrent = useCallback(
    (opening: string | undefined) => openings.isCurrent(sessionId, opening),
    [openings, sessionId]
  )
  useSayUnsent(mine, openingIsCurrent)
  // An action the host never confirmed is asked about, so it ends even though nothing here hears
  // the host's events.
  const submissionsNow = useRef(mine)
  useEffect(() => {
    submissionsNow.current = mine
  })
  const settleFromRecord = useCallback(
    (localId: string, receipt: Parameters<typeof applyReceipt>[1], statusOnly = false, identified?: Submission) => {
      // A pending read can be newer than the durable unknown row. An older final reply cannot clear it.
      const latest = receiptReads.read(receipt.action_id)
      if (latest && latest.revision !== receipt.revision) return
      const before = submissionsNow.current.find((each) => each.localId === localId)
      if (!before || (identified ? identified !== before : before.actionId !== receipt.action_id)) return
      // A row that took its action from the marker is settled only by the method that its press sent.
      if (before.fromMarker && receipt.method !== methodOf(before)) return
      const resolve = (entry: Submission) => applyReceipt(
        entry === identified ? { ...entry, actionId: receipt.action_id } : entry, receipt
      )
      const after = resolve(before)
      if (after === before) return
      const interrupt = isInterruptSubmission(before)
      const needsCheck = !interrupt && !statusOnly && paired && after.state === 'applied' && before.shown?.files !== false
      const noteCheck = needsCheck ? { changes: account.changes, cycle: uploads.cycle } : undefined
      lifecycle.setSubmissions((current) =>
        current.map((each) => each.localId === localId && (!identified || each === identified)
          ? { ...resolve(each), noteCheck }
          : each)
      )
      if (interrupt) return
      if (statusOnly && after.state === 'applied') {
        // A replacement draft can leave the old cards on screen. Only a fresh
        // file list can reconcile those cards. The receipt cannot settle the note.
        const sent = submittedDraft(before)
        if (sent && sent.draftId !== pairedFiles.shown?.draftId) void uploads.reconcile(sessionId)
        say('The host applied the earlier prompt. Check the saved text before sending it again.')
        return
      }
      if (needsCheck) {
        checkedHere(receipt.action_id)
        return
      }
      // An older row names its note but cannot prove which edit it sent: the note stays, and the person is told.
      if (after.state === 'applied' && before.storedDraftId && before.text !== '' && !before.pairedDraft &&
        !/^[1-9][0-9]{0,19}$/.test(before.storedDraftRevision ?? '')) {
        say('The host applied the earlier prompt. Check the saved text before sending it again.')
      }
      book.sendSettled(localId, after.state, {
        sessionId,
        text: before.text,
        storedDraftId: before.storedDraftId,
        storedDraftRevision: before.storedDraftRevision,
        sentTo: before.sentTo
      })
    },
    [lifecycle, book, sessionId, paired, checkedHere, account, uploads, say, pairedFiles.shown?.draftId, receiptReads]
  )
  useLayoutEffect(() => { onTrackedReceipt.current = settleFromRecord }, [settleFromRecord])
  // One reader owns the paired action. A restricted visit must not start the generic reader for it.
  const otherReceipts = mine.filter(entry => {
    if (entry.actionId === receiptId) return false
    if (!paired) return true
    const files = filesFor(entry)
    return files !== null && (!files || authorised)
  })
  useReceiptReads({ sessionId, connected, submissions: otherReceipts, onReceipt: settleFromRecord, gate, paired, holdsDraft })
  // "I checked; send anyway" reads the record of the earlier prompt again first, so the request
  // names the revision the host holds now. A record that has become applied or refused is shown and
  // nothing is sent: the person has not seen what it came to. A second press while the read is
  // under way is ignored.
  const reading = useRef(false)
  const sendAnyway = () => {
    if (reading.current || receiptReads.processing(receiptIds)) return
    reading.current = true
    const mark = account.current
    const changes = account.changes
    const cycle = uploads.cycle
    const text = draft.text
    // The window's draft, which the press is compared with after the read.
    const checked = book.draft(sessionId)
    const pressedOn = draftMark(checked)
    // The screen's opening at the press: the read and the send are made under it, or not at all.
    const opening = openings.tokenOf(sessionId)
    void (restoringFiles ? restored.confirm() : readBeforeQuoting({
      port: portUnderMark(port, mark),
      receiptReads,
      sessionId,
      opening,
      submissions: mine,
      to: draft.target,
      current: () => account.current === mark && account.changes === changes && uploads.cycle === cycle &&
        openings.isCurrent(sessionId, opening)
    }))
      .then((outcome) => {
        if (!outcome || outcome.kind === 'unavailable') return
        if (account.current !== mark || account.changes !== changes || uploads.cycle !== cycle) {
          say(SIGN_IN_AGAIN, 'danger')
          return
        }
        if (!openings.isCurrent(sessionId, opening)) {
          say('This session was left or opened again while the earlier prompt was read. Nothing was sent.', 'danger')
          return
        }
        if (outcome.kind === 'unread') {
          say('The earlier prompt could not be read. Nothing was sent.', 'danger')
          return
        }
        if (outcome.kind === 'settled') {
          settleFromRecord(outcome.localId, outcome.receipt)
          say('The host has since said what became of the earlier prompt. Nothing was sent.', 'danger')
          return
        }
        // What the person typed while the record was read is not what the press was made on: it
        // stays where it is, and the next press sends it.
        const current = book.draft(sessionId)
        if (draftMark(current) !== pressedOn || !sameDraftRecord(checked.stored?.id, current.stored?.id)) {
          say('The message changed while the earlier prompt was read. Nothing was sent.', 'danger')
          return
        }
        send('submit', text, { quote: outcome.quote, mark, cycle })
      })
      .finally(() => {
        reading.current = false
      })
  }
  // The connection's words for contact lost. A session whose own link is being taken up again, with
  // the connection to the host still up, says the same, in the same title and first words, and, as
  // the connection's do, nothing before the shell has answered whether the host is in contact.
  // When the link was not made for want of room, the host's or this computer's own, the banner
  // says that cause, but only while the connection to the host is up: a host that is out of
  // contact is not full. Only the loss of the host names what to do next: for a session's own link
  // the host is in contact, and "check that the computer is on" would be false.
  const ownLinkDown = standing?.state === 'reconnecting' && connected === true
  // What was out while a connection, the host's or the session's own, stood lost, kept from one
  // render to the next: the banner that says the connection is back speaks of those and of no send
  // made since.
  const [outAtLoss, setOutAtLoss] = useState<ReadonlySet<string>>(() => new Set())
  const nowOut = outWhileLost(outAtLoss, ownLinkDown ? false : connected, mine)
  if (nowOut !== outAtLoss) setOutAtLoss(nowOut)
  const reconnect =
    standing?.state === 'reconnecting' && ownLinkDown
      ? reconnectBanner(false, mine, { noRoom: standing.capacity ? standing.reason : null })
      : reconnectBanner(connected, mine, null, unreadHost === null, nowOut)
  // A submission whose outcome nobody knows is the one case where sending again could run the
  // same thing twice. Until a receipt settles it, this session sends nothing more.
  const waiting = pendingPrompts
  // An unread answer says nothing about the outcome of an action that is still waiting.
  const contact = unreadHost !== null && reconnect !== null
    ? { ...reconnect, title: unreadHost, detail: waiting.length > 0 ? reconnect.detail : undefined }
    : reconnect
  const emptyDraft = draft.state === 'bound' && draft.text.trim().length === 0 && draft.attachments.length === 0
  // Why the agent cannot take a message at all comes first, for every draft, an empty one included:
  // a tied agent's notice is the reason Send cannot work. The draft's own words follow it.
  const fileBlocked = draft.state === 'bound' && !carriesFiles && holdsUnsentFiles(draft)
  const recoveryFile = (file: DraftAttachment) => {
    const phase = pairedFiles.rows.get(file.localId)?.phase
    return phase !== undefined && needsDraftClear(phase)
  }
  const recoveryBlocked = paired && fileBlocked && draft.attachments.some(recoveryFile)
  const canExplainRecovery =
    recoveryBlocked && (!holdsDraft || recovering) && submitOffer.offered && !busy && waiting.length === 0 && filesShown &&
    connected === true && draft.text.trim().length > 0 && (pane === 'semantic' || composerOpen) &&
    pairedFiles.found.length === 0 &&
    draft.attachments.every((file) => {
      const phase = pairedFiles.rows.get(file.localId)?.phase
      return phase?.kind === 'bound' || (phase?.kind === 'kept' && needsDraftClear(phase))
    })
  const blockedReason = recoveryBlocked
    ? canExplainRecovery
      ? recovering
        ? 'To send text only, choose Remove from phone. Then choose Hide this file for each remaining upload.'
        : 'To send text only, choose Hide this file for each remaining upload.'
      : 'Files still block text-only messages.'
    : notSubmittableBecause(draft, carriesFiles, connected !== false || unreadHost !== null)
  const draftReason = restoringFiles ? receiptWarning : withheld ? 'The files changed. Check your file access.' :
    pairedFiles.checkRequired ? clearNotice : checkFiles && !holdsDraft ? 'The last draft change is unconfirmed.' : heldForFiles && !recoveryBlocked
    ? recovering
      ? 'Reopen the session or choose Remove from phone.'
      : 'Reopen this session to check the draft files.'
    : blockedReason
  const hints: readonly string[] = over
    ? ['Nothing more can be sent to this session from here.']
    : receiptWarning !== null ? [receiptWarning] : waiting.length > 0
      ? [unconfirmedWords(waiting.length)]
      : pane === 'semantic' && liveBinding === null
        ? // No agent is bound: the conversation draws no field, so it has no reason to give for one.
          []
        : [
            // The words that tell a person that nothing from the phone reaches the session are not a hint: the
            // conversation draws no field where no agent is bound, and the terminal view is the person's way on.
            submitOffer.offered || submitOffer.reason === NO_BINDING_REASON ? null : submitOffer.reason,
            draftReason
          ].filter((each): each is string => each !== null)
  // Which of the hints is the draft's own words, the last one when it is there.
  const ownIndex =
    over || (waiting.length > 0 && !restoringFiles) || draftReason === null
      ? -1
      : hints.length - 1
  const whyIds = hints.map((_, index) => (index === 0 ? `composer-why-${sessionId}` : `composer-why-draft-${sessionId}`))
  const describedBy = whyIds.length > 0 ? whyIds.join(' ') : undefined
  // The first reason stands in the line above the composer's row; the others are guidance, which the
  // short form keeps for a screen reader only. An empty draft's own words are for a screen reader as
  // well: Send stands disabled beside the field, and the field's placeholder is all a person who sees
  // it needs.
  const hintLine = (words: string, index: number) => (
    <p
      role={(restoringFiles || pairedFiles.checkRequired) && index === ownIndex ? 'status' : undefined}
      className={emptyDraft && index === ownIndex && !restoringFiles && !pairedFiles.checkRequired ? 'visually-hidden' : index === 0 ? 'm-hint ms-reason' : 'm-hint ms-guidance'}
      id={whyIds[index]}
      key={whyIds[index]}
    >
      {words}
    </p>
  )
  const reasonFirst = hints.length === 0 ? null : hintLine(hints[0] ?? '', 0)
  const reasonRest = hints.slice(1).map((words, index) => hintLine(words, index + 1))
  // The check covers the draft and the unresolved actions the person saw at press time.
  // A new turn or a fresh revision of the same receipt still allows the usual read before sending.
  // A marker alone cannot identify an interrupted send.
  const newAction = submitOffer.offered ? 'submit' : offers.queue.offered ? 'queue' : null
  const queueOnly = newAction === 'queue' && (pendingPrompts.length > 0 || restored.held)
  // Either method can send separate text. Any file or unclassified row keeps the full file checks.
  const fileFree = paired && connected === true && standing?.state === 'open' &&
    standing.via === 'pairing' && grantId === null && rights?.includes('session.view') === true &&
    rights.includes('agent.prompt') && !restoringFiles && !receiptId && !pairedFiles.shown && !pairedFiles.interrupted && !pairedFiles.unlisted &&
    draft.attachments.length === 0 && pairedFiles.found.length === 0 && !holdsDraft &&
    pendingPrompts.every(row => row.grantId === null && row.shown?.files === false && !row.pairedDraft)
  const inlineQueue = fileFree && newAction === 'queue'
  const canReviewPrompt = (authorised || inlineQueue) && filesShown && !busy && !processing && !pairedFiles.checking &&
    !pairedFiles.discardPending && !pairedFiles.checkRequired &&
    (restored.canReview || (!restored.held && (interrupted || queueOnly)) ||
      (restored.canRelease && (!canOverride || queueOnly || draft.state === 'conflicted'))) &&
    pendingPrompts.every(row => row.state === 'unknown')
  // Account and upload changes can arrive without a render, even if the first account returns.
  const visitNow = () => JSON.stringify([sessionId, token, account.changes, uploads.cycle, grantId])
  const visitKey = visitNow()
  const editorVisitCurrent = () => visitNow() === visitKey && promptAccess.current === accessCheck &&
    openings.isCurrent(sessionId, token)
  const earlierKey = canReviewPrompt ? JSON.stringify([
    visitKey, accessCheck, receiptId, receiptVersion, newAction, draftMark(draft), draft.stored?.id,
    liveInstance, liveBinding?.binding_revision, pendingPrompts.map(row => [row.localId, row.actionId])
  ]) : null
  const [earlierReview, setEarlierReview] = useState<string | null>(null)
  // A check can change what the person must review, never their separate text.
  const [editor, setEditor] = useState<{
    visit: string; reviewed: string; text: string
    route: { target: DraftTarget; action: 'submit' | 'queue'; change: 'target' | 'method' | null }
    receipts: readonly string[]; openedAt: number
  } | null>(null)
  const editing = editor !== null && editor.visit === visitKey
  // Let the tap on Review finish before the sheet takes focus.
  const [releasedReview] = useAfterRelease(earlierReview)
  const showingEarlier = earlierReview !== null && (editing || (!editor && earlierReview === earlierKey))
  if (earlierReview !== null && !showingEarlier) setEarlierReview(null)
  const earlierPress = useTurnPress(earlierKey)
  if (!showingEarlier && editor !== null) setEditor(null)
  if (showingEarlier && editing && receiptIds.some(id => !editor.receipts.includes(id))) {
    // A newly identified action needs its own answer. Do not repeat the previous result.
    const receipts = [...new Set([...editor.receipts, ...receiptIds])]
    setEditor({ ...editor, receipts, openedAt: receiptReads.version(receipts) })
  }
  // Access can disappear and return before React renders. Retire the press immediately.
  // Only an agent read started under the new permissions can confirm the destination again.
  useLayoutEffect(() => {
    if (!standingOpen || !paired || grantId !== null) return
    const access = (state = port.connectionLatest()) => {
      const record = openings.get(sessionId)
      const allowed = state?.paired && state.connected && state.contact.state !== 'out_of_contact' &&
        record?.token === token && record?.standing?.state === 'open' && record.standing.via === 'pairing'
        ? rightsOf(record, state.rights) : null
      return allowed?.includes('session.view') && allowed.includes('agent.prompt')
        ? allowed.includes('files.upload') ? 'files' : 'text' : null
    }
    let previous = access()
    const check = (state = port.connectionLatest(), resynced = false) => {
      const next = access(state)
      // A resync can skip a loss of permission and its return.
      if (!resynced && previous === next) return
      previous = next
      promptAccess.current += 1
      setAccessCheck(promptAccess.current)
    }
    const stopOpening = openings.subscribe(check)
    const stopConnection = port.watchConnection(check, () => check(null))
    return () => { stopOpening(); stopConnection() }
  }, [standingOpen, paired, grantId, openings, port, sessionId, token])
  const different = editing ? editor.text : null
  const newRoute = (authorised || inlineQueue || (editing && fileFree)) && hasSuccessfulRead && turnConfirmed && newAction && !over &&
    !withheld && filesShown && !pairedFiles.checkRequired && !pairedFiles.checking &&
    !pairedFiles.discardPending && currentTarget !== null
    ? JSON.stringify([visitKey, accessCheck, currentTarget, newAction])
    : null
  const reviewState = JSON.stringify([
    receiptId, receiptVersion, restored.result?.stamp, draftMark(draft), draft.stored?.id,
    pendingPrompts.map(row => [row.localId, row.actionId, row.state, row.revision])
  ])
  // Keep the same button under the finger until the browser has delivered its click.
  const [reviewed] = useAfterRelease(editor?.reviewed)
  const changed = editing && (reviewed ?? editor.reviewed) !== reviewState
  const [releasedRoute] = useAfterRelease(editor?.route)
  const accepted = editing ? releasedRoute ?? editor.route : null
  const moved = accepted !== null && (!newRoute || !currentTarget ||
    !sameTarget(accepted.target, currentTarget) || accepted.action !== newAction)
  const destinationId = useId()
  const destinationName = useAgentLabel(
    port, currentTarget, token, plugin, !!newRoute && (moved || !!accepted?.change)
  )?.trim()
  const method = newAction === 'queue' ? 'Queue' : 'Send'
  const routeChange = !accepted || !currentTarget || !moved ? ''
    : accepted.target.applicationInstanceId !== currentTarget.applicationInstanceId ? 'New agent.'
    : accepted.target.agentBindingRevision !== currentTarget.agentBindingRevision ? 'New conversation.'
    : 'Method changed.'
  const destinationWords = destinationName ? [routeChange, method, 'to', destinationName].filter(Boolean).join(' ') : null
  // A final read removes its row from the pending list. Keep the actions under review
  // and use the last change observed since this editor opened, including inline Queue.
  const lastChange = editing ? receiptReads.version(editor.receipts) : 0
  const actionId = editing && lastChange > editor.openedAt
    ? editor.receipts.find(id => receiptReads.version([id]) === lastChange) : undefined
  const answer = actionId ? receiptReads.read(actionId) : undefined
  const state = answer?.state === 'rejected' ? 'refused' : answer?.state
  const competing = editing && editor.receipts.length > 1
  const subject = !competing ? 'the earlier prompt'
    : answer?.method === 'agent.prompt.queue' ? 'a queued message' : 'an earlier prompt'
  const terminalResult = state === 'applied' || state === 'refused' ? `The host ${state} ${subject}.` : null
  const reviewWords = restored.warning ?? 'The earlier prompt is unconfirmed. Sending again could run it twice.'
  const outcome = processing ? processingWords : terminalResult ?? (changed ? reviewWords : null)
  const resultText = moved ? [outcome, 'This session changed. Check where to send your message.'].filter(Boolean).join(' ') : outcome
  const shortOutcome = processing ? 'Still processing.'
    : state === 'applied' ? competing ? 'One applied.' : 'Applied.'
    : state === 'refused' ? competing ? 'One refused.' : 'Refused.'
    : UNCONFIRMED_SUMMARY
  const showResult = !!resultText || (editing && keyboardUp)
  const writeAllowed = newRoute !== null && !busy && !processing && showingEarlier &&
    (!restored.held || restored.canReview || restored.canRelease) &&
    pendingPrompts.every(row => row.state === 'unknown')
  // Keep a focused choice in place while a replacement agent's name loads. Its old guard is gone.
  const [hadChoice, setHadChoice] = useState(false)
  const showChoice = writeAllowed && (changed || moved) && (!moved || !!destinationName || hadChoice)
  if (showChoice !== hadChoice) setHadChoice(showChoice)
  const comparable = (text: string) => text.replace(/\r\n?/g, '\n').trim()
  const newText = comparable(different ?? '')
  const duplicate = newText !== '' && (newText === comparable(draft.text) ||
    pendingPrompts.some(entry => comparable(entry.text) === newText))
  // The question replaces the field. A read begun by that field cannot send after it goes.
  const discardHint = useId()
  const [dismissal, setDismissal] = useState<{
    asking: boolean; start: number; end: number; direction: HTMLTextAreaElement['selectionDirection']; top: number
  } | null>(null)
  if (!showingEarlier && dismissal) setDismissal(null)
  const asking = dismissal?.asking === true
  // Review, Move and Send can occupy the same space. A second tap must not advance the next step.
  const [settleTurn, setSettleTurn] = useState(0)
  const settling = settleTurn !== 0
  const settleChoice = () => setSettleTurn(turn => turn + 1)
  const showingMove = !asking && showChoice && !changed
  const offeredMove = showingMove && destinationName ? JSON.stringify([newRoute, destinationName]) : null
  const [shownMove, setShownMove] = useState<string | null>(null)
  if (shownMove !== offeredMove) {
    setShownMove(offeredMove)
    if (offeredMove !== null) settleChoice()
  }
  useLayoutEffect(() => {
    if (settleTurn === 0) return
    const timer = window.setTimeout(() => setSettleTurn(0), SETTLE_MS)
    return () => window.clearTimeout(timer)
  }, [settleTurn])
  // A disabled native button drops keyboard focus. Keep the guard closed on a focused replacement.
  const [moveFocused, setMoveFocused] = useState(false)
  if (moveFocused && !showingMove) setMoveFocused(false)
  const moveWaiting = settling && accepted === editor?.route
  const readyText = !dismissal && !settling && writeAllowed && !moved && !changed &&
    editing && accepted === editor.route && editor.reviewed === reviewState && different !== null &&
    newText !== '' && !duplicate && promptTextProblem(different) === undefined
  const messageKey = readyText ? JSON.stringify([reviewState, newRoute, different]) : null
  const sendNewPress = useTurnPress(messageKey)
  const startWriting = useTurnPress(writeAllowed ? JSON.stringify([reviewState, newRoute]) : null)
  const choice = !dismissal && !settling && writeAllowed && editing && (!moved || !!destinationName)
    ? JSON.stringify([reviewState, newRoute, destinationName, different]) : null
  const acceptResult = useTurnPress(changed ? choice : null)
  const acceptRoute = useTurnPress(moved && !changed ? choice : null)
  const [releasedWriting] = useAfterRelease(different !== null)
  const writing = releasedWriting && !asking
  const newField = useRef<HTMLTextAreaElement>(null)
  const closeEarlier = () => {
    if (dismissal?.asking) {
      setDismissal({ ...dismissal, asking: false })
      return
    }
    if (!different) {
      setEarlierReview(null)
      return
    }
    const field = newField.current
    if (field) setDismissal({
      asking: true, start: field.selectionStart, end: field.selectionEnd,
      direction: field.selectionDirection, top: field.scrollTop
    })
  }
  useLayoutEffect(() => {
    if (!dismissal || dismissal.asking) return
    const field = newField.current
    if (field) {
      field.focus({ preventScroll: true })
      field.setSelectionRange(dismissal.start, dismissal.end, dismissal.direction)
      field.scrollTop = dismissal.top
    }
    // A second tap on Keep editing must not activate an action that takes its place.
    const timer = window.setTimeout(() => setDismissal(null), SETTLE_MS)
    return () => window.clearTimeout(timer)
  }, [dismissal])
  useLayoutEffect(() => {
    const field = newField.current
    if (!writing || !field) return
    field.focus({ preventScroll: true })
    const body = field.closest<HTMLElement>('.dialog-body')
    if (!body) return
    // Keep the controls below the field in view as far as its focus ring allows.
    // Only the sheet body moves. A scroll to read the warning stays put until the next edit.
    const reveal = (edit?: Event) => {
      if (document.activeElement !== field) return
      // On resize follow the selection. While typing, let the editor handle
      // composition and middle edits. Android can leave the last line on the border.
      const atEnd = field.selectionStart === field.value.length
      if ((!edit || (atEnd && !(edit instanceof InputEvent && edit.isComposing))) &&
        field.scrollHeight > field.clientHeight) revealFieldCaret(field, null)
      body.scrollTop += field.getBoundingClientRect().top - body.getBoundingClientRect().top - 6
    }
    reveal()
    const watch = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(() => reveal())
    watch?.observe(body)
    watch?.observe(field)
    field.addEventListener('input', reveal)
    field.addEventListener('compositionend', reveal)
    return () => {
      watch?.disconnect()
      field.removeEventListener('input', reveal)
      field.removeEventListener('compositionend', reveal)
    }
  }, [writing])
  // Returning to the same text after an edit still needs a new press.
  const currentMessage = useRef<{ key: string } | null>(null)
  const route = useRef<{ key: string } | null>(null)
  useLayoutEffect(() => {
    route.current = newRoute ? { key: newRoute } : null
    return () => { route.current = null }
  }, [newRoute])
  useLayoutEffect(() => {
    currentMessage.current = messageKey ? { key: messageKey } : null
    return () => { currentMessage.current = null }
  }, [messageKey])
  const sendNew = async () => {
    const field = newField.current
    const request = currentMessage.current
    const destination = route.current
    if (!field || !editor || !messageKey || request?.key !== messageKey || different === null || !newRoute ||
      !newAction || destination?.key !== newRoute || reading.current) return
    const mark = account.current
    const cycle = uploads.cycle
    const visit = uploads.promptTurn(sessionId)
    const current = () => visit.current() && account.current === mark && editorVisitCurrent() &&
      editor.visit === visitKey && route.current === destination &&
      receiptReads.version(receiptIds) === receiptVersion && !receiptReads.processing(receiptIds)
    if (!current()) return
    reading.current = true
    try {
      const result = restored.held ? await restored.confirm() : { kind: 'unavailable' as const, stamp: undefined }
      if (!result || !current() || newField.current !== field) return
      // The response can reach this continuation before React paints a new result.
      if (restored.held && result.stamp !== restored.result?.stamp) return
      const ready = () => current() && newField.current === field && currentMessage.current === request
      if (!ready()) {
        say('The message changed. Nothing was sent.', 'danger')
        return
      }
      // Changing the method alone keeps the conversation. A different target never inherits a quote.
      const target = editor.route.target
      let quote: Supersession | null = null
      const prior = newAction === 'submit' && editor.route.change !== 'target' ? reviewedSubmit(pendingPrompts, target) : null
      const id = prior && prior === correlated ? receiptId : prior?.actionId
      if (prior && id && editor.receipts.includes(id) &&
        mine.filter(row => row.localId === prior.localId).length === 1 &&
        (prior === correlated || mine.filter(row => row.actionId === id).length === 1)) {
        if (restored.held) {
          if ((prior === tracked || prior === correlated) && !restored.result?.statusOnly &&
            result.kind === 'quote' && result.quote?.action_id === id) quote = result.quote
        } else if (prior.shown?.files === false && !prior.pairedDraft) {
          // A cached quote after a failed read would skip the editor's review.
          const { receipt } = await portUnderMark(port, mark).actionRead({ session_id: sessionId, action_id: id }, token)
          if (!ready() || receipt.action_id !== id || receipt.method !== PROMPT_METHOD ||
            receipt.method_version !== 1 || !/^[1-9][0-9]{0,19}$/.test(receipt.revision) ||
            BigInt(receipt.revision) > 18446744073709551615n || !receiptReads.note(receipt)) return
          if (receipt.state !== 'unknown') {
            settleFromRecord(prior.localId, receipt)
            return
          }
          // A new revision changes the review even when the result is still unknown.
          if (!ready()) return
          quote = { action_id: id, revision: receipt.revision }
        }
      }
      await atLive(() => {
        if (ready()) send(newAction, different, {
          mark, cycle, quote, independent: { target, current: ready, dispatched: () => setEarlierReview(null) }
        })
        return Promise.resolve()
      })
    } catch (failure) {
      if (current()) say(failureMessage(failure), 'danger')
    } finally {
      reading.current = false
    }
  }
  const canRelease = !processing && (restoringFiles ? canOverride :
    waiting.length > 0 && waiting.every((each) => each.state === 'unknown'))
  const releaseDisabled =
    !hasSuccessfulRead || !submittable(draft, carriesFiles) || !submitOffer.offered || busy || pairedFiles.checking || heldForFiles
  // Send remounts when Check files closes. Send anyway stays in place, so give it
  // the same settle time and judge each press by when it began.
  const releaseReadyFrom = useRef(0)
  useLayoutEffect(() => {
    if (!reviewing || !canRelease) return
    return () => { releaseReadyFrom.current = performance.now() + SETTLE_MS }
  }, [reviewing, canRelease])
  const releasePress = useTurnPress(canRelease && !releaseDisabled && !reviewing
    ? JSON.stringify([
        sessionId, token, draft.target.applicationInstanceId, draft.target.agentBindingRevision,
        draftMark(draft), submittedActionId, receiptId, waiting.map((each) => [each.localId, each.actionId])
      ])
    : null)
  const releaseGuard: PressGuard = {
    begin: (button, began) => {
      if (paired && began < releaseReadyFrom.current) return null
      const press = releasePress.begin(button, began)
      return press === null ? null : {
        press, id: draft.stored?.id, mark: account.current, changes: account.changes, cycle: uploads.cycle
      }
    },
    end: (button, kept) => {
      const { press, id, mark, changes, cycle } = kept as {
        press: object; id: string | undefined; mark: string | undefined; changes: number; cycle: number
      }
      return releasePress.end(button, press) && mark === account.current && changes === account.changes &&
        cycle === uploads.cycle && sameDraftRecord(id, draft.stored?.id)
    }
  }
  const release = canRelease ? (
    <CommitButton
      data-testid="composer-send-anyway"
      aria-describedby={describedBy}
      disabled={releaseDisabled}
      style={{ minBlockSize: target }}
      guard={releaseGuard}
      onCommit={sendAnyway}
    >
      {SEND_ANYWAY_WORDS}
    </CommitButton>
  ) : null
  // A new turn in the same conversation is still the same destination. A different
  // conversation or a replacement draft needs its own press, as does a return after a failed read.
  // CommitButton decides on pointerup, keyup or an assistive click. Capture that
  // event so only a non-pointer activation passes focus to the composer line.
  const passDraftFocus = useRef(false)
  const canMove = draft.state === 'conflicted' && currentTarget !== null
  const moveTarget = canMove && turnConfirmed && connected === true
    ? JSON.stringify([sessionId, token, liveInstance, liveBinding?.binding_revision, draft.stored?.id, draft.revision])
    : null
  const moveGuard = useTurnPress(moveTarget)
  const retarget = canMove ? (
    <CommitButton
      data-testid="composer-retarget"
      style={{ minBlockSize: target }}
      disabled={moveTarget === null}
      guard={moveGuard}
      onPointerUpCapture={() => { passDraftFocus.current = false }}
      onKeyUpCapture={(event) => { passDraftFocus.current = document.activeElement === event.currentTarget }}
      onClickCapture={(event) => {
        passDraftFocus.current = event.detail === 0 && document.activeElement === event.currentTarget
      }}
      onCommit={() => {
        // The control disappears. Keep its focus beside the draft without raising the keyboard.
        if (passDraftFocus.current) lineRef.current?.focus({ preventScroll: true })
        book.retarget(sessionId, currentTarget)
      }}
    >
      Move draft here
    </CommitButton>
  ) : null
  const terminalWarnings = frame === null ? [] : warningsOf(frame, leftBlankOnPhone(frame))

  const field = draftsStatus === 'opening' ? (
    <p className="m-hint" role="status" id={`composer-${sessionId}`}>
      Opening your drafts…
    </p>
  ) : (
    <textarea
      ref={fieldRef}
      onPointerDown={forgetLineEnd}
      onClick={(event) => {
        if (event.detail > 0) lineEnd.current = tappedLineEnd(event.currentTarget, event.clientY)
      }}
      onBlur={forgetLineEnd}
      id={`composer-${sessionId}`}
      value={draft.text}
      // The hint is short and stands on one line; the field's name is its label's, not the hint's. The field
      // is one line high until its value takes more: its height follows the value (see `fitField`).
      placeholder="Message"
      rows={1}
      aria-describedby={describedBy}
      onFocus={(event) => {
        // WebKit can reveal only the caret line on Tab from a file. Leave the phone's
        // keyboard lift and any later movement by the reader alone.
        if (!paired || pane !== 'semantic' || keyboardUp || draftFileCount === 0) return
        const root = document.documentElement
        if (root.dataset.input !== 'keyboard' || root.hasAttribute('data-native-ime')) return
        const area = event.currentTarget
        const main = area.closest<HTMLElement>('.m-main')
        if (main === null) return
        const view = main.getBoundingClientRect()
        const box = area.getBoundingClientRect()
        if (box.height > view.height || box.height === 0) return
        if (box.bottom > view.bottom) main.scrollTop += Math.ceil(box.bottom - view.bottom)
        else if (box.top < view.top) main.scrollTop -= Math.ceil(view.top - box.top)
      }}
      onChange={(event) => {
        forgetLineEnd()
        typedHere.current = true
        typeInto(event.target.value)
      }}
      onKeyDown={(event) => {
        if (!event.nativeEvent.isComposing) {
          forgetLineEnd()
          // A key that moves to the line's end is read once it has moved the caret, and not at its release.
          if (movesToLineEnd(event.nativeEvent)) {
            readCaretAfterKey(event.currentTarget, (offset) => { lineEnd.current = offset })
          }
        }
        // Control-Tab and Control-Shift-Tab move on from the field as they do from the program's
        // keyboard; Tab and Shift-Tab are left to the platform.
        const escape = focusEscape(readingOf(event.nativeEvent))
        if (escape === null) return
        event.preventDefault()
        moveFocus(event.currentTarget, escape)
      }}
    />
  )
  // The program's keyboard: a field of one pixel in a place of its own, which only takes the keys. It holds an
  // invisible character, and what is being composed in it is said in the status line.
  const programField = (
    <span
      className="m-program-keyboard"
      onFocus={(event) => {
        if (event.target instanceof HTMLTextAreaElement) setProgramFocus(true)
      }}
      onBlur={(event) => {
        if (event.target instanceof HTMLTextAreaElement) setProgramFocus(false)
      }}
    >
      <textarea
        ref={attach}
        data-program-keyboard=""
        data-no-lift=""
        rows={1}
        aria-label="Type to the program"
        aria-describedby={keysHelpId}
        defaultValue={SENTINEL}
        autoCapitalize="off"
        autoComplete="off"
        autoCorrect="off"
        spellCheck={false}
      />
      <span id={keysHelpId} className="visually-hidden">
        Tab goes to the program; Control-Tab moves on.
      </span>
    </span>
  )
  // Send and Queue carry the same draft. The first read can restore files without a text edit.
  const promptFiles = paired ? boundFiles(sessionId, draft.attachments, pairedFiles.rows, pairedFiles.found) : []
  const prompt = {
    target: JSON.stringify([
      sessionId, token, grantId, liveInstance, liveBinding?.binding_revision,
      draft.target.applicationInstanceId, draft.target.agentBindingRevision, draft.draftId, draft.revision,
      draft.attachments.map((file) => [file.localId, file.transferId]),
      promptFiles.map((row) => [row.key, row.handle?.transfer_id]),
      promptFiles.length > 0 ? pairedFiles.shown : null
    ]),
    stored: draft.stored?.id,
    owner: () => JSON.stringify([account.changes, uploads.cycle, openings.tokenOf(sessionId)])
  }
  // Queueing a prompt behind the turn that is running is held back as sending one is. It is shown
  // only where the agent and the host allow it.
  const sharedReason = (recoveryBlocked || heldForFiles) && ownIndex >= 0 ? whyIds[ownIndex] : undefined
  const queueAction: SendAction | null = offers.queue.offered
    ? {
        id: queueId,
        testId: 'composer-queue',
        describedBy: sharedReason,
        disabled: !hasSuccessfulRead || !submittable(draft, carriesFiles) || busy || waiting.length > 0 || restoringFiles || pairedFiles.checking || heldForFiles,
        run: () => {
          send('queue', draft.text)
        }
      }
    : null
  // A steer carries the text the person wrote and no file. On a paired host the files of the draft
  // go only with the prompt that names it; on any other host a file the agent has not accepted is
  // left behind by a prompt sent from here, which is why Send is off for it. Steer stays off while
  // the draft holds either, and says why.
  const steerCarriesFiles = paired ? pairedFiles.checkRequired || holdsDraft || draft.attachments.length > 0 : holdsUnsentFiles(draft)
  const steerNote =
    offers.steer.offered && steerCarriesFiles && !pairedFiles.checkRequired ? (
      <p className={sharedReason ? 'visually-hidden' : 'm-hint'} id={steerNoteId}>
        {recoveryBlocked || heldForFiles ? 'A steer carries text only.' : 'A steer carries text only. Remove the files on this draft to steer with it.'}
      </p>
    ) : null
  // A turn number can recur under another opening, agent or binding.
  const turnTarget = JSON.stringify([sessionId, token, liveInstance, liveBinding?.binding_revision, liveBinding?.turn_id])
  // Steering the turn that is running with what was written. The text stays where it was written.
  const steerAction = offers.steer.offered
    ? {
        turn: turnTarget,
        id: steerId,
        testId: 'composer-steer',
        describedBy: steerNote === null ? undefined : [steerNoteId, sharedReason].filter(Boolean).join(' '),
        disabled:
          !hasSuccessfulRead ||
          draft.state !== 'bound' ||
          draft.text.trim().length === 0 ||
          steerCarriesFiles ||
          busy ||
          waiting.length > 0 || restoringFiles,
        run: () => {
          send('steer', draft.text)
        }
      }
    : null
  // The composer and tray show Stop only for a confirmed turn. A pending prompt or
  // an unknown submission outcome does not prevent an interrupt.
  const stopTurn = turnConfirmed && offers.interrupt.offered ? turnTarget : null
  const trayStop = useTurnPress(connected === true ? stopTurn : null)
  const stopTurnNow = () => {
    send('interrupt', '')
  }
  const stopAction = stopTurn !== null
    ? {
        turn: stopTurn,
        id: interruptId,
        testId: 'composer-interrupt',
        disabled: connected !== true,
        run: stopTurnNow
      }
    : null
  // The actions that are not finished, other than the newest, which the badge beside Send shows: an
  // action sent past one nobody knows the end of leaves that one listed, with its own status.
  const earlier = unresolved(mine).filter((submission) => submission !== mine.at(-1))
  // A record made under an earlier opening of the session says so, wherever it is listed.
  const underEarlier = (submission: Submission) =>
    submission.opening !== undefined && submission.opening !== token
  const earlierActions =
    earlier.length === 0 ? null : (
      <ul className="m-earlier" data-testid="earlier-actions">
        {earlier.map((submission) => (
          <li key={submission.localId}>
            <Badge tone="accent">{describeState(submission.state)}</Badge>
            <span className="small muted">{submission.label}</span>
            {underEarlier(submission) ? (
              <span className="small muted" data-testid="earlier-opening">
                Sent under an earlier opening of this session.
              </span>
            ) : null}
          </li>
        ))}
      </ul>
    )
  // The words of a record's state. A send that was not made because the terminal's window did not come back to the
  // live screen was never sent to the host, so it is not 'Refused by the host': the record carries the page's own code.
  const stateWords = (submission: Submission): string =>
    submission.error?.code === LIVE_RETURN_FAILED ? LIVE_RETURN_FAILED_WORDS : describeState(submission.state)
  // What became of the newest action, in one small line: the words of its state, and the earlier opening that it
  // was sent under, if it was. It stands in the flow above the field's line, so that a line that comes or goes moves no
  // control that a finger presses: in the group under the terminal, and in the conversation right after the group of
  // reasons above the field. In the conversation's short form at most one line stands above the row: where a reason
  // stands there, or where the session has little room, this line is not drawn (`data-away`; the style keeps its words
  // in the page for a screen reader).
  const reasonDrawn = clearNotice !== null || checkFiles || (reasonFirst !== null && !(emptyDraft && ownIndex === 0))
  const reasonStands = reasonDrawn || release !== null || retarget !== null || earlierActions !== null || steerNote !== null
  const stateAway = pane === 'semantic' && (lowRoom || (keyboardUp && reasonStands))
  const lastState = mine.slice(-1).map((submission) => (
    <p
      key={submission.localId}
      ref={stateRef}
      tabIndex={-1}
      className="ms-state"
      data-testid="send-state"
      data-state={submission.state}
      data-away={stateAway ? '' : undefined}
    >
      <span>{stateWords(submission)}</span>
      {underEarlier(submission) ? (
        // The result of a send made before the screen opened the session again: it settles its own
        // record, and says it was sent under the earlier opening.
        <span data-testid="sent-earlier">Sent under an earlier opening of this session.</span>
      ) : null}
    </p>
  ))

  // Whether the field holds nothing to send: then Stop, where the host offers it, takes Send's place.
  const fieldEmpty = draft.text.trim().length === 0 && draft.attachments.length === 0 && pairedFiles.found.length === 0
  // The switch's description, in one line: why typing is off, or what the switch is, in the host's words where it
  // gave them. A screen reader reads it with the switch; the status line says what a person needs to read first.
  const controlReason = cannotControl
    ? 'This session does not let you type into the terminal.'
    : control?.state === 'taking'
      ? ASKING
      : controlling
        ? 'Your keys go to the terminal.'
        : (control?.ended ?? 'Viewing only. Turn this on to type.')
  // What the view says of its mode, in full; the switch's line already says it where the words are its own.
  const modeWords = describeMode(control ?? { number: 0, state: 'watching', ended: null }, frame?.wheel ?? null)
  // A send that is held, or an action whose outcome nobody knows, is in the conversation: the thin
  // line says so and a tap on it goes there. Where both stand, the one that is not known shows.
  const showConversation = () => {
    remember()
    change('semantic')
    paneRef.current?.focus({ preventScroll: true })
  }
  // The way into the kept output where the view cannot be shown, and beside the ended terminal's reason.
  // The pane takes the focus, so a keyboard is not left on a control that is no longer there.
  const outputButton = (
    <Button
      data-testid="open-output"
      onClick={() => {
        remember()
        openOutput()
        paneRef.current?.focus({ preventScroll: true })
      }}
    >
      Open the output
    </Button>
  )
  const outputWay = <div className="ms-output-way">{outputButton}</div>
  const unconfirmed = waiting.some((each) => each.state === 'unknown')
  const notSent = waiting.some((each) => each.state === 'queued')
  // The terminal view says one thing under the screen, the first fact that holds (see `statusLineOf`). Where the
  // contact with the host is lost, or the session's own connection has no room, the banner stack leaves that to this
  // line and the tray holds the banner's whole text.
  const reconnecting = standing?.state === 'reconnecting' && connected === true ? standing : null
  const contactInLine =
    pane === 'terminal' && contact !== null && (connected === false || reconnecting?.capacity === true)
  const waitingWords = unconfirmed
    ? 'Your computer did not confirm your message. Show the conversation.'
    : notSent
      ? 'Your message is not sent yet. Show the conversation.'
      : null
  const statusLine =
    pane !== 'terminal'
      ? null
      : statusLineOf({
          unread: contactInLine ? unreadHost : null,
          lost: contactInLine && connected === false && unreadHost === null ? lostWords(lostSince) : null,
          limit: contactInLine && connected === true ? (contact?.title ?? null) : null,
          cannotType: cannotControl ? 'This session does not let you type into the terminal.' : null,
          ended: cannotControl || control === null || control.state === 'taking' || controlling ? null : control.ended,
          presentation: presentationLabel(presented),
          unsent: typingToProgram ? unsent : null,
          waiting: waitingWords
        })
  // Where the host offers a way to send, the terminal view has the composer above the keys, one draft with the
  // conversation. Where it offers none, the composer's facts stand in the same place without the field: why nothing
  // can be sent, what became of the earlier sends, the actions that remain and the control that opens the whole form.
  // In the conversation the field stands only where an agent is bound: with none, nothing typed there could be sent.
  const showsComposer =
    pane === 'semantic'
      ? liveBinding !== null
      : dockStands && (submitOffer.offered || offers.queue.offered || offers.steer.offered)
  const showsFacts = pane === 'semantic' || dockStands
  // The short form is the conversation's with a keyboard up, and the terminal view's until it is opened.
  const shortForm = pane === 'terminal' ? !composerOpen : keyboardUp
  // The draft's files stand as cards and paths in the composer. In the terminal view they stand only in its whole
  // form, in the group above the field's line, which scrolls: a card can be taller than the screen at a large
  // text size, and nothing in the foot has a bound. The short form shows their count on the control
  // that opens the whole form, and that control stands wherever the dock does, so where the host offers no send the
  // whole form still holds the cards: a file on the draft can always be seen and taken off.
  const draftFileCount = withheld ? 0 : draft.attachments.length + pairedFiles.found.length
  const showsFiles = !withheld && (pane !== 'terminal' || (showsFacts && composerOpen))
  // With a keyboard up one of the two stands, and a press that changes which does not move the controls under it:
  // the change waits for the pointer's release.
  const [typingIn, finishTouch] = useAfterRelease(keyboardUp && dockStands ? (inComposer ? 'composer' : 'program') : null)
  // The inset can resize the surface before the foot changes rows. Report the grid once the
  // inset and the drawn foot agree. The watch measures again when the foot catches up.
  const reportGrid = useCallback((size: TerminalGrid) => {
    if (keyboardCover.current === keyboardUp && keyboardUp === (typingIn !== null)) resize(size)
  }, [keyboardUp, typingIn, resize])
  useTellTerminalGrid(grid, terminalShown, zoom, reportGrid)

  // What a person is composing in the program's field stands over the row while they compose, on one line. It is
  // drawn beside the live line and not in it: the line says what the view says, and a composition that comes and
  // goes must not make a screen reader say the line again after each word.
  const composition = typingToProgram && composing !== null && composing !== '' ? composing : null
  // A control that ended is said once, by the frame's announcer (`useSessionSay`). Its reason stands in the row for the
  // eye and not in the live line, so that no second speaker says the loss.
  const endedWords = statusLine?.tier === 'ended' ? statusLine.words : null
  const said = endedWords === null ? statusLine : null
  // The row is always in the page, so a screen reader that watches its live line hears the words when they come.
  const thinLine = (
    <div
      className="ms-thin-row"
      // While the program's field has the focus the row keeps the height of a line, so that a composition that
      // begins or ends moves nothing under a finger: the program is sized once, with the keyboard.
      data-reserved={inProgram ? '' : undefined}
      data-composing={composition === null ? undefined : ''}
      data-empty={statusLine === null && composition === null && !inProgram ? '' : undefined}
    >
      <p className="ms-thin" role="status" data-tier={said?.tier}>
        {said === null ? null : said.tier === 'presentation' && presented !== null ? (
          <button
            type="button"
            ref={noticeButton}
            className="ms-thin-line ms-thin-statement ms-thin-opener"
            data-testid="terminal-presentation"
            data-presentation={presented.state}
            aria-label={`${said.words}. ${presented.sentence} Show all of it.`}
            aria-expanded={trayOpen}
            aria-controls={trayOpen ? trayId : undefined}
            // The press takes no focus, as the press on 'More keys and options' takes none: the program's field
            // keeps it, and the keyboard stays up.
            onMouseDown={(event) => {
              event.preventDefault()
            }}
            onClick={(event) => {
              if (trayOpener === event.currentTarget) {
                showSentence(event.currentTarget)
              } else {
                setTrayOpener(event.currentTarget)
              }
            }}
          >
            <span className="ms-thin-opener-words">
              <ComputerGlyph />
              <span>{said.words}</span>
            </span>
          </button>
        ) : said.tier === 'waiting' ? (
          <button
            type="button"
            className="ms-thin-line ms-thin-link"
            data-testid="terminal-waiting"
            data-outcome={unconfirmed ? 'unknown' : 'held'}
            onClick={showConversation}
          >
            {said.words}
          </button>
        ) : (
          <span
            className="ms-thin-words"
            data-testid={said.tier === 'cannot-type' ? 'no-terminal-input' : 'terminal-status'}
          >
            {said.words}
          </span>
        )}
      </p>
      {composition === null && endedWords === null ? null : (
        <p className="ms-thin-quiet" data-quiet={composition === null ? 'ended' : 'composing'}>
          <span
            className="ms-thin-words"
            data-testid={composition === null ? 'terminal-status' : 'terminal-composing'}
          >
            {composition ?? endedWords}
          </span>
        </p>
      )}
    </div>
  )

  // The group above the field's line stands under the terminal where the keys do. Its edges say where it is cut off.
  const groupRef = useRef<HTMLDivElement | null>(null)
  const groupStands = pane === 'terminal' && dockStands
  useLayoutEffect(() => {
    const group = groupRef.current
    if (group === null || !groupStands) return undefined
    return watchCutEdges(group)
  }, [groupStands])
  // The draft's files: cards where the host is paired, paths where it is not. Under the terminal they stand in the group
  // above the field's line; under the conversation they stand first in the composer.
  const draftFiles = (
    <>
      {showsFiles && draftFileCount > 0 ? (
        <div className="m-attachments" data-testid="draft-attachments">
          {draft.attachments.map((attachment) => {
            const row = paired ? (pairedFiles.rows.get(attachment.localId) ?? waitingRow(attachment, filesShown)) : null
            if (row !== null) {
              return (
                <UploadRowView
                  key={attachment.localId}
                  row={row}
                  attachment={attachment}
                  removal={pairedFiles.removal}
                  actions={actionsFor(pairedFiles, row, filesShown && !lockFiles && !busy && !pairedFiles.checking, heldForFiles ? sharedReason : undefined)}
                  target={target}
                  recovering={recovering}
                  unconfirmed={heldForFiles}
                  others={boundOthers(pairedFiles.rows, sessionId, attachment.localId)}
                />
              )
            }
            return (
              <span key={attachment.localId} className="m-attachment" data-upload={attachment.upload}>
                <AttachmentThumb attachment={attachment} />
                <span className="m-attachment-name">
                  <TechnicalWord text={attachment.name} />
                </span>
                <span className="m-row-detail">
                  {`${describeBytes(attachment.byteLen)} · ${UPLOAD_WORDS[attachment.upload]}`}
                </span>
                <Button
                  tone="quiet"
                  style={{ minBlockSize: target, minInlineSize: target }}
                  aria-label={`Remove ${attachment.name} from this draft`}
                  onClick={() => {
                    removedFiles.current.add(attachment.localId)
                    changeFiles((files) => files.filter((each) => each.localId !== attachment.localId))
                  }}
                >
                  Remove
                </Button>
              </span>
            )
          })}
          {pairedFiles.found.map((row) => (
            <UploadRowView
              key={row.key}
              row={row}
              attachment={null}
              removal={pairedFiles.removal}
              actions={actionsFor(pairedFiles, row, filesShown && !lockFiles && !busy && !pairedFiles.checking, heldForFiles ? sharedReason : undefined)}
              target={target}
              recovering={recovering}
              unconfirmed={heldForFiles}
              others={0}
            />
          ))}
        </div>
      ) : null}
      {/* A paired host gives no path for a file: its files are on the draft as cards above. */}
      {paired || !showsFiles ? null : (
        <AttachmentPaths sessionId={sessionId} subject={nameSession} attachments={draft.attachments} target={target} />
      )}
    </>
  )
  // Without a field the file restriction can fill the entire foot. Let it scroll
  // with the choices, including when the first message moves them below the history.
  const launcher = palette.kind === 'starts' ? (palette.lit ? 'ready' : 'blocked') : palette.kind === 'no-offer' ? 'ready' : null
  const besideChoices = pane === 'semantic' && !showsComposer && launcher !== null
  const fileReason = fileOffer.offered || connected !== true || over ? null : (
    <p className={besideChoices ? 'm-caption' : 'small muted ms-guidance'} data-testid="attach-reason">
      {fileOffer.reason}
    </p>
  )
  const setupChoices = token ? (
    <AgentSetup
      key={setupKey}
      prompt={setup}
      onNotFound={reportNotFound}
      activePlugins={
        setup && palette.kind === 'starts' && palette.lit && paletteReading?.state === 'served' &&
        paletteReading.surface.session_id === sessionId
          ? palette.offers.map((offer) => offer.plugin_id)
          : []
      }
      port={port}
      session={sessionId}
      opening={token}
      openings={setupOpenings}
    />
  ) : null

  // What stands above the field's line: the reasons sending is held back, the control that belongs to them, the earlier
  // sends. It has no bound and no scroll of its own: under the terminal it is a part of the one group that scrolls.
  const aboveField = (
    <div className="ms-compose-above">
      {reasonFirst === null && release === null && retarget === null && !checkFiles && !clearNotice &&
        !pairedFiles.canRemove ? null : (
        <div className="ms-reason-line" data-recovery={clearNotice || restoringFiles ? '' : undefined}>
          {clearNotice && (!pairedFiles.checkRequired || ownIndex < 0)
            ? <p role="status" className="m-hint">{clearNotice}</p> : null}
          {reasonFirst}
          {restored.canCheck ? (
            <CommitButton disabled={busy || pairedFiles.checking} style={{ minBlockSize: target }} onCommit={restored.check}>
              Check again
            </CommitButton>
          ) : null}
          {earlierKey ? (
            <CommitButton guard={earlierPress} style={{ minBlockSize: target }} onCommit={() => {
              if (editorVisitCurrent()) setEarlierReview(earlierKey)
            }}>
              Review earlier prompt
            </CommitButton>
          ) : null}
          {checkFiles ? (
            <CommitButton
              disabled={busy || pairedFiles.checking}
              guard={checkPress}
              style={{ minBlockSize: target }}
              onCommit={pairedFiles.checkDraft}
            >
              Check draft files
            </CommitButton>
          ) : null}
          {pairedFiles.canRemove ? (
            <CommitButton
              tone="danger"
              disabled={busy || pairedFiles.checking}
              guard={removePress}
              style={{ minBlockSize: target }}
              onCommit={pairedFiles.removeFromPhone}
            >
              Remove from phone
            </CommitButton>
          ) : null}
          {release}
          {retarget}
        </div>
      )}
      {reasonRest}
      {earlierActions}
      {steerNote}
      {besideChoices ? null : fileReason}
    </div>
  )

  // The field grows with its text, to the style file's most lines while a keyboard is up (one line
  // where the room is low) and as far as its style allows otherwise; it scrolls to the line of its
  // caret after each change of its form or its height. While it shows fewer lines than the draft
  // holds, a mark says how many. While the program's field has the keyboard the composer is not drawn and
  // the field has no box to measure; the field is fitted again in the commit that draws it (`typingIn`), so
  // that it is never drawn at a height, or with a mark, taken while it had none. In the conversation the field is drawn
  // only once an agent is read (`showsComposer`), which can come after the view's first commit: it is fitted and watched
  // from the commit that draws it. Each run's clean-up ends the earlier watch before the next run starts one.
  useLayoutEffect(() => {
    const area = fieldRef.current
    const session = sessionRef.current
    if (area === null || session === null) return
    const fitNow = () => {
      const most = Math.max(1, parseFloat(getComputedStyle(session).getPropertyValue('--composer-lines')) || 1)
      // The terminal view's short form is one line; the conversation's, under a keyboard, as many as the room allows.
      const lines = pane === 'terminal' ? (composerOpen ? null : 1) : keyboardUp ? (lowRoom ? 1 : most) : null
      const found = fitField(area, lines, lineEnd.current)
      const hidden = lines !== null && found !== null && !found.whole ? found.lines : null
      setFit((was) => (was?.lines === hidden ? was : hidden === null ? null : { lines: hidden }))
    }
    fitNow()
    refit.current = fitNow
    const watch = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(fitNow)
    // The field takes the frame's width, so a change of the frame's size is a change of the field's. A frame that is held
    // at a height does not follow the field's height, which its style can change alone (the form, the keyboard, the
    // window's height), so the field is watched too: a field that is no longer the height the frame holds is fitted
    // again, and the frame is given its height.
    watch?.observe(area.parentElement ?? area)
    if (area.parentElement !== null) watch?.observe(area)
    return () => {
      refit.current = null
      watch?.disconnect()
    }
  }, [keyboardUp, lowRoom, pane, composerOpen, typingIn, draft.text, draftsStatus, showsComposer])

  // The mark of more lines stands beside the field's text, inside the field's frame, never over it: while it
  // shows, the text's end padding is the mark's own measured width (and its place from the edge) and a gap, so
  // the text wraps before the mark. The field is then fitted again, for the lines the narrower text now takes.
  useLayoutEffect(() => {
    const frame = fieldRef.current?.parentElement
    if (frame === null || frame === undefined) return
    const mark = frame.querySelector('.ms-field-more')
    const place = () => {
      if (mark === null) frame.style.removeProperty('--field-end')
      else frame.style.setProperty('--field-end', `calc(${String(mark.getBoundingClientRect().width + 1)}px + var(--gap-2))`)
      refit.current?.()
    }
    place()
    if (mark === null || typeof ResizeObserver === 'undefined') return
    // The mark's own size follows the text size and not the count of lines: the text's room follows the mark's size,
    // so a change of the text size on a standing draft cannot put the mark over the text again.
    let width = mark.getBoundingClientRect().width
    const watch = new ResizeObserver(() => {
      const now = mark.getBoundingClientRect().width
      if (Math.abs(now - width) < 0.5) return
      width = now
      place()
    })
    watch.observe(mark)
    return () => {
      watch.disconnect()
    }
  }, [fit])

  return (
    <div
      className="m-session"
      ref={sessionRef}
      // A tap can move focus off the editor just before the browser delivers its click.
      onMouseDownCapture={showingEarlier ? (event) => {
        const node = event.target
        if (event.button !== 0 || !(node instanceof Element) || node.closest('textarea, input, [contenteditable]')) return
        // On Android, Back takes focus before its click removes the editor.
        if (surface === 'android' && node.closest('[data-sheet-close]')) return
        if (node.closest('.sheet-layer')?.querySelector('[data-prompt-review]')) event.preventDefault()
      } : undefined}
      data-pane={pane}
      data-keyboard={keyboardUp ? '' : undefined}
      // The low-room state: the session holds fewer lines of the composer field's text than the style file's room says.
      // A session with no composer field has nothing to count the lines of, and is never low.
      data-low-room={lowRoom ? '' : undefined}
      // The composer's one short form: the field with its controls beside it, while a keyboard is up or the window is low.
      data-composer={shortForm || (pane !== 'terminal' && lowRoom) ? 'line' : undefined}
      data-typing={typingIn ?? undefined}
    >
      {/* The session's skeleton, the same in both views: the notices stand first, above the body that scrolls, so that the switch row does not lie over them; the body holds the switch row and the view, and the foot stands under it. Each slot is one node with one parent, and a slot with nothing in it takes no room. */}
      <Sheet
        key={clearing?.serial ?? 'no-clear'}
        open={clearing !== null}
        held={pairedFiles.checking}
        title="Review draft files"
        closeLabel="Back to draft"
        returnTo={lineRef}
        onClose={pairedFiles.dismissReview}
      >
        {clearing ? (
          <>
            <ReviewFiles files={clearing.files} message={pairedFiles.discardUnknown
              ? 'The earlier Clear is unconfirmed. Clear removes every file listed here.'
              : 'Check the host’s list. Clear removes all files from this draft.'} />
            <ClearDecision pending={pairedFiles.checking} onClear={pairedFiles.confirmClear} target={target} />
          </>
        ) : null}
      </Sheet>
      <Sheet
        open={showingEarlier && releasedReview === earlierReview}
        title={asking ? 'Discard new message?' : 'Review earlier prompt'}
        alertDescriptionId={asking ? discardHint : undefined}
        description={(
          <span data-prompt-review={keyboardUp ? UNCONFIRMED_SUMMARY : ''}>
            <span role="status" className={keyboardUp || !resultText ? 'visually-hidden' : undefined}>{resultText}</span>
            {keyboardUp ? (
              <span className="ms-prompt-outcome" aria-hidden={resultText ? true : undefined}>
                {shortOutcome}{moved ? ' Session changed.' : ''}
              </span>
            ) : null}
          </span>
        )}
        closeLabel={asking ? 'Cancel discard' : 'Back to draft'}
        returnTo={lineRef}
        onClose={closeEarlier}
      >
        {asking || showResult ? null : (
          <>
            <p data-prompt-review="">The earlier prompt may still run. Check the session before sending another message.</p>
            {restoringFiles ? <p>Your note and files stay on this draft.</p> : null}
          </>
        )}
        {asking ? (
          <>
            <p data-prompt-review="" id={discardHint}>This discards only your new message.</p>
            <DiscardMessage target={target} keep={closeEarlier} discard={() => setEarlierReview(null)} />
          </>
        ) : different === null || !writing ? (
          <CommitButton style={{ minBlockSize: target }} disabled={!writeAllowed} guard={startWriting}
            onCommit={() => {
              if (newRoute && newAction && currentTarget && editorVisitCurrent() &&
                receiptReads.version(receiptIds) === receiptVersion) {
                setEditor({
                  visit: visitKey, route: { target: currentTarget, action: newAction, change: null },
                  reviewed: reviewState, text: '',
                  receipts: [...new Set(receiptIds)], openedAt: receiptVersion
                })
              }
            }}>
            Write a new message
          </CommitButton>
        ) : (
          <>
            <label className="form-field ms-new-message">
              New message
              <textarea ref={newField} rows={3} value={different} onChange={event => {
                if (editor) setEditor({ ...editor, text: event.currentTarget.value })
              }} />
            </label>
            {destinationWords ? <p id={destinationId} style={{ overflowWrap: 'anywhere' }}>{destinationWords}</p> : null}
            {changed && showChoice ? (
              <CommitButton style={{ minBlockSize: target }} disabled={!!dismissal} guard={acceptResult}
                aria-disabled={(moved && !destinationName) || undefined}
                onCommit={() => {
                  if (editing && editorVisitCurrent() && receiptReads.version(receiptIds) === receiptVersion) {
                    settleChoice()
                    setEditor({ ...editor, reviewed: reviewState })
                    newField.current?.focus({ preventScroll: true })
                  }
                }}>
                Review result
              </CommitButton>
            ) : showChoice ? (
              <CommitButton style={{ minBlockSize: target }} data-move-new=""
                aria-describedby={destinationName ? destinationId : undefined}
                aria-disabled={!destinationName || moveWaiting || undefined}
                onFocusCapture={() => setMoveFocused(true)} onBlurCapture={() => setMoveFocused(false)}
                disabled={!!dismissal || (moveWaiting && !moveFocused)} guard={acceptRoute}
                onCommit={() => {
                  if (!editing || !currentTarget || !newAction || !newRoute || !destinationName || !editorVisitCurrent() ||
                    receiptReads.version(receiptIds) !== receiptVersion || receiptReads.processing(receiptIds)) return
                  settleChoice()
                  const changedTarget = editor.route.change === 'target' || !sameTarget(editor.route.target, currentTarget)
                  setEditor({ ...editor, route: {
                    target: currentTarget, action: newAction, change: changedTarget ? 'target' : 'method'
                  } })
                  newField.current?.focus({ preventScroll: true })
                }}>
                Move new message here
              </CommitButton>
            ) : null}
            {duplicate ? <p role="status">Write a different message.</p> : null}
            <CommitButton style={{ minBlockSize: target }} disabled={!readyText} guard={sendNewPress}
              aria-describedby={!moved && destinationWords ? destinationId : undefined}
              onTouchEnd={(event) => {
                // The release already checked the prompt. If Send becomes disabled before Android's
                // mouse press, that press can move focus from the editor to the page behind the sheet.
                if (surface === 'android' && document.activeElement === newField.current && event.cancelable &&
                  event.touches.length === 0 && event.changedTouches.length === 1 &&
                  (reading.current || receiptReads.processing(receiptIds))) event.preventDefault()
              }}
              onCommit={() => { void sendNew() }}>
              {accepted?.action === 'queue' ? 'Queue new message' : 'Send new message'}
            </CommitButton>
          </>
        )}
      </Sheet>
      <Sheet
        open={reviewing}
        dismissDelay={SETTLE_MS}
        title="Check files"
        closeLabel="Back to draft"
        returnTo={lineRef}
        onClose={() => setReview(null)}
      >
        {reviewing ? (
          <ReviewFiles
            files={boundFiles(sessionId, draft.attachments, pairedFiles.rows, pairedFiles.found)}
            message={CHANGED_BEFORE_REMOVE}
          />
        ) : null}
      </Sheet>
      <div className="ms-notices">
        <BannerStack
          lead={contact && !contactInLine ? <Banner tone={contact.tone} title={contact.title} detail={contact.detail} /> : null}
          fallback={paneRef}
        >
        {withheld ? (
          <Banner
            tone="warning"
            title="Files changed"
            detail={standing.via === 'share' ? 'Review the draft outside this share.' : 'Ask the owner for file access.'}
          />
        ) : null}
        <StandingBanner
          record={opened}
          screen={sessionRef}
          target={target}
          settled={`${terminal?.state ?? ''}|${control?.state ?? ''}|${String(canControl)}`}
          onBack={goBack}
          onRetry={() => {
            // The banner goes with the retry, and the focus that was on it goes to the pane: a keyboard
            // is not left on a button that is no longer there.
            retry()
            paneRef.current?.focus({ preventScroll: true })
          }}
        />
        {showFolder && where && 'differentFolder' in where ? (
          <StartFolderNotice
            path={where.differentFolder}
            onDismiss={() => {
              setFolderDismissed(true)
              paneRef.current?.focus({ preventScroll: true })
            }}
          />
        ) : null}
        {lifecycle.banner ? (
          <Banner
            tone={lifecycle.banner.tone}
            title={lifecycle.banner.title}
            detail={lifecycle.banner.detail}
            action={
              <>
                {keptEntryLine === null || onOpenKept === undefined ? null : (
                  <Button onClick={onOpenKept}>Kept drafts</Button>
                )}
                <Button onClick={lifecycle.acknowledge}>Dismiss</Button>
              </>
            }
          />
        ) : null}
        {draftsStatus !== 'memory-only' && draftsProblem === null && lifecycle.durable ? null : (
          <Banner
            tone="warning"
            title="This device will not keep what you write"
            detail="Storage refused it. The draft is here and you can still send it; it will not survive the application being closed."
            action={
              draftsStatus === 'memory-only' ? (
                <Button
                  data-testid="drafts-retry"
                  onClick={() => {
                    void book.hydrate()
                  }}
                >
                  Try again
                </Button>
              ) : undefined
            }
          />
        )}
        </BannerStack>
      </div>
      <div className="ms-body" ref={bodyRef}>
      <div className="ms-switch" ref={switchRef}>
        <ViewSwitch
          view={view}
          onChange={(next) => {
            remember()
            change(next)
          }}
        />
      </div>
        {pane === 'semantic' && (approvalNotice !== null || (read !== null && read.refusal !== null)) ? (
          // The approval's notice and the refusal of the read stand here, above the list and outside its scroller, so that
          // the stream opening at its end and moving as it grows does not carry them away.
          <div className="ms-chat-notices" data-testid="chat-notices">
            {approvalNotice === null ? null : (
              <ApprovalOffer
                notice={approvalNotice}
                onOpenTerminal={() => {
                  remember()
                  change('terminal')
                }}
              />
            )}
            {read !== null && read.refusal !== null ? (
              <Banner tone="warning" title="This conversation could not be read" detail={read.refusal} />
            ) : null}
          </div>
        ) : null}

      <div className="m-pane ms-view" ref={paneRef} tabIndex={-1} onScroll={remember}>
        {pane === 'semantic' ? (
          <Stream
            items={session.conversation.nodes}
            caption={caption}
            keeper={keeper}
            sends={mine}
            aim={currentTarget}
            earlierRun={lifecycle.earlierRun}
            notes={historyNotes}
            panel={standingOpen && !over ? <SessionImagesPanel images={images} target={target} /> : null}
            launcher={launcher}
            foot={
              <>
                {palette.kind === 'no-offer' ? setupChoices : null}
                <Palette
                  // A different agent can advertise the same command while the person holds a press.
                  key={palette.kind === 'commands' ? JSON.stringify([token, liveInstance, liveBinding?.binding_revision]) : undefined}
                  state={palette}
                  armed={start.armed}
                  flying={chips.flying}
                  target={target}
                  onStart={(offer) => {
                    start.press(offer)
                  }}
                  onTerminal={showTerminalOnTab}
                />
                {palette.kind === 'no-offer' ? null : setupChoices}
                {besideChoices ? fileReason : null}
              </>
            }
            // Before the first answer the conversation is being read, which is not the same as
            // empty: the view says which it knows.
            emptyWords={emptyWordsOf({
              read: read !== null,
              refused: read !== null && read.refusal !== null,
              over,
              settled,
              bound: liveBinding !== null,
              palette
            })}
            openLink={openLink}
            session={sessionId}
            opening={token ?? ''}
            over={over}
          />
        ) : pane === 'output' ? (
          // What the session wrote, as the host keeps it: read as the desktop reads it, under this
          // screen's opening so the output is the grant's, and kept where the reader left it when
          // the view changes.
          <RetainedOutput
            key={versions.key}
            sessionId={sessionId}
            gate={gate}
            phone={versions}
            onClose={closeOutput}
          />
        ) : liveScreen === false ? (
          <div className="m-empty">
            <p data-testid="no-live-screen">{NO_LIVE_SCREEN_WORDS}</p>
            {outputWay}
          </div>
        ) : !showsLiveScreen ? (
          // No view is attached until the host says the session is open, and none is once it is not.
          <div className="m-empty">
            <p data-testid="terminal-unavailable">
              {over ? 'The terminal is not shown: this session is no longer open here.' : 'Reaching the session…'}
            </p>
            {outputWay}
          </div>
        ) : (
          <>
            {terminal?.state === 'ended' ? (
              <Banner
                tone="warning"
                title="Terminal not attached"
                detail={terminal.reason}
                action={
                  <>
                    <Button
                      id={attachAgainId}
                      data-testid="attach-again"
                      onClick={(event) => {
                        attachAgain.press(event)
                        again()
                      }}
                    >
                      Attach again
                    </Button>
                    {outputButton}
                  </>
                }
              />
            ) : null}
            <PhoneTerminal
              screen={frame}
              busy={terminal === null || terminalWaiting || moving}
              ended={terminal?.state === 'ended'}
              openingKey={openingKey}
              shift={shift}
              roomNow={roomNow}
              onPan={pan}
              surfaceRef={grid.surfaceRef}
              probeRef={grid.probeRef}
              mode={mode}
              zoom={zoom}
              onZoom={(steps) => {
                setZoom((index) => zoomBy(index, steps))
              }}
              controlling={controlling}
              onTap={toggle}
              onPreventedTap={finishTouch}
              // The way back stands on the screen while the window is above the live screen, the view can move
              // and the tray is shut; an open tray holds it beside the place words.
              onLive={aboveLive(frame) && movable && !trayOpen ? live : null}
              programWheel={frame?.wheel ?? null}
              onProgramWheel={(at, turns) => {
                toProgram({
                  kind: 'wheel',
                  column: at.column,
                  line: at.line,
                  turns,
                  shift: false,
                  alt: false,
                  control: false
                }).catch(() => {
                  // A refusal here is control that has just ended, which the view's state says, or a return to
                  // the live screen that failed, which the unsent words say.
                })
              }}
            />
          </>
        )}
      </div>
      {pane === 'terminal' && !dockStands ? thinLine : null}
      </div>

      {/*
       * Under the terminal what stands above the field's line is one group, in this order on the screen and in the page:
       * the status line, the draft's files, the reasons and the earlier sends, the state of the newest send. It is the
       * one part that gives way where the room is short (session.css), and it is a scroll of its own: the field's line,
       * the keys and the program's place stand under it and never scroll.
       */}
      {groupStands ? (
        <div className="ms-above" ref={groupRef} data-typing={typingIn ?? undefined}>
          {thinLine}
          {draftFiles}
          {aboveField}
          {lastState}
        </div>
      ) : null}

      <div className="m-composer ms-composer">
        {/* The foot's body holds the row of agent starts (where it follows control) and the composer; one box that takes the height of its rows and never scrolls, so a line that stands in it or leaves it moves only what lies above it. */}
        <div className="m-composer-body">
          <LaunchChips
            chips={staleTerminal ? { ...chips, lit: false } : chips}
            controlNumber={control?.number ?? null}
            typing={typingToProgram}
            target={target}
            keyboardUp={keyboardUp}
            lowRoom={lowRoom}
            terminalRoom={grid.terminalRoom}
          />
          {/*
           * The composer: in the conversation its whole form or, with a keyboard up, its short form; in the terminal
           * view, where the host offers a send, its short form above the keys, one draft with the conversation. The
           * session says which of the field and the keys stands while a keyboard is up (`data-typing`). The draft's
           * files stand first in it.
           */}
          <div
            className="ms-compose"
            onFocus={(event) => {
              if (event.target instanceof HTMLTextAreaElement) setInComposer(true)
            }}
            onBlur={(event) => {
              if (event.target instanceof HTMLTextAreaElement) setInComposer(false)
            }}
          >
          {pane === 'terminal' ? null : draftFiles}
          {showsComposer ? (
            <label className="visually-hidden" htmlFor={`composer-${sessionId}`}>
              Message this session
            </label>
          ) : null}
          {showsFacts ? (
            <>
              {pane === 'terminal' ? null : aboveField}
              {/* The state of the newest send stands in the flow right above the field's line (under the terminal it stands in the group above the foot). */}
              {pane === 'terminal' ? null : lastState}
              <div className="m-composer-line ms-composer-line" ref={lineRef} tabIndex={-1}>
                {showsComposer ? (
                <div className="ms-field">
                  {field}
                  {fit === null ? null : (
                    <>
                      <button
                        type="button"
                        className="ms-field-more"
                        aria-label={`${String(fit.lines)} lines. Show more of the draft`}
                        aria-describedby={markHint}
                        style={{ minBlockSize: target, minInlineSize: target }}
                        onPointerDown={guard.pressed}
                        onClick={() => {
                          // The press takes the field's focus like every press that blurs it, so it takes the guard's
                          // snapshot first. The mark goes with the keyboard: the focus goes where it goes after a
                          // sheet, never to the page's body. In the terminal view the field stays one line until
                          // the whole form is open, so the mark that says there is more of the draft opens it.
                          guard.pressed()
                          if (pane === 'terminal') setComposerOpen(true)
                          leaveField()
                          focusAfterSheet()?.focus({ preventScroll: true })
                        }}
                      >
                        {/*
                          The count stands in a box of one width for its count of figures (a figure's width in this type
                          times the figures), so the mark's width follows the count of figures and the text size, never
                          the shape of the number. This is what lets the fit end: a wider label gives the text a narrower
                          column, a narrower column never gives fewer lines, and more lines never give a narrower label,
                          so each new count of figures (9 to 10, 99 to 100) costs one pass and the passes stop. The
                          count and the word are one item of the button's grid.
                        */}
                        <span className="ms-field-more-label">
                          <span className="ms-field-more-count" style={{ inlineSize: `${String(String(fit.lines).length)}ch` }}>
                            {fit.lines}
                          </span>
                          <span className="ms-field-more-unit">{' lines'}</span>
                          <svg viewBox="0 0 24 24" width="20" height="20" aria-hidden="true" focusable="false">
                            <path
                              d="m6 15 6-6 6 6"
                              fill="none"
                              stroke="currentColor"
                              strokeWidth="1.8"
                              strokeLinecap="round"
                              strokeLinejoin="round"
                            />
                          </svg>
                        </span>
                      </button>
                      <span className="visually-hidden" id={markHint}>
                        {pane === 'terminal' ? 'Closes the keyboard and opens the whole composer.' : 'Closes the keyboard.'}
                      </span>
                    </>
                  )}
                </div>
                ) : null}
                <div className="ms-composer-actions">
                {pane === 'terminal' ? (
                  // The short form holds the field and Send; what needs more room (the reasons sending is held back,
                  // earlier sends, files) is in the whole form, which this control opens and closes.
                  <button
                    type="button"
                    className="ms-attach-button ms-compose-more"
                    data-testid="composer-form"
                    aria-label={
                      composerOpen
                        ? 'Show less of the composer'
                        : draftFileCount === 0
                          ? 'Show all of the composer'
                          : `Show all of the composer. ${String(draftFileCount)} ${draftFileCount === 1 ? 'file' : 'files'} on the draft`
                    }
                    aria-expanded={composerOpen}
                    data-files={composerOpen || draftFileCount === 0 ? undefined : draftFileCount}
                    style={{ minBlockSize: target, minInlineSize: target }}
                    onPointerDown={guard.pressed}
                    onClick={() => {
                      setComposerOpen(!composerOpen)
                    }}
                  >
                    <span aria-hidden="true">{composerOpen ? '▾' : '▴'}</span>
                    {composerOpen || draftFileCount === 0 ? null : (
                      <span className="ms-compose-count" aria-hidden="true">
                        {draftFileCount}
                      </span>
                    )}
                  </button>
                ) : null}
                <AttachControl
                  session={sessionId}
                  drawn={showsComposer || fileOffer.offered}
                  disabled={!fileOffer.offered || lockFiles || withheld || pairedFiles.checkRequired}
                  target={target}
                  leaveField={leaveField}
                  onPress={guard.pressed}
                  focusWhenGone={focusAfterSheet}
                >
                  {(close, asked) => (
                    <AttachmentPicker
                      surface={surface}
                      camera={camera}
                      disabled={!fileOffer.offered || lockFiles || withheld || pairedFiles.checkRequired}
                      onPicked={(files) => {
                        close()
                        // A file belongs to the session that asked for it, and goes to no other session's draft,
                        // however long the system's picker stayed open. The same session under a new opening takes
                        // it as it takes any picked file, whether attaching is offered again yet or not.
                        if (asked !== sessionId || lockFiles || withheld || pairedFiles.checkRequired) return
                        for (const { picked, file } of files) {
                          const admission = admit(picked, surface)
                          if (!admission.admitted) {
                            say(admission.reason, 'danger')
                            continue
                          }
                          if (paired) pairedFiles.send(picked, file)
                          else upload(picked, file)
                        }
                      }}
                    />
                  )}
                </AttachControl>
                {showsComposer ? (
                <SendControl
                  // Returning from file review starts the same settle time as a new opening.
                  key={`send:${sessionId}:${token ?? ''}:${reviewing || clearing !== null ? 'review' : 'draft'}`}
                  sendId={sendId}
                  prompt={prompt}
                  describedBy={describedBy}
                  sendDisabled={
                    !hasSuccessfulRead ||
                    !submittable(draft, carriesFiles) ||
                    !submitOffer.offered ||
                    busy ||
                    waiting.length > 0 || restoringFiles ||
                    pairedFiles.checking ||
                    heldForFiles
                  }
                  onSend={() => {
                    send('submit', draft.text)
                  }}
                  fieldEmpty={fieldEmpty}
                  steer={steerAction}
                  queue={queueAction}
                  // In the terminal view Stop is not on Send: the dock's tray holds it, where the host offers an interrupt,
                  // so Send keeps its slot.
                  stop={pane === 'terminal' ? null : stopAction}
                  target={target}
                  leaveField={leaveField}
                  onPress={guard.pressed}
                  typedRef={typedHere}
                  pressed={sendPress}
                  onDropped={onDropped}
                  focusWhenGone={focusAfterSheet}
                />
                ) : null}
                </div>
              </div>
              {/*
               * Always drawn, so a screen reader that watches it hears the words when they arrive. The words stand on
               * the composer's top edge, out of its flow and out of the reach of a finger (session.css), so that
               * they move and cover no control; each drop is a new element, which a screen reader says again.
               */}
              <p ref={droppedRef} className="ms-dropped" role="status" data-testid="press-dropped">
                {dropped === null ? null : <span key={dropped.count}>{dropped.words}</span>}
              </p>
            </>
          ) : null}
          </div>
          {dockStands ? (
            <TerminalDock
              surface={surface}
              latch={latch}
              keysOff={!controlling || !canControl}
              origin={pressOrigin}
              onKey={(key, locks, began) => {
                tapKey({
                  key,
                  locks,
                  held: controlling && canControl,
                  began,
                  now: pressOrigin(),
                  latch: latchNow.current,
                  setLatch: (next) => {
                    latchNow.current = next
                    setLatch(next)
                  },
                  takeLatch,
                  toProgram
                })
              }}
              control={{
                id: modeButtonId,
                held: controlling,
                asking: control?.state === 'taking',
                disabled: control === null || (mode === 'view' && !canControl),
                reason: controlReason,
                reasonId: noControlId,
                onTake: () => {
                  interrupt()
                  takeControl()
                },
                onRelease: () => {
                  interrupt()
                  lookAround()
                }
              }}
              stop={
                stopTurn !== null ? (
                  <CommitButton
                    id={interruptId}
                    title="Interrupt the current turn"
                    data-testid="composer-interrupt"
                    disabled={connected !== true}
                    style={{ minBlockSize: target, minInlineSize: target }}
                    guard={trayStop}
                    onCommit={stopTurnNow}
                  >
                    Stop
                  </CommitButton>
                ) : null
              }
              trayId={trayId}
              trayOpener={trayOpener}
              onTray={setTrayOpener}
              tray={
                <TerminalTray
                  zoom={zoom}
                  mode={mode}
                  room={room}
                  onMove={(across, down) => {
                    if (frame === null) return
                    pan({ across: across * frame.window.columns, down: down * frame.window.rows })
                  }}
                  note={note}
                  warnings={terminalWarnings}
                  position={terminalPosition}
                  onLive={aboveLive(frame) && movable ? live : null}
                  modeWords={modeWords}
                  contact={
                    !contactInLine || contact === null
                      ? null
                      : contact.detail === undefined
                        ? contact.title
                        : `${contact.title.replace(/\.$/, '')}. ${contact.detail}`
                  }
                  unsent={typingToProgram ? unsent : null}
                  attaching={terminal === null}
                  presented={presented}
                  sentenceRef={sentenceRef}
                  keyboardUp={keyboardUp}
                  onHideKeyboard={() => {
                    // A person who lowers the keyboard wants to read the terminal: the tray goes with it, and the
                    // focus rests on the pane, so a screen reader and a hardware keyboard keep a place and no keyboard comes back.
                    leaveField()
                    setTrayOpener(null)
                    paneRef.current?.focus({ preventScroll: true })
                  }}
                  onOutput={() => {
                    remember()
                    openOutput()
                    paneRef.current?.focus({ preventScroll: true })
                  }}
                />
              }
            />
          ) : null}
          {/* The program's field has a place of its own, one pixel high whether or not it is there, so taking control moves nothing. */}
          {dockStands ? <div className="ms-program">{typingToProgram ? programField : null}</div> : null}
        </div>
      </div>
    </div>
  )
}

/**
 * Takes the focus from the field that has it, so that the software keyboard goes. What the field
 * holds, where its selection lies and how far it has scrolled stay: a blur changes none of them.
 */
function leaveField(): void {
  const active = document.activeElement
  if (active instanceof HTMLTextAreaElement || active instanceof HTMLInputElement) active.blur()
}

/**
 * What a file shows before this window has a row for it: it is being checked. A card that is
 * already sent and has no row is checked until what the device keeps for the session has been read
 * and shown, and is said to be on the draft only after that.
 */
function waitingRow(attachment: DraftAttachment, filesShown: boolean): UploadRow {
  return {
    key: attachment.localId,
    sessionId: null,
    name: attachment.name,
    byteLen: attachment.byteLen,
    phase:
      attachment.upload === 'failed'
        ? { kind: 'cancelled', released: null }
        : attachment.upload === 'uploaded' && (filesShown || attachment.handle === null)
          ? { kind: 'bound' }
          : { kind: 'checking' },
    handle: attachment.handle,
    note: null,
    awaited: attachment.upload === 'uploading'
  }
}

/** The files bound to this session's draft besides `key`. */
function boundOthers(rows: ReadonlyMap<string, UploadRow>, sessionId: string, key: string): number {
  return [...rows.values()].filter(
    (row) => row.sessionId === sessionId && row.key !== key && row.phase.kind === 'bound'
  ).length
}

/** What a person can do to the file a row stands for. */
function actionsFor(files: PairedFiles, row: UploadRow, canChange: boolean, reason: string | undefined): UploadActions {
  const needsRead = row.phase.kind === 'bound' || (row.phase.kind === 'checking' && !files.unlisted)
  return {
    cancel: () => {
      files.cancel(row.key)
    },
    remove: needsRead && files.checkRequired ? null : needsRead && !canChange ? undefined : () => files.remove(row.key),
    removeReason: needsRead && !canChange ? reason : undefined,
    add: canChange && !files.checkRequired ? () => files.add(row) : undefined
  }
}

/** Where a file's upload stands, in words. */
const UPLOAD_WORDS: Readonly<Record<DraftAttachment['upload'], string>> = {
  uploading: 'uploading',
  uploaded: 'uploaded',
  failed: 'not uploaded'
}
