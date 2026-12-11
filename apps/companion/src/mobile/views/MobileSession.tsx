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
 * the session's cell under the finger, while it reads the wheel, and the terminal keys and the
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
import { useSessionImages } from '../../app/session-images'
import { useSessionOpening } from '../../app/opening'
import { useHeldConnection } from '../../app/rights'
import { AttachmentPaths } from '../../components/AttachmentPaths'
import { AttachmentThumb } from '../../components/AttachmentThumb'
import { UploadRowView, type UploadActions } from '../components/upload-row'
import { usePairedFiles, type PairedFiles } from '../usePairedFiles'
import type { UploadRow } from '../../model/paired-uploads'
import {
  approvalNoticeFor,
  phoneAttachOffer,
  composerInstance,
  composerOffers,
  hasUnreadRequest,
  slashCommandsFor,
  subjectOf,
  withheldTotal,
  type ComposerAction,
  type ComposerOffers
} from '../../model/agent'
import type { ConversationItem } from '../../model/conversation'
import { claimWasLost, keptEntry } from '../../model/draft-book'
import { entryLabel, nodeKindLabel } from '../../model/entry-label'
import { Badge, Banner, Button, Segmented } from '../../components/ui'
import { StandingBanner } from '../../components/StandingBanner'
import { TechnicalWord } from '../../components/TechnicalWord'
import { isOver, rightsOf } from '../../model/openings'
import {
  failureCode,
  failureMessage,
  failureRetry,
  failureWords,
  type SessionSubject
} from '../../host/port'
import {
  adoptFirstTarget,
  againstCurrent,
  connectionLost,
  edit,
  holdsUnsentFiles,
  notSubmittableBecause,
  startDraft,
  submittable,
  type DraftAttachment,
  type DraftTarget
} from '../../model/drafts'
import {
  answered,
  answeredState,
  describeState,
  queued,
  awaitsHost,
  reconnectBanner,
  applyReceipt,
  SEND_ANYWAY_WORDS,
  sendOutcomeOf,
  unconfirmedWords,
  unresolved,
  wasRefused,
  failed,
  outcomeOf,
  UNKNOWN_OUTCOME_WORDS,
  type Submission
} from '../../model/receipts'
import type { Supersession } from '../../model/receipt-reads'
import { draftMark, readBeforeQuoting, useReceiptReads } from '../../app/receipts'
import { useLinkFit } from '../../markdown/link-fit'
import { useLinkPress } from '../../markdown/link-press'
import { renderMarkdown } from '../../markdown/render'
import type { TerminalGrid, TerminalRoom, TerminalScreen, TerminalWheel } from '../../host/port'
import { portUnderMark } from '../../host/stamped'
import { leftBlankOnPhone, stretchesOf, styleOf } from '../../terminal/cells'
import { selectionRule } from '../../terminal/frame'
import { cellUnder, dragRows, heldTurns, type TerminalCell } from '../../terminal/input'
import {
  ASKING,
  ATTACHING,
  modeOf,
  noteWords,
  placeOf,
  presentationOf,
  WAITING,
  warningsOf,
  ZOOM_DEFAULT_INDEX,
  ZOOM_STEPS,
  zoomBy,
  type ViewMode
} from '../../terminal/modes'
import {
  beginDrag,
  dragTo,
  releaseDrag,
  restartDrag,
  type Cells,
  type CellSize,
  type HeldDrag,
  type Point
} from '../../terminal/pan'
import { useFocusWhenControlEnds, useOwnControl } from '../../terminal/focus'
import { moveFocus, useProgramKeyboard, type Latched } from '../../terminal/keyboard'
import { focusEscape, readingOf, SENTINEL } from '../../terminal/keys'
import { FALLBACK_GRID, useTerminalView } from '../../terminal/view'
import { SessionImagesPanel } from '../components/session-images'
import { AttachmentPicker } from '../components/picker'
import { AttachControl } from '../session/AttachControl'
import { BannerStack } from '../session/BannerStack'
import { CloseSession } from '../session/CloseSession'
import { useCompositionGuard } from '../session/composition-guard'
import { fitField } from '../session/field-fit'
import { LaunchChips } from '../session/LaunchChips'
import { SendControl, createPressRecord, type Role, type SendAction } from '../session/SendControl'
import { tapKey } from '../session/key-send'
import { TerminalDock } from '../session/TerminalDock'
import '../session/session.css'
import { useCameraControl } from '../model/camera'
import { afterKey, held as holds, NO_LATCH, type Latch } from '../model/accessory'
import { ask } from '../model/call'
import { describeMode } from '../model/gestures'
import { holdOnEdge, putBack, type Position } from '../model/keyboard'
import { readHanded } from '../model/handover'
import { admit, describeBytes, type Picked } from '../model/media'
import { useChannelMessages } from '../../app/channel-messages'
import { useBook } from '../../app/drafts'
import type { Lifecycle } from '../useLifecycle'
import { minimumTarget, type Surface } from '../platform'
import { ApprovalOffer } from '../../views/Approvals'
import { RetainedOutput } from '../../views/Output'

/** Which of the three views is showing. */
type Pane = 'semantic' | 'terminal' | 'output'

/** How long nothing about the keyboard or the page's pan has changed before the field's place is worked out once more. */
const SETTLE_MS = 150

/** One node as the phone holds it. */
interface ReadNode {
  readonly id: string
  /** What the node is called, in words. */
  readonly role: string
  /** The kind's identifier, which is data on the node and never a word on the screen. */
  readonly kind: string
  readonly text: string
  /** True when the text is Markdown the allowlisted renderer draws. */
  readonly markdown?: boolean
  /** True when the text is made of technical words, paths here, that break at their separators. */
  readonly technical?: boolean
}

/** No image has been imported: a renderer never fetches one on a person's behalf. */
const NO_IMAGES: ReadonlyMap<string, string> = new Map()

/** What a submission of an interrupt is called where it is listed: it carries no text of its own. */
const INTERRUPT_LABEL = 'Interrupt the turn'

/**
 * What is said of a press on Send or Stop that the button's change dropped. It names no control and gives no
 * instruction: the press may have been a double tap whose first tap was the one that counted, or it may have
 * met a control that was gone by the release.
 */
const DROPPED_WORDS = 'That press did nothing: the button had just changed.'

/**
 * What the composer says where no agent's conversation is read from the session, in every state of
 * the session: the phone cannot tell whether an agent runs there, and the way on is the terminal, by
 * the tab that is always there.
 */
const NO_BINDING_REASON = 'Messages from the phone do not reach this session. Use the Terminal tab.'

/** What the conversation says in the same case, where it has nothing to show. */
const NO_BINDING_PANE_WORDS = 'No conversation to show for this session. Use the Terminal tab.'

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

/** What a screen reader is told of a list of commands that opens or changes length. */
function slashCountWords(count: number): string {
  return count === 1 ? '1 command' : `${String(count)} commands`
}

/** Whether a submission belongs to one session. */
function isForSession(id: string, sessionId: string): boolean {
  return id.startsWith(`local:${sessionId}:`)
}

/** How long the mark of a session that this phone started stays, from the screen's first drawing. */
const START_MARK_LIFE_MS = 10_000

/** The session screen. */
export function MobileSession({
  sessionId,
  grantId = null,
  surface,
  lifecycle,
  connected,
  initialPane,
  startedHere = false,
  onStartSpent,
  onOpenKept,
  onBack
}: {
  readonly sessionId: string
  /** The share the screen runs under, or null for the pairing. */
  readonly grantId?: string | null
  readonly surface: Surface
  readonly lifecycle: Lifecycle
  /**
   * The pane the screen opens on where the route into it names one. Where it names none, the
   * conversation opens if the session's agent is bound when the screen is first drawn, and the
   * terminal opens if it is not.
   */
  readonly initialPane?: Pane
  /**
   * Whether this opening is the one that follows this phone's own applied start. The screen then
   * takes control once, as a press of the switch does. It is read at the first drawing only.
   */
  readonly startedHere?: boolean
  /**
   * Told once, when the screen has spent that mark: at its first try to take control, at a move to
   * another pane, when its view ends or the screen leaves before the view was ready, or ten seconds
   * after the first drawing. The route that holds the mark takes it out, so that a place restored
   * later opens without it.
   */
  readonly onStartSpent?: () => void
  /** Opens the list of kept drafts, where the shell has one. */
  readonly onOpenKept?: () => void
  /** Goes back to the list of sessions. */
  readonly onBack: () => void
  /** Whether the host is in contact, or null before the shell's first answer. */
  readonly connected: boolean | null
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
  // The pane is chosen once, at the first drawing, and only the person changes it after that: a route
  // that names a pane keeps it; otherwise the conversation opens where the agent's conversation is
  // already read, and the terminal, which works for every session, where it is not or not yet.
  const [pane, setPane] = useState<Pane>(
    () => initialPane ?? (session.agent.binding === null ? 'terminal' : 'semantic')
  )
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
  const { unread } = useSessionAgent(sessionId, { gate })
  // The pictures the host lists for this session, read only while the person has the list open.
  const images = useSessionImages({ sessionId, token: token ?? null, running: standingOpen && !over })
  const read = session.loaded || unread !== null ? { refusal: unread } : null
  const nodes = useMemo(
    () => session.conversation.nodes.slice(-80).map(readNode),
    [session.conversation.nodes]
  )
  const [zoom, setZoom] = useState(ZOOM_DEFAULT_INDEX)
  const [latch, setLatch] = useState<Latch>(NO_LATCH)
  // The opening a send is in flight under (the empty one is no opening): a new opening starts with
  // Send free, and what the earlier one left unsettled still holds it.
  const [busyUnder, setBusyUnder] = useState<string | null>(null)
  const busy = busyUnder === (token ?? '')
  // Whether an interrupt is on its way: a second press while it is names the turn it is ending.
  const interrupting = useRef(false)
  // Whether the tray over the terminal's foot is open: the rest of the keys and what the view says.
  const [trayOpen, setTrayOpen] = useState(false)
  // Whether the commands the agent advertises are listed under the field: while the person types a
  // draft that starts with a slash, until they choose one.
  const [slashOpen, setSlashOpen] = useState(false)
  const trayId = useId()
  // A press on the host's statement asks for the tray at the sentence: the statement's line cuts the sentence and the
  // tray holds all of it, so the tray opens scrolled to it (no motion). The control that opens the tray from the keys
  // opens it at its top.
  const sentenceAsked = useRef(false)
  const sentenceRef = useRef<HTMLSpanElement | null>(null)
  const showSentence = useCallback(() => {
    const words = sentenceRef.current
    const tray = document.getElementById(trayId)
    if (words === null || tray === null) return
    const padding = Number.parseFloat(getComputedStyle(tray).paddingTop) || 0
    tray.scrollTop += words.getBoundingClientRect().top - (tray.getBoundingClientRect().top + tray.clientTop + padding)
  }, [trayId])
  // After the dock has set the tray's greatest height, which its own layout effect does first in the same commit.
  useLayoutEffect(() => {
    if (!trayOpen) {
      sentenceAsked.current = false
      return
    }
    if (!sentenceAsked.current) return
    sentenceAsked.current = false
    showSentence()
  }, [trayOpen, showSentence])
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
  // Whether the window is too low, with no keyboard over it, for the whole composer under the conversation.
  const [lowRoom, setLowRoom] = useState(false)
  // The field, and the number of lines of the draft that it does not show while it is short.
  const fieldRef = useRef<HTMLTextAreaElement | null>(null)
  // Set by the field's change handler and cleared by the send control at the next drawing, which is the one
  // that shows the letter's change: Send taking Stop's place for it is the person's own act, and no press
  // waits for it (a draft that arrives from elsewhere does).
  const typedHere = useRef(false)
  // The press under way on Send or Stop. ONE record for the screen, outside the keyed mounts of the two
  // controls: a press that began in an earlier mount (another session shown under the finger) commits
  // nothing in the present one.
  const [sendPress] = useState(createPressRecord)
  // How many presses on Send or Stop were dropped since the line of a dropped press was last empty (none when it
  // is). The control clears it at the next commit, at a change of its slot and at a key's start. Each drop is a
  // new count, and the words are drawn again under it, so a screen reader says each one.
  const [dropped, setDropped] = useState(0)
  const onDropped = useCallback((role: Role | null) => {
    setDropped((count) => (role === null ? 0 : count + 1))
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
    if (dropped === 0) return undefined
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
  // gone: the line of the newest send's state, or the composer's line while nothing has been sent. Never
  // the field, whose focus raises the keyboard.
  const stateRef = useRef<HTMLParagraphElement | null>(null)
  const lineRef = useRef<HTMLDivElement | null>(null)
  const focusAfterSheet = useCallback(() => stateRef.current ?? lineRef.current, [])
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
  const { instance: liveInstance, binding: liveBinding, capabilities, commands } = session.agent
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
  // The commands the draft asks for while it starts with a slash.
  const offeredCommands = useMemo(() => slashCommandsFor(commands, draft.text), [commands, draft.text])
  // Whether the list of them is shown: the person is choosing a command, not an action.
  const listing = slashOpen && offeredCommands.length > 0
  const slashListId = `slash-commands-${sessionId}`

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
          say(`${handle.original_file_name} is uploaded and kept with this draft.`)
          void paths.attach(sessionId, naming, handle)
        })
        .catch((failure: unknown) => {
          settle({ upload: 'failed' })
          if (removedFiles.current.has(localId)) return
          say(`${picked.name} was not uploaded: ${failureMessage(failure)}`, 'danger')
        })
    },
    [changeFiles, nameSession, paths, port, say, sessionId, surface]
  )

  // Over a host this phone is paired with the application owns each upload, and the composer shows
  // where it stands and what the person can do about it.
  const pairedFiles = usePairedFiles({
    active: paired && connected === true,
    sessionId,
    draft,
    nameSession,
    changeFiles,
    removed: removedFiles,
    surface
  })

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
  const heldForFiles = holdsDraft && !filesShown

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

  // The terminal's grid: as many cells as its surface shows at the current zoom, a column measured
  // from a probe of the grid's own font and a row as tall as the grid's own lines.
  const terminalSurface = useRef<HTMLDivElement | null>(null)
  const cellProbe = useRef<HTMLSpanElement | null>(null)
  const measure = useCallback((): TerminalGrid => {
    const surfaceElement = terminalSurface.current
    const grid = cellProbe.current?.parentElement
    const cell = cellOf(cellProbe.current)
    if (!surfaceElement || !grid || cell === null) return FALLBACK_GRID
    const style = getComputedStyle(grid)
    const across =
      surfaceElement.clientWidth - parseFloat(style.paddingLeft) - parseFloat(style.paddingRight)
    const down =
      surfaceElement.clientHeight - parseFloat(style.paddingTop) - parseFloat(style.paddingBottom)
    const columns = Math.floor(across / cell.width)
    const rows = Math.floor(down / cell.height)
    return Number.isFinite(columns) && Number.isFinite(rows) && columns > 0 && rows > 0
      ? { columns, rows }
      : FALLBACK_GRID
  }, [])
  // The height the terminal's grid has now and what one row takes, both in pixels, for the row of agent
  // starts to weigh its place. The height is the surface's box as laid out, to the layout's own fraction
  // of a pixel (`clientHeight` is rounded), inside its border and the grid's padding.
  const terminalRoom = useCallback((): { height: number; rowHeight: number } | null => {
    const surfaceElement = terminalSurface.current
    const grid = cellProbe.current?.parentElement
    const cell = cellOf(cellProbe.current)
    if (!surfaceElement || !grid || cell === null) return null
    const frame = getComputedStyle(surfaceElement)
    const style = getComputedStyle(grid)
    const height =
      surfaceElement.getBoundingClientRect().height -
      parseFloat(frame.borderTopWidth) -
      parseFloat(frame.borderBottomWidth) -
      parseFloat(style.paddingTop) -
      parseFloat(style.paddingBottom)
    return Number.isFinite(height) ? { height, rowHeight: cell.height } : null
  }, [])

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
    shift,
    room,
    moving,
    movingSlow,
    roomNow,
    pan,
    control,
    takeControl,
    lookAround,
    toProgram,
    controlTake,
    refuse,
    unsent,
    launch,
    inputs,
    stamp,
    note
  } = useTerminalView(
    port,
    sessionId,
    measure,
    terminalShown,
    token,
    canControl,
    useKeptPlace(sessionId)
  )
  const mode = modeOf(control)
  const controlling = control?.state === 'controlling'
  const cannotControl = rights !== null && !canControl && !over
  // A lease the person holds is given back when the opening no longer lets them type: the keys, the
  // program's keyboard and the wheel all stop with it, and the view says so.
  useEffect(() => {
    if (controlling && rights !== null && !rights.includes('terminal.input')) lookAround()
  }, [controlling, rights, lookAround])
  // A session that this phone has just started, with no window of the computer's own, takes control
  // once, with the call that a press of the switch makes: when the terminal view is ready and this
  // phone may type. The first try spends the mark, whatever comes of it. So does the person's move to
  // another pane, the end of the first view or the screen's leaving before the view was ready, and
  // so do ten seconds after the first drawing: a timer tells the shell, and the take itself tests
  // the deadline against the clock, which goes on while the application is held and a timer may not.
  // The route is told each time, so that a place restored later opens without the mark. Nothing asks
  // again after a refusal, after the view attaches again or after control is given back. This take
  // does not check who holds the input, so it ends the control of any holder at that moment (another
  // device, a terminal attached by hand at the computer, the desktop application), from the time the
  // host makes the session to the time the take is served.
  const startMark = useRef(startedHere)
  const [markDeadlineMs] = useState(() => Date.now() + START_MARK_LIFE_MS)
  const spendMark = useCallback(() => {
    if (!startMark.current) return
    startMark.current = false
    onStartSpent?.()
  }, [onStartSpent])
  const viewReady = control !== null
  const viewEnded = terminal?.state === 'ended'
  useEffect(() => {
    if (!startMark.current) return
    if (pane !== 'terminal' || viewEnded) {
      spendMark()
      return
    }
    if (!viewReady || !canControl) return
    spendMark()
    // A mark past its deadline is spent with no take, however late its timer runs.
    if (Date.now() >= markDeadlineMs) return
    takeControl()
  }, [pane, viewEnded, viewReady, canControl, takeControl, spendMark, markDeadlineMs])
  const screenOpen = useRef(false)
  useEffect(() => {
    screenOpen.current = true
    const timer = startMark.current ? window.setTimeout(spendMark, START_MARK_LIFE_MS) : null
    return () => {
      screenOpen.current = false
      if (timer !== null) window.clearTimeout(timer)
      // A development rehearsal of this cleanup runs the effect again at once, and the screen stays;
      // a screen that has gone is told as soon as the commit is over.
      queueMicrotask(() => {
        if (!screenOpen.current) spendMark()
      })
    }
  }, [spendMark])
  // While the view controls the program, the field's place holds the program's keyboard.
  const typingToProgram = pane === 'terminal' && controlling && canControl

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
  const { attach, composing } = useProgramKeyboard({
    controlTake,
    toProgram,
    refuse,
    apple: surface === 'ios',
    latched
  })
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

  // The grid goes to the host whenever the terminal's surface comes to be drawn, by whatever cause (a
  // tap on the tab, a first drawing on the terminal, an opening that answers or is replaced), when
  // the zoom changes, and as the surface is resized: by the screen, the keyboard, or the composer
  // beneath it. The watch on the surface goes when the surface does.
  useEffect(() => {
    if (!terminalShown) return
    resize(measure())
    const element = terminalSurface.current
    if (!element || typeof ResizeObserver === 'undefined') return
    const observer = new ResizeObserver(() => {
      resize(measure())
    })
    observer.observe(element)
    return () => {
      observer.disconnect()
    }
  }, [terminalShown, zoom, resize, measure])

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
      setKeyboardUp(covered > under)
      // The window is low when the session holds fewer lines of the field's text than the style file's
      // room says: the composer then has its short form, as it has while a keyboard is up.
      const room = parseFloat(getComputedStyle(element).getPropertyValue('--composer-low-room'))
      const field = element.querySelector<HTMLElement>('.m-composer textarea:not([data-program-keyboard])')
      const line = field === null ? 0 : parseFloat(getComputedStyle(field).lineHeight)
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
      if (covered !== liftedFor) {
        liftedFor = covered
        element.style.removeProperty('--lift-more')
        if (covered === 0) {
          // The session is still laid out for the keyboard for one more render (the dock lies against
          // the terminal), and a position that room cannot hold is cut: what was cut is put back once
          // the session is whole again, below.
          pending = { area: moved.area, top: moved.top }
          putBack(moved)
        } else {
          pending = { area: null, top: 0 }
        }
      }
      if (covered === 0 && pending.area !== null && !element.hasAttribute('data-keyboard')) {
        pending.area.scrollTop = pending.top
        pending = { area: null, top: 0 }
      }
      // Only a field rests on the keyboard's edge. A press on a button takes the focus too, and a scroll
      // of the page then would carry the button from under the finger before it lifts.
      const typing = document.activeElement
      const scroller = element.closest<HTMLElement>('.m-main')
      if (
        covered > 0 &&
        shell !== null &&
        scroller !== null &&
        typing instanceof HTMLElement &&
        typing.matches('textarea, input') &&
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
      // A keyboard takes some time to come up, and the platform pans the page and shrinks its
      // viewport in steps while it does: whatever was worked out in the middle of that is worked out
      // again once nothing has changed for a moment, so it is the final layout the field rests in.
      window.clearTimeout(settleTimer)
      if (again) settleTimer = window.setTimeout(() => cover(false), SETTLE_MS)
    }
    cover()
    const resized = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(() => cover())
    resized?.observe(element)
    // What the composer holds changes after the keyboard has settled: the list of commands opens above
    // the field when a slash is typed. The field's rest is worked out again for that, as it is for the
    // keyboard. The body is watched, not the composer: the lift is the composer's own padding, so
    // working the rest out never changes what is watched.
    const body = element.querySelector('.m-composer-body')
    if (body !== null) resized?.observe(body)
    // The keyboard's measure is written on the document's own style.
    const written = new MutationObserver(() => cover())
    written.observe(root, { attributes: true, attributeFilter: ['style'] })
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
  }, [])

  // Restoring the position happens after the view has drawn, which is the only moment the element
  // is tall enough to be scrolled to where it was.
  useEffect(() => {
    const element = paneRef.current
    if (!element) return
    element.scrollTop = positions.current[pane]
  }, [pane])

  const remember = () => {
    const element = paneRef.current
    if (element) positions.current[pane] = element.scrollTop
  }

  const send = useCallback(
    (action: ComposerAction, text: string, anyway = false, quoting: Supersession | null = null) => {
      // A prompt, sent or queued, names the draft the device keeps when that draft holds files, so it
      // waits until the draft's files are shown: it would carry files the person has not seen. A
      // text-only prompt carries none and does not wait. A steer and an interrupt carry no files.
      const prompts = action === 'submit' || action === 'queue'
      const pairedDraft =
        prompts &&
        paired &&
        [...uploads.snapshot().values()].some((row) => row.sessionId === sessionId && row.phase.kind === 'bound')
      if (pairedDraft && !uploads.ready(sessionId)) return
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
          : draft.target
      // The session is in the identity, so one session's outcome is never shown under another.
      const submission: Submission = {
        ...queued(
          localId(sessionId),
          action === 'interrupt' ? INTERRUPT_LABEL : text.slice(0, 60),
          receiptReads.stamp(),
          action === 'interrupt' ? '' : text
        ),
        sentTo: { applicationInstanceId: instance, agentBindingRevision: revision },
        opening,
        grantId: openings.get(sessionId)?.grantId ?? null
      }
      // The revision the person submitted. Anything typed after it is a newer draft, and a late
      // answer about the older one must not take it away.
      const submittedRevision = draft.revision
      // A prompt is taken off the composer once the host has it; a steer leaves what was written
      // where it is, and an interrupt has nothing written. The stored draft of a prompt is brought up
      // to what is being sent and held as it is until the prompt ends, so a refusal or an outcome
      // nobody knows leaves it kept.
      const sending = prompts ? book.beginSend(sessionId) : null
      const ended = { done: false }
      // The draft the text is kept in is named again whenever it changes, however the prompt ends and
      // after it has: it is what a restart finds the text by.
      const named = (storedDraftId: string | null) => {
        if (storedDraftId === null) return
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
      const quote = anyway && action === 'submit' ? quoting : null
      const turn = liveBinding?.turn_id ?? ''
      const wentWith = new Set(draft.attachments.map((file) => file.localId))
      // The account the person pressed Send under: both commands of the submission carry its mark,
      // whatever the account is by the time each is made.
      const marked = portUnderMark(port, account.current)
      // Whether the request has left: it does with the composer's own call below, and not before
      // (the claim, the binding and the draft's text come first, and a failure of those left nothing).
      let sent = false
      ask(async () => {
        // A prompt is sent only once the stored draft is this window's to send: another window
        // that holds the same draft claims it first, and the other one sends nothing.
        const storedDraftId = sending === null ? null : await sending.claimed
        // What this submission is kept with across a restart names the draft its text is in.
        if (storedDraftId !== null) {
          lifecycle.setSubmissions((current) =>
            current.map((each) => (each.localId === submission.localId ? { ...each, storedDraftId } : each))
          )
        }
        if (instance === null || revision === null) {
          // eslint-disable-next-line @typescript-eslint/only-throw-error -- refused as a command's failure is: data
          throw { code: 'UNSUPPORTED_CAPABILITY', message: NO_BINDING_REASON }
        }
        const target = { subject: subjectOf(sessionId, instance), binding_revision: revision }
        if (action === 'interrupt') {
          sent = true
          return await marked.composerInterrupt({ target, turn_id: turn }, opening)
        }
        if (action === 'steer') {
          sent = true
          return await marked.composerSteer({ target, turn_id: turn, text }, opening)
        }
        // Files bound to the draft the device keeps on a paired host are sent with the prompt that
        // names the draft, which carries no text of its own: the text is set on the draft first.
        const body = pairedDraft
          ? { draft_id: (await marked.draftSetText(await nameSession(), sessionId, text)).draftId, text: null }
          : { draft_id: null, text }
        sent = true
        if (action === 'queue') return await marked.composerQueue({ target, ...body }, opening)
        return await marked.composerSubmit({ target, ...body }, opening, quote ?? undefined)
      })
        .then((answer) => {
          const state = answeredState(answer)
          lifecycle.setSubmissions((current) =>
            current.map((each) =>
              // A receipt says what became of it; the host's own result says it was performed; an
              // answer with neither is an outcome nobody knows, and says so.
              each.localId === submission.localId ? answered(each, answer) : each
            )
          )
          if (wasRefused(state)) {
            // The submission did not happen. The text stays exactly where it was. The toast is the
            // current opening's to show: an answer to a replaced one settles its record only.
            // An interrupt carries nothing the person wrote, so its refusal names the interrupt.
            if (stillHere()) {
              say(
                action === 'interrupt'
                  ? 'The host refused the interrupt.'
                  : 'The host refused it. What you wrote is still here.',
                'danger'
              )
            }
            end('refused')
            return
          }
          // An answer that holds only the action says what a failure of which nothing is known says.
          if (state === 'unknown' && stillHere()) say(UNKNOWN_OUTCOME_WORDS, 'danger')
          if (sending === null) return
          // The files that went with the prompt are the session's now, and no longer this composer's,
          // once the host performed it: the application ends its draft only then, so a prompt it
          // has only accepted, or whose outcome nobody knows, leaves the files bound to the draft.
          const performed = pairedDraft && state === 'applied'
          if (performed) void uploads.completeSent(sessionId, wentWith)
          // The composer is cleared only when it still holds what was submitted. A person who
          // typed the next thing while this one was in flight keeps what they typed, whichever
          // opening they typed it under.
          book.setDrafts((drafts) =>
            drafts.map((each) =>
              each.draftId === draft.draftId && each.revision === submittedRevision
                ? {
                    ...edit(each, '', Date.now()),
                    // The files that went with the prompt are the session's now.
                    attachments: performed
                      ? each.attachments.filter((file) => !wentWith.has(file.localId))
                      : each.attachments
                  }
                : each
            )
          )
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
          if (anyway && failureCode(failure) === 'DRAFT_CONFLICT') receiptReads.askAgain(sessionId)
          // What is known of the request decides, and the code is kept as it came: a request of which
          // nothing is known is the one state that must never be rounded up to a refusal.
          const known = outcomeOf(failure, sent)
          const reason = {
            code: failureCode(failure) ?? 'REQUEST_FAILED',
            message: failureMessage(failure),
            retry: failureRetry(failure)
          }
          lifecycle.setSubmissions((current) =>
            current.map((each) => (each.localId === submission.localId ? failed(each, known, reason) : each))
          )
          if (stillHere()) say(known === 'unknown' ? UNKNOWN_OUTCOME_WORDS : failureMessage(failure), 'danger')
          end(known === 'unknown' ? 'unknown' : 'refused')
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
      paired,
      uploads,
      nameSession,
      liveInstance,
      liveBinding,
      guardCommitted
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

  const mine = lifecycle.state.submissions.filter((submission) =>
    isForSession(submission.localId, sessionId)
  )
  // An action the host never confirmed is asked about, so it ends even though nothing here hears
  // the host's events.
  const submissionsNow = useRef(mine)
  useEffect(() => {
    submissionsNow.current = mine
  })
  const settleFromRecord = useCallback(
    (localId: string, receipt: Parameters<typeof applyReceipt>[1]) => {
      const before = submissionsNow.current.find((each) => each.localId === localId)
      if (before === undefined) return
      const after = applyReceipt(before, receipt)
      if (after === before) return
      lifecycle.setSubmissions((current) =>
        current.map((each) => (each.localId === localId ? applyReceipt(each, receipt) : each))
      )
      // A run that started after the prompt was sent holds nothing of it but its text.
      book.sendSettled(localId, after.state, {
        sessionId,
        text: before.text,
        storedDraftId: before.storedDraftId,
        sentTo: before.sentTo
      })
    },
    [lifecycle, book, sessionId]
  )
  useReceiptReads({ sessionId, connected, submissions: mine, onReceipt: settleFromRecord, gate })
  // "I checked; send anyway" reads the record of the earlier prompt again first, so the request
  // names the revision the host holds now. A record that has become applied or refused is shown and
  // nothing is sent: the person has not seen what it came to. A second press while the read is
  // under way is ignored.
  const reading = useRef(false)
  const sendAnyway = useCallback(() => {
    if (reading.current) return
    reading.current = true
    const text = draft.text
    // The window's draft, which the press is compared with after the read.
    const pressedOn = draftMark(book.draft(sessionId))
    // The screen's opening at the press: the read and the send are made under it, or not at all.
    const opening = openings.tokenOf(sessionId)
    void readBeforeQuoting({
      port,
      receiptReads,
      sessionId,
      opening,
      submissions: mine,
      to: draft.target
    })
      .then((outcome) => {
        if (outcome.kind === 'settled') {
          settleFromRecord(outcome.localId, outcome.receipt)
          say('The host has since said what became of the earlier prompt. Nothing was sent.', 'danger')
          return
        }
        if (!openings.isCurrent(sessionId, opening)) {
          say('This session was left or opened again while the earlier prompt was read. Nothing was sent.', 'danger')
          return
        }
        // What the person typed while the record was read is not what the press was made on: it
        // stays where it is, and the next press sends it.
        if (draftMark(book.draft(sessionId)) !== pressedOn) {
          say('The message changed while the earlier prompt was read. Nothing was sent.', 'danger')
          return
        }
        send('submit', text, true, outcome.quote)
      })
      .finally(() => {
        reading.current = false
      })
  }, [port, receiptReads, sessionId, openings, mine, draft, book, settleFromRecord, say, send])
  // The connection's words for contact lost. A session whose own link is being taken up again, with
  // the connection to the host still up, says the same, in the same title and first words, and, as
  // the connection's do, nothing before the shell has answered whether the host is in contact.
  // When the link was not made for want of room, the host's or this computer's own, the banner
  // says that cause, but only while the connection to the host is up: a host that is out of
  // contact is not full. Only the loss of the host names what to do next: for a session's own link
  // the host is in contact, and "check that the computer is on" would be false.
  const contact =
    standing?.state === 'reconnecting' && connected === true
      ? reconnectBanner(false, mine, { noRoom: standing.capacity ? standing.reason : null })
      : reconnectBanner(connected, mine, null, true)
  // A submission whose outcome nobody knows is the one case where sending again could run the
  // same thing twice. Until a receipt settles it, this session sends nothing more.
  const waiting = unresolved(mine).filter(awaitsHost)
  const emptyDraft = draft.state === 'bound' && draft.text.trim().length === 0 && draft.attachments.length === 0
  // Why the agent cannot take a message at all comes first, for every draft, an empty one included:
  // a tied agent's notice is the reason Send cannot work. The draft's own words follow it.
  // While the field is the program's keyboard the draft waits for control to end: nothing is said.
  const hints: readonly string[] = typingToProgram
    ? []
    : over
      ? ['Nothing more can be sent to this session from here.']
      : waiting.length > 0
        ? [unconfirmedWords(waiting.length)]
        : [submitOffer.offered ? null : submitOffer.reason, notSubmittableBecause(draft, carriesFiles, connected !== false)].filter(
            (each): each is string => each !== null
          )
  // Which of the hints is the draft's own words, the last one when it is there.
  const ownIndex =
    typingToProgram || over || waiting.length > 0 || notSubmittableBecause(draft, carriesFiles, connected !== false) === null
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
      className={emptyDraft && index === ownIndex ? 'visually-hidden' : index === 0 ? 'm-hint ms-reason' : 'm-hint ms-guidance'}
      id={whyIds[index]}
      key={whyIds[index]}
    >
      {words}
    </p>
  )
  const reasonFirst = hints.length === 0 ? null : hintLine(hints[0] ?? '', 0)
  const reasonRest = hints.slice(1).map((words, index) => hintLine(words, index + 1))
  // When every action that holds the session is one nobody knows the end of, a person who checked
  // can send anyway: that is a new action, and the earlier ones stay listed as they are.
  const release =
    !typingToProgram && waiting.length > 0 && waiting.every((each) => each.state === 'unknown') ? (
      <Button
        data-testid="composer-send-anyway"
        aria-describedby={describedBy}
        disabled={!submittable(draft, carriesFiles) || !submitOffer.offered || busy || heldForFiles}
        style={{ minBlockSize: target }}
        onClick={() => {
          sendAnyway()
        }}
      >
        {SEND_ANYWAY_WORDS}
      </Button>
    ) : null
  // The control that goes with a draft in conflict stands in the same line as the first reason.
  const retarget =
    draft.state === 'conflicted' && currentTarget !== null ? (
      <Button
        data-testid="composer-retarget"
        style={{ minBlockSize: target }}
        onClick={() => {
          book.retarget(sessionId, currentTarget)
        }}
      >
        Keep it for the new conversation
      </Button>
    ) : null
  const terminalWarnings = frame === null ? [] : warningsOf(frame, leftBlankOnPhone(frame))

  const field = draftsStatus === 'opening' ? (
    <p className="m-hint" role="status" id={`composer-${sessionId}`}>
      Opening your drafts…
    </p>
  ) : (
    <textarea
      ref={fieldRef}
      id={`composer-${sessionId}`}
      value={draft.text}
      // The hint is short and stands on one line; the field's name is its label's, not the hint's. The field
      // is one line high until its value takes more: its height follows the value (see `fitField`).
      placeholder={commands.length > 0 ? 'Message, or / for a command' : 'Message'}
      rows={1}
      aria-describedby={describedBy}
      // The list of commands stands before the field in the reading order, so the field names it
      // while it shows. A textbox takes no aria-expanded: the status above the list says it opened.
      aria-controls={listing ? slashListId : undefined}
      onChange={(event) => {
        typedHere.current = true
        typeInto(event.target.value)
        setSlashOpen(event.target.value.startsWith('/'))
      }}
      onKeyDown={(event) => {
        // Control-Tab and Control-Shift-Tab move on from the field as they do from the program's
        // keyboard; Tab and Shift-Tab are left to the platform.
        const escape = focusEscape(readingOf(event.nativeEvent))
        if (escape === null) return
        event.preventDefault()
        moveFocus(event.currentTarget, escape)
      }}
    />
  )
  // The program's keyboard, in the field's place and size. It holds only an invisible character,
  // which hides a placeholder, so it says what it is beside that character while nothing composes.
  const programField = (
    <span className="m-program-keyboard">
      <textarea
        ref={attach}
        data-program-keyboard=""
        rows={1}
        aria-label="Type to the program"
        aria-describedby={keysHelpId}
        defaultValue={SENTINEL}
        autoCapitalize="off"
        autoComplete="off"
        autoCorrect="off"
        spellCheck={false}
      />
      {composing === null ? (
        <span className="m-program-keyboard-hint" aria-hidden="true">
          Type to the program
        </span>
      ) : null}
      <span id={keysHelpId} className="visually-hidden">
        Tab goes to the program; Control-Tab moves on.
      </span>
      <span className="visually-hidden" role="status">
        {unsent}
      </span>
    </span>
  )
  // Queueing a prompt behind the turn that is running is held back as sending one is. It is shown
  // only where the agent and the host allow it.
  const queueAction: SendAction | null = offers.queue.offered
    ? {
        id: queueId,
        testId: 'composer-queue',
        disabled: !submittable(draft, carriesFiles) || busy || waiting.length > 0 || heldForFiles,
        run: () => {
          send('queue', draft.text)
        }
      }
    : null
  // A steer carries the text the person wrote and no file. On a paired host the files of the draft
  // go only with the prompt that names it; on any other host a file the agent has not accepted is
  // left behind by a prompt sent from here, which is why Send is off for it. Steer stays off while
  // the draft holds either, and says why.
  const steerCarriesFiles = paired ? holdsDraft || draft.attachments.length > 0 : holdsUnsentFiles(draft)
  const steerNote =
    !typingToProgram && offers.steer.offered && steerCarriesFiles ? (
      <p className="m-hint" id={steerNoteId}>
        A steer carries text only. Remove the files on this draft to steer with it.
      </p>
    ) : null
  // Steering the turn that is running with what was written. The text stays where it was written.
  const steerAction: SendAction | null = offers.steer.offered
    ? {
        id: steerId,
        testId: 'composer-steer',
        describedBy: steerNote === null ? undefined : steerNoteId,
        disabled:
          draft.state !== 'bound' ||
          draft.text.trim().length === 0 ||
          steerCarriesFiles ||
          busy ||
          waiting.length > 0,
        run: () => {
          send('steer', draft.text)
        }
      }
    : null
  // Interrupting the running turn needs nothing written and is held back by nothing but the
  // connection: not by a prompt on its way, nor by an action nobody knows the end of, which is when
  // it is most wanted. Pressed while one is on its way it is not sent again.
  const stopAction: SendAction | null = offers.interrupt.offered
    ? {
        id: interruptId,
        testId: 'composer-interrupt',
        disabled: connected !== true,
        run: () => {
          send('interrupt', '')
        }
      }
    : null
  // The actions that are not finished, other than the newest, which the badge beside Send shows: an
  // action sent past one nobody knows the end of leaves that one listed, with its own status.
  const earlier = unresolved(mine).filter((submission) => submission !== mine.at(-1))
  // A record made under an earlier opening of the session says so, wherever it is listed.
  const underEarlier = (submission: Submission) =>
    submission.opening !== undefined && submission.opening !== token
  const earlierActions =
    earlier.length === 0 || typingToProgram ? null : (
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
  // What became of the newest action, in one small line under the field: the words of its state, and
  // the earlier opening that it was sent under, if it was.
  const lastState = mine.slice(-1).map((submission) => (
    <p
      key={submission.localId}
      ref={stateRef}
      tabIndex={-1}
      className="ms-state"
      data-testid="send-state"
      data-state={submission.state}
    >
      <span>{describeState(submission.state)}</span>
      {underEarlier(submission) ? (
        // The result of a send made before the screen opened the session again: it settles its own
        // record, and says it was sent under the earlier opening.
        <span data-testid="sent-earlier">Sent under an earlier opening of this session.</span>
      ) : null}
    </p>
  ))

  // Whether the field holds nothing to send: then Stop, where the host offers it, takes Send's place.
  const fieldEmpty = draft.text.trim().length === 0 && draft.attachments.length === 0 && pairedFiles.found.length === 0
  // Why typing is off, or what the switch is, in one line: the host's words where it gave them.
  const controlReason = cannotControl
    ? 'This session does not let you type into the terminal.'
    : control?.state === 'taking'
      ? ASKING
      : controlling
        ? 'Your keys go to the terminal.'
        : (control?.ended ?? 'Viewing only. Turn this on to type.')
  // What the view says of its mode, in full; the switch's line already says it where the words are its own.
  const modeWords = describeMode(control ?? { number: 0, state: 'watching', ended: null }, frame?.wheel ?? null)
  // The thin line under the terminal shows only when something needs saying. While the host does not
  // show the view directly, what it says of the view comes first, so a person who takes control has
  // read it before typing; the place note or the first warning follows. The tray holds all of it.
  const placeWords = note !== null ? noteWords(note) : (terminalWarnings[0]?.words ?? null)
  // A send that is held, or an action whose outcome nobody knows, is in the conversation: the thin
  // line says so and a tap on it goes there. Where both stand, the one that is not known shows.
  const showConversation = () => {
    remember()
    setPane('semantic')
    paneRef.current?.focus({ preventScroll: true })
  }
  const unconfirmed = waiting.some((each) => each.state === 'unknown')
  const notSent = waiting.some((each) => each.state === 'queued')
  const thinLine = (
    <>
      {presented === null || presented.state === 'direct' ? null : (
        // The line is one line and cuts a long sentence; the control that it is opens the tray, which holds all of it.
        <button
          type="button"
          className="ms-thin-line ms-thin-statement ms-thin-opener"
          data-testid="terminal-presentation"
          data-presentation={presented.state}
          aria-label={`${presented.sentence} Show all of it.`}
          aria-expanded={trayOpen}
          aria-controls={trayOpen ? trayId : undefined}
          onClick={() => {
            if (trayOpen) {
              showSentence()
            } else {
              sentenceAsked.current = true
              setTrayOpen(true)
            }
          }}
        >
          <span className="ms-thin-opener-words">{presented.sentence}</span>
        </button>
      )}
      {unconfirmed || notSent ? (
        <button
          type="button"
          className="ms-thin-line ms-thin-link"
          data-testid="terminal-waiting"
          data-outcome={unconfirmed ? 'unknown' : 'held'}
          onClick={showConversation}
        >
          {unconfirmed
            ? 'Your computer did not confirm your message. Show the conversation.'
            : 'Your message is not sent yet. Show the conversation.'}
        </button>
      ) : null}
      {placeWords === null ? null : <span className="ms-thin-line">{placeWords}</span>}
    </>
  )

  // The field grows with its text, to the style file's most lines while a keyboard is up (one line
  // where the room is low) and as far as its style allows otherwise; it scrolls to the line of its
  // caret after each change of its form or its height. While it shows fewer lines than the draft
  // holds, a mark says how many.
  useLayoutEffect(() => {
    const area = fieldRef.current
    const session = sessionRef.current
    if (area === null || session === null) return
    const fitNow = () => {
      const most = Math.max(1, parseFloat(getComputedStyle(session).getPropertyValue('--composer-lines')) || 1)
      const found = fitField(area, keyboardUp ? (lowRoom ? 1 : most) : null)
      const hidden = keyboardUp && found !== null && !found.whole ? found.lines : null
      setFit((was) => (was?.lines === hidden ? was : hidden === null ? null : { lines: hidden }))
    }
    fitNow()
    refit.current = fitNow
    const watch = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(fitNow)
    watch?.observe(area.parentElement ?? area)
    return () => {
      refit.current = null
      watch?.disconnect()
    }
  }, [keyboardUp, lowRoom, draft.text, draftsStatus])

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
      data-pane={pane}
      data-keyboard={keyboardUp ? '' : undefined}
      // The composer's one short form: the field with its controls beside it, while a keyboard is up or the window is low.
      data-composer={keyboardUp || lowRoom ? 'line' : undefined}
    >
      <div>
        <BannerStack lead={contact ? <Banner tone={contact.tone} title={contact.title} detail={contact.detail} /> : null}>
        <StandingBanner
          record={opened}
          screen={sessionRef}
          target={target}
          settled={`${terminal?.state ?? ''}|${control?.state ?? ''}|${String(canControl)}`}
          onBack={onBack}
          onRetry={() => {
            // The banner goes with the retry, and the focus that was on it goes to the pane: a keyboard
            // is not left on a button that is no longer there.
            retry()
            paneRef.current?.focus({ preventScroll: true })
          }}
        />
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
        <div className="ms-pane-bar">
          <Segmented
            label="Session view"
            value={pane}
            onChange={(next) => {
              remember()
              setPane(next)
            }}
            options={[
              { value: 'semantic', label: 'Conversation' },
              { value: 'terminal', label: 'Terminal' },
              { value: 'output', label: 'Output' }
            ]}
          />
          <CloseSession
            sessionId={sessionId}
            holdsClose={rights?.includes('session.close') === true}
            target={target}
            onClosed={onBack}
          />
        </div>
      </div>

      <div className="m-pane" ref={paneRef} tabIndex={-1} onScroll={remember}>
        {pane === 'semantic' ? (
          <div className="m-stream" data-testid="mobile-conversation">
            {standingOpen && !over ? <SessionImagesPanel images={images} target={target} /> : null}
            {approvalNotice === null ? null : (
              <ApprovalOffer
                notice={approvalNotice}
                onOpenTerminal={() => {
                  remember()
                  setPane('terminal')
                }}
              />
            )}
            {historyNotes.length > 0 ? (
              <ul className="m-notes" data-testid="history-notes">
                {historyNotes.map((note) => (
                  <li key={note}>{note}</li>
                ))}
              </ul>
            ) : null}
            {read !== null && read.refusal !== null ? (
              <Banner
                tone="warning"
                title="This conversation could not be read"
                detail={read.refusal}
              />
            ) : null}
            {nodes.length === 0 ? (
              read !== null && read.refusal !== null ? null : (
                // Before the first answer the conversation is being read, which is not the same as
                // empty: the view says which it knows.
                <p className="m-empty">
                  {read
                    ? liveBinding === null
                      ? NO_BINDING_PANE_WORDS
                      : 'Nothing in this conversation yet.'
                    : over
                      ? 'None of this conversation was read.'
                      : 'Reading the conversation…'}
                </p>
              )
            ) : (
              nodes.map((node) => (
                <div key={node.id} className="m-node" data-kind={node.kind}>
                  <p className="m-node-role">{node.role}</p>
                  {node.markdown ? (
                    // The same allowlisted renderer the desktop window uses: an element tree from
                    // a parser's tokens, never a string of markup.
                    <div>
                      {renderMarkdown(node.text, {
                        openLink: (url) => {
                          ask(() => port.openExternal(url)).catch((failure: unknown) => {
                            say(failureMessage(failure), 'danger')
                          })
                        },
                        importImage: () => undefined,
                        importedImages: NO_IMAGES
                      })}
                    </div>
                  ) : (
                    <p>{node.technical === true ? <TechnicalWord text={node.text} /> : node.text}</p>
                  )}
                </div>
              ))
            )}
          </div>
        ) : pane === 'output' ? (
          // What the session wrote, as the host keeps it: read as the desktop reads it, under this
          // screen's opening so the output is the grant's, and kept where the reader left it when
          // the view changes.
          <RetainedOutput key={sessionId} sessionId={sessionId} gate={gate} />
        ) : liveScreen === false ? (
          <p className="m-empty" data-testid="no-live-screen">
            This share does not include the live screen. Use the Output tab.
          </p>
        ) : !showsLiveScreen ? (
          // No view is attached until the host says the session is open, and none is once it is not.
          <p className="m-empty" data-testid="terminal-unavailable">
            {over ? 'The terminal is not shown: this session is no longer open here.' : 'Reaching the session…'}
          </p>
        ) : (
          <>
            {terminal?.state === 'ended' ? (
              <Banner
                tone="warning"
                title="This terminal has ended"
                detail={terminal.reason}
                action={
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
                }
              />
            ) : null}
            <RawTerminal
              screen={frame}
              busy={terminal === null || terminalWaiting || moving}
              ended={terminal?.state === 'ended'}
              openingKey={openingKey}
              shift={shift}
              roomNow={roomNow}
              onPan={pan}
              surfaceRef={terminalSurface}
              probeRef={cellProbe}
              mode={mode}
              zoom={zoom}
              onZoom={(steps) => {
                setZoom((index) => zoomBy(index, steps))
              }}
              controlling={controlling}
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
                  // A refusal here is control that has just ended, which the view's state says.
                })
              }}
            />
          </>
        )}
      </div>

      <div className="m-composer ms-composer">
        {/* One child, so a composer taller than the room it has scrolls with its bottom in view. */}
        <div className="m-composer-body">
          <LaunchChips
            launch={launch}
            inputs={inputs}
            stamp={stamp}
            controlState={control?.state ?? null}
            holdsRight={canControl}
            typing={typingToProgram}
            connected={connected === true}
            target={target}
            keyboardUp={keyboardUp}
            terminalRoom={terminalRoom}
          />
          {pane === 'terminal' && liveScreen !== false && showsLiveScreen ? (
            <TerminalDock
              surface={surface}
              latch={latch}
              keysOff={!controlling || !canControl}
              onKey={(key, locks) => {
                tapKey({
                  key,
                  locks,
                  held: controlling && canControl,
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
                reasonTestId: cannotControl ? 'no-terminal-input' : null,
                onTake: takeControl,
                onRelease: lookAround
              }}
              stop={
                offers.interrupt.offered ? (
                  <button
                    type="button"
                    id={interruptId}
                    className="btn ms-stop"
                    title="Interrupt the current turn"
                    data-testid="composer-interrupt"
                    disabled={connected !== true}
                    style={{ minBlockSize: target, minInlineSize: target }}
                    onClick={() => {
                      send('interrupt', '')
                    }}
                  >
                    Stop
                  </button>
                ) : null
              }
              thin={thinLine}
              onConversation={showConversation}
              trayId={trayId}
              trayOpen={trayOpen}
              onTray={setTrayOpen}
              tray={
                <div className="ms-tray-body">
                  <div className="ms-tray-line">
                    <span>{`Zoom ${Math.round((ZOOM_STEPS[zoom] ?? 1) * 100)}%`}</span>
                    {mode === 'view' ? (
                      // With larger text the four wrap onto a second line rather than run off the screen.
                      <span className="row" role="group" aria-label="Move the window" style={{ flexWrap: 'wrap' }}>
                        {PAGE_MOVES.map((move) => (
                          <Button
                            key={move.name}
                            aria-label={`Move the window ${move.name}`}
                            disabled={room === null || room[move.limit] === 0}
                            onClick={() => {
                              if (frame === null) return
                              pan({
                                across: move.across * frame.window.columns,
                                down: move.down * frame.window.rows
                              })
                            }}
                          >
                            {move.label}
                          </Button>
                        ))}
                      </span>
                    ) : null}
                  </div>
                  {/* What the view says, all of it. A screen reader reads it as it reads the thin line. */}
                  <div className="ms-tray-status">
                    {note === null ? null : (
                      <p>
                        <Badge tone="warning" data-testid="terminal-place-note" data-kind={note}>
                          {noteWords(note)}
                        </Badge>
                      </p>
                    )}
                    {terminalWarnings.length > 0 || terminalPosition !== null ? (
                      <p>
                        {terminalWarnings.map((warning) => (
                          <Badge key={warning.id} tone="warning" data-testid={warning.id}>
                            {warning.words}
                          </Badge>
                        ))}
                        {terminalPosition === null ? null : (
                          <span data-testid="terminal-position">{terminalPosition}</span>
                        )}
                      </p>
                    ) : null}
                    <p>
                      {modeWords === controlReason ? null : <span role="status">{modeWords}</span>}{' '}
                      {terminal === null ? (
                        <span data-testid="terminal-presentation" data-presentation="attaching">
                          {ATTACHING}
                        </span>
                      ) : presented === null ? null : (
                        // Every presentation is said here whole and wrapped; the thin line, which stands in the page
                        // whether this tray is open or shut, says any other than a direct one on one line that may cut.
                        <span
                          ref={sentenceRef}
                          data-testid={presented.state === 'direct' ? 'terminal-presentation' : 'terminal-presentation-whole'}
                          data-presentation={presented.state}
                        >
                          {presented.sentence}
                        </span>
                      )}
                    </p>
                  </div>
                </div>
              }
            />
          ) : null}

          {draft.attachments.length > 0 || pairedFiles.found.length > 0 ? (
            <div className="m-attachments" data-testid="draft-attachments">
              {draft.attachments.map((attachment) => {
                const row = paired ? (pairedFiles.rows.get(attachment.localId) ?? waitingRow(attachment, filesShown)) : null
                if (row !== null) {
                  return (
                    <UploadRowView
                      key={attachment.localId}
                      row={row}
                      attachment={attachment}
                      actions={actionsFor(pairedFiles, row)}
                      target={target}
                      others={boundOthers(pairedFiles.rows, sessionId, attachment.localId)}
                    />
                  )
                }
                return (
                  <span
                    key={attachment.localId}
                    className="m-attachment"
                    data-upload={attachment.upload}
                  >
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
                        changeFiles((files) =>
                          files.filter((each) => each.localId !== attachment.localId)
                        )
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
                  actions={actionsFor(pairedFiles, row)}
                  target={target}
                  others={0}
                />
              ))}
            </div>
          ) : null}
          {/* A paired host gives no path for a file: its files are on the draft as cards above. */}
          {paired ? null : (
            <AttachmentPaths
              sessionId={sessionId}
              subject={nameSession}
              attachments={draft.attachments}
              target={target}
            />
          )}

          {pane !== 'semantic' ? null : (
            <label className="visually-hidden" htmlFor={`composer-${sessionId}`}>
              Message this session
            </label>
          )}
          {typingToProgram && unsent !== null ? (
            // Why an input did not reach the program stands above the program's keyboard, where it
            // stays in view with a software keyboard up, until an input reaches it. The field's own
            // status says it to a screen reader.
            <p className="m-hint m-unsent" aria-hidden="true">
              {unsent}
            </p>
          ) : null}
          {/*
           * The conversation's composer is one line: the attach control, the field and Send. While the
           * view controls the program, the program's keyboard stands in its own line under the terminal,
           * and the draft waits for control to end.
           */}
          {/* Above the field, where a keyboard under it and a composer that scrolls from its top do not
              take it out of view. */}
          {typingToProgram || commands.length === 0 ? null : (
            // A polite status that is there before it has anything to say, so that a reader hears how
            // many commands the list holds when it opens or changes length, and nothing when it closes.
            <p className="visually-hidden" role="status" data-testid="slash-count">
              {listing ? slashCountWords(offeredCommands.length) : ''}
            </p>
          )}
          {typingToProgram || !listing ? null : (
            <ul className="m-slash-commands" id={slashListId} data-testid="slash-commands">
              {offeredCommands.map((command) => (
                <li key={command.name}>
                  <Button
                    style={{ minBlockSize: target }}
                    onClick={() => {
                      typeInto(`/${command.name} `)
                      setSlashOpen(false)
                      // The person goes on typing what the command takes, so the field keeps the focus.
                      document.getElementById(`composer-${sessionId}`)?.focus()
                    }}
                  >
                    <code>
                      <TechnicalWord text={`/${command.name}`} />
                    </code>
                    <span className="m-slash-summary">{command.summary}</span>
                  </Button>
                </li>
              ))}
            </ul>
          )}
          {typingToProgram ? <div className="m-composer-line ms-program">{programField}</div> : null}

          {pane === 'semantic' ? (
            <>
              {reasonFirst === null && release === null && retarget === null ? null : (
                <div className="ms-reason-line">
                  {reasonFirst}
                  {release}
                  {retarget}
                </div>
              )}
              {reasonRest}
              {earlierActions}
              {steerNote}
              {fileOffer.offered || connected !== true || over ? null : (
                <p className="small muted ms-guidance" data-testid="attach-reason">
                  {fileOffer.reason}
                </p>
              )}
              <div className="m-composer-line ms-composer-line" ref={lineRef} tabIndex={-1}>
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
                          // sheet, never to the page's body.
                          guard.pressed()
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
                          {' lines'}
                        </span>
                      </button>
                      <span className="visually-hidden" id={markHint}>
                        Closes the keyboard.
                      </span>
                    </>
                  )}
                </div>
                <div className="ms-composer-actions">
                <AttachControl
                  session={sessionId}
                  disabled={!fileOffer.offered}
                  target={target}
                  leaveField={leaveField}
                  onPress={guard.pressed}
                  focusWhenGone={focusAfterSheet}
                >
                  {(close, asked) => (
                    <AttachmentPicker
                      surface={surface}
                      camera={camera}
                      disabled={!fileOffer.offered}
                      onPicked={(files) => {
                        close()
                        // A file belongs to the session that asked for it, and goes to no other session's draft,
                        // however long the system's picker stayed open. The same session under a new opening takes
                        // it as it takes any picked file, whether attaching is offered again yet or not.
                        if (asked !== sessionId) return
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
                <SendControl
                  key={`send:${sessionId}:${token ?? ''}`}
                  sendId={sendId}
                  describedBy={describedBy}
                  sendDisabled={
                    !submittable(draft, carriesFiles) ||
                    !submitOffer.offered ||
                    busy ||
                    waiting.length > 0 ||
                    heldForFiles
                  }
                  onSend={() => {
                    send('submit', draft.text)
                  }}
                  fieldEmpty={fieldEmpty}
                  steer={steerAction}
                  queue={queueAction}
                  stop={stopAction}
                  target={target}
                  leaveField={leaveField}
                  onPress={guard.pressed}
                  typedRef={typedHere}
                  pressed={sendPress}
                  onDropped={onDropped}
                  focusWhenGone={focusAfterSheet}
                />
                </div>
              </div>
              {lastState}
              {/*
               * Always drawn, so a screen reader that watches it hears the words when they arrive. The words stand on
               * the composer's top edge, out of its flow and out of the reach of a finger (session.css), so that
               * they move and cover no control; each drop is a new element, which a screen reader says again.
               */}
              <p ref={droppedRef} className="ms-dropped" role="status" data-testid="press-dropped">
                {dropped === 0 ? null : <span key={dropped}>{DROPPED_WORDS}</span>}
              </p>
            </>
          ) : null}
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

/** The zoom step nearest `scale`. */
function nearestZoom(scale: number): number {
  let nearest = 0
  ZOOM_STEPS.forEach((step, index) => {
    if (Math.abs(step - scale) < Math.abs((ZOOM_STEPS[nearest] ?? step) - scale)) nearest = index
  })
  return nearest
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
function actionsFor(files: PairedFiles, row: UploadRow): UploadActions {
  return {
    cancel: () => {
      files.cancel(row.key)
    },
    remove: () => {
      files.remove(row.key)
    },
    add: () => {
      files.add(row)
    }
  }
}

/** Where a file's upload stands, in words. */
const UPLOAD_WORDS: Readonly<Record<DraftAttachment['upload'], string>> = {
  uploading: 'uploading',
  uploaded: 'uploaded',
  failed: 'not uploaded'
}

/** How many cells the probe that measures the grid's cell holds. */
const PROBE_CELLS = 10

/** One cell of the phone's grid in pixels: a column of the probe, and a line of the grid. */
function cellOf(probe: HTMLSpanElement | null): CellSize | null {
  const box = probe?.getBoundingClientRect()
  if (!probe || !box || box.width <= 0) return null
  const grid = probe.parentElement
  const style = grid ? getComputedStyle(grid) : null
  const line = style?.lineHeight ?? ''
  const size = parseFloat(style?.fontSize ?? '')
  // A line is as tall as the grid's own line height, which a unitless one gives as a multiple.
  const pitch = line.endsWith('px')
    ? parseFloat(line)
    : Number.isFinite(parseFloat(line)) && Number.isFinite(size)
      ? parseFloat(line) * size
      : box.height
  return { width: box.width / PROBE_CELLS, height: pitch > 0 ? pitch : box.height }
}

/** The screen where it rests. */
const AT_REST: Point = { x: 0, y: 0 }

/** The four buttons that move the window a page each way, and the room each one needs. */
const PAGE_MOVES = [
  { name: 'up', label: 'Up', across: 0, down: -1, limit: 'up' },
  { name: 'down', label: 'Down', across: 0, down: 1, limit: 'down' },
  { name: 'left', label: 'Left', across: -1, down: 0, limit: 'left' },
  { name: 'right', label: 'Right', across: 1, down: 0, limit: 'right' }
] as const

/** The session's screen, as cells drawn as text, zoomed by the pinch and moved by a drag in view mode. */
function RawTerminal({
  screen,
  busy,
  ended,
  openingKey,
  shift,
  roomNow,
  onPan,
  surfaceRef,
  probeRef,
  mode,
  zoom,
  onZoom,
  controlling,
  programWheel,
  onProgramWheel
}: {
  readonly screen: TerminalScreen | null
  readonly busy: boolean
  readonly ended: boolean
  /** Which opening of which session the screen is, which a drag belongs to. */
  readonly openingKey: string
  /** Where the screen is drawn from its own place: moved by the moves not yet settled. */
  readonly shift: Cells
  readonly roomNow: () => TerminalRoom | null
  readonly onPan: (cells: Cells) => Cells
  readonly surfaceRef: React.RefObject<HTMLDivElement | null>
  readonly probeRef: React.RefObject<HTMLSpanElement | null>
  readonly mode: ViewMode
  readonly zoom: number
  readonly onZoom: (steps: number) => void
  /** Whether the view controls the program, so a drag in control mode turns its wheel. */
  readonly controlling: boolean
  /** Whether a wheel turn reaches the program, or null with no screen. */
  readonly programWheel: TerminalWheel | null
  /** Turns the program's wheel `turns` times at the session's cell `at`. */
  readonly onProgramWheel: (at: TerminalCell, turns: number) => void
}): ReactNode {
  // The fingers down in the gesture in progress, each where it is now. An event of any other finger
  // belongs to no gesture and is ignored.
  const pointers = useRef(new Map<number, Point>())
  // Where the gesture began. A drag is the displacement from that origin, not a sum of each move's
  // step: adding steps makes the distance depend on how many events the device sent.
  const start = useRef<{ x: number; y: number; spread: number } | null>(null)
  // The one-finger drag in progress in view mode. The part of it not sent is drawn on a layer of
  // its own, which only the drag and the changes below touch.
  const dragging = useRef<HeldDrag | null>(null)
  const dragLayer = useRef<HTMLDivElement | null>(null)
  // The one-finger drag in control mode, which turns the program's wheel: its finger, where it began
  // counting rows from, the rows it has counted, and where the finger is.
  const turning = useRef<{ pointer: number; origin: number; counted: number; last: Point } | null>(null)
  // The pinch in progress: the zoom step it began at and how far apart the fingers were. While it
  // lasts the screen is scaled with the fingers, and the zoom takes the step nearest where they end.
  const pinching = useRef<{ zoom: number; spread: number } | null>(null)
  // One cell in pixels, measured once laid out at each zoom and screen, for drawing the shift.
  const [cell, setCell] = useState<CellSize | null>(null)
  useLayoutEffect(() => {
    const measured = cellOf(probeRef.current)
    setCell((current) =>
      current?.width === measured?.width && current?.height === measured?.height ? current : measured
    )
  }, [probeRef, zoom, screen])
  const draggable = mode === 'view' && !ended

  /** Draws the part of the drag not sent. */
  const drawDrag = (at: Point) => {
    const layer = dragLayer.current
    if (layer === null) return
    layer.style.transform = at.x === 0 && at.y === 0 ? '' : `translate(${at.x}px, ${at.y}px)`
  }

  /**
   * Scales the screen with the fingers while a pinch lasts, from the point between them, so the
   * text grows and shrinks as they move and follows them back if they reverse. Nothing is sent:
   * the zoom changes once, when the pinch ends.
   */
  const drawPinch = (factor: number, around: Point | null) => {
    const layer = dragLayer.current
    const surface = surfaceRef.current
    if (layer === null) return
    if (factor === 1 || around === null || surface === null) {
      layer.style.transform = ''
      layer.style.transformOrigin = ''
      return
    }
    // The point between the fingers, in the layer's own box as it is laid out. The layer's drawn
    // box already carries the scale of the fingers' last movement, and an origin taken from it
    // would move with every movement and carry the text away from under them.
    const frame = surface.getBoundingClientRect()
    const left = frame.left + surface.clientLeft + layer.offsetLeft - surface.scrollLeft
    const top = frame.top + surface.clientTop + layer.offsetTop - surface.scrollTop
    layer.style.transformOrigin = `${around.x - left}px ${around.y - top}px`
    layer.style.transform = `scale(${factor})`
  }

  /** The scale the fingers have reached, as a factor of the zoom the pinch began at. */
  const pinchFactor = (held: { zoom: number; spread: number }): number => {
    const [first, second] = [...pointers.current.values()]
    if (first === undefined || second === undefined || held.spread === 0) return 1
    const spread = Math.hypot(first.x - second.x, first.y - second.y)
    const from = ZOOM_STEPS[held.zoom] ?? 1
    const lowest = ZOOM_STEPS[0]
    const highest = ZOOM_STEPS[ZOOM_STEPS.length - 1] ?? from
    const reached = Math.min(highest, Math.max(lowest, (from * spread) / held.spread))
    return reached / from
  }

  /** Ends the drag in progress, sending nothing: its part not sent is dropped. */
  const dropDrag = () => {
    dragging.current = null
    drawDrag(AT_REST)
  }

  /**
   * Sends the whole cells a drag has crossed, and draws the screen at its new place before the next
   * paint, so the screen and the drag's part on its own layer never show out of step. Drawing it may
   * draw a change of the view that was waiting, whose effects end or begin again the drag, so a
   * handler calls this last, once the drag and its part are stored.
   */
  const sendDragged = (cells: Cells) => {
    if (cells.across === 0 && cells.down === 0) return
    flushSync(() => {
      onPan(cells)
    })
  }

  // Every change of the view a gesture was made in ends it here, at the change itself: another
  // opening, another mode, or the view's end. A change that comes back to where it was is a change
  // too. The fingers still down leave the gesture, so what they do until they lift neither moves
  // the window nor reaches the program.
  useLayoutEffect(() => {
    pointers.current.clear()
    start.current = null
    dragging.current = null
    turning.current = null
    pinching.current = null
    const layer = dragLayer.current
    if (layer !== null) {
      layer.style.transform = ''
      layer.style.transformOrigin = ''
    }
  }, [openingKey, mode, ended])
  // A new cell size: a drag begins again from where the finger is, and its part not sent is dropped.
  const cellWidth = cell?.width
  const cellHeight = cell?.height
  useLayoutEffect(() => {
    const held = dragging.current
    if (held !== null) {
      dragging.current =
        cellWidth === undefined || cellHeight === undefined
          ? null
          : restartDrag(held, { width: cellWidth, height: cellHeight })
    }
    const layer = dragLayer.current
    if (layer !== null) layer.style.transform = ''
  }, [cellWidth, cellHeight])
  // A new cell size, or the program starting or stopping to read the wheel: a drag turning its wheel
  // counts again from where the finger is, and the part of a row it had is dropped.
  useLayoutEffect(() => {
    const held = turning.current
    if (held !== null) turning.current = { ...held, origin: held.last.y, counted: 0 }
  }, [cellWidth, cellHeight, programWheel])

  /** Takes the gesture's origin again from the fingers that are still down. */
  const rebase = () => {
    const points = [...pointers.current.values()]
    const first = points[0]
    if (!first) {
      start.current = null
      return
    }
    start.current = {
      x: first.x,
      y: first.y,
      spread:
        points.length >= 2 && points[1]
          ? Math.hypot(first.x - points[1].x, first.y - points[1].y)
          : 0
    }
  }

  /** A finger the browser took away: it ends what it was doing and sends nothing. */
  const forget = (pointer: number) => {
    if (!pointers.current.delete(pointer)) return
    rebase()
    if (dragging.current?.pointer === pointer) dropDrag()
    if (turning.current?.pointer === pointer) turning.current = null
    if (pinching.current !== null && pointers.current.size < 2) {
      // A pinch the browser ended changes nothing.
      pinching.current = null
      drawPinch(1, null)
    }
  }

  const palette = screen?.palette
  const gridName = useId()
  return (
    <div
      className="m-terminal"
      ref={surfaceRef}
      data-mode={mode}
      data-testid="mobile-terminal"
      aria-busy={busy}
      style={
        {
          '--zoom': ZOOM_STEPS[zoom] ?? 1,
          ...(palette
            ? {
                background: `rgb(${palette.background.red}, ${palette.background.green}, ${palette.background.blue})`
              }
            : {}),
          // In view mode the text is not selectable, so a press or a long press starts no selection.
          ...(mode === 'view' ? { userSelect: 'none', WebkitUserSelect: 'none' } : {})
        } as React.CSSProperties
      }
      onPointerDown={(event) => {
        // In view mode the press is the view's: the browser neither starts a selection nor drags
        // away text selected before, which would take the pointer from the drag.
        if (mode === 'view') event.preventDefault()
        event.currentTarget.setPointerCapture(event.pointerId)
        pointers.current.set(event.pointerId, { x: event.clientX, y: event.clientY })
        rebase()
        // One finger in view mode drags the window, and one in control mode turns the program's
        // wheel; a second one ends either and pinches.
        const at = { x: event.clientX, y: event.clientY }
        if (pointers.current.size === 1 && draggable && cell !== null) {
          dragging.current = { pointer: event.pointerId, drag: beginDrag(at), cell, last: at }
        } else if (pointers.current.size === 1 && mode === 'control' && controlling) {
          turning.current = { pointer: event.pointerId, origin: at.y, counted: 0, last: at }
        } else {
          if (dragging.current !== null) dropDrag()
          turning.current = null
          if (pointers.current.size === 2) {
            pinching.current = { zoom, spread: start.current?.spread ?? 0 }
          }
        }
      }}
      onPointerMove={(event) => {
        if (!pointers.current.has(event.pointerId)) return
        pointers.current.set(event.pointerId, { x: event.clientX, y: event.clientY })
        const pinch = pinching.current
        if (pinch !== null) {
          const [first, second] = [...pointers.current.values()]
          drawPinch(
            pinchFactor(pinch),
            first !== undefined && second !== undefined
              ? { x: (first.x + second.x) / 2, y: (first.y + second.y) / 2 }
              : null
          )
          return
        }
        const turned = turning.current
        if (turned !== null && turned.pointer === event.pointerId) {
          // A turn for each row the finger has crossed since the last, sent at the session's cell
          // under the finger now. Rows it crosses where no cell of the live screen is are dropped.
          const at = { x: event.clientX, y: event.clientY }
          const rows = cell === null ? turned.counted : dragRows(turned.origin, at.y, cell.height)
          turning.current = { ...turned, counted: rows, last: at }
          const turns = heldTurns(rows - turned.counted)
          const surface = surfaceRef.current
          const grid = probeRef.current?.parentElement
          if (turns === 0 || programWheel !== 'reaches' || screen === null || cell === null) return
          if (surface == null || grid == null) return
          const under = cellUnder(at, grid, surface, screen, cell)
          if (under !== null) onProgramWheel(under, turns)
          return
        }
        const held = dragging.current
        if (held === null || held.pointer !== event.pointerId) return
        const room = roomNow()
        if (room === null) return
        const at = { x: event.clientX, y: event.clientY }
        const element = event.currentTarget
        const step = dragTo(held.drag, at, held.cell, room, {
          width: element.clientWidth,
          height: element.clientHeight
        })
        dragging.current = { ...held, drag: step.drag, last: at }
        drawDrag(step.offset)
        sendDragged(step.send)
      }}
      onPointerUp={(event) => {
        if (!pointers.current.has(event.pointerId)) return
        const pinch = pinching.current
        // A pinch ends on the zoom step nearest where the fingers left the text.
        const target = pinch === null ? null : nearestZoom((ZOOM_STEPS[pinch.zoom] ?? 1) * pinchFactor(pinch))
        pointers.current.delete(event.pointerId)
        // A finger leaving changes what the gesture is measured from, so the origin is taken
        // again from the fingers still down. Keeping the old one makes the next gesture jump by
        // whatever the lifted finger had travelled.
        rebase()
        const held = dragging.current
        if (held?.pointer === event.pointerId) {
          // A lifted finger sends only the cells rounding adds.
          dropDrag()
          const room = roomNow()
          if (room === null) return
          sendDragged(releaseDrag(held.drag, { x: event.clientX, y: event.clientY }, held.cell, room))
          return
        }
        // A finger turning the program's wheel sends nothing more as it lifts: a part of a row is no
        // turn, so a tap sends nothing.
        if (turning.current?.pointer === event.pointerId) turning.current = null
        if (pinch !== null) {
          pinching.current = null
          drawPinch(1, null)
          // The nearest step decides, which is also what keeps an unsteady two-finger touch from
          // changing anything: it ends nearer the step it began at than any other.
          if (target !== null && target !== pinch.zoom) onZoom(target - pinch.zoom)
        }
      }}
      onPointerCancel={(event) => {
        forget(event.pointerId)
      }}
      onDragStart={(event) => {
        if (mode === 'view') event.preventDefault()
      }}
      onLostPointerCapture={(event) => {
        forget(event.pointerId)
      }}
    >
      <div ref={dragLayer}>
        <pre
          className="m-terminal-grid"
          data-terminal-grid={gridName}
          style={{
            transform: `translate(${-shift.across * (cell?.width ?? 0)}px, ${
              -shift.down * (cell?.height ?? 0)
            }px)`
          }}
        >
          <span
            ref={probeRef}
            aria-hidden="true"
            style={{ position: 'absolute', visibility: 'hidden', pointerEvents: 'none' }}
          >
            {'M'.repeat(PROBE_CELLS)}
          </span>
          {/* Selected text takes the session's selection colours, as it does on the desktop. */}
          {palette ? <style data-terminal-selection="">{selectionRule(gridName, palette)}</style> : null}
          {screen && palette
            ? screen.lines.map((line, index) => (
                <span key={`${index}-${line.row}`} data-testid="mobile-terminal-line">
                  {stretchesOf(line).map((stretch) =>
                    stretch.piece === null ? (
                      <span key={stretch.column}>{stretch.text}</span>
                    ) : (
                      // A box of exactly the piece's cells that cuts what it holds at its edges, so
                      // no glyph, an italic one's overhang included, reaches the cells beside it.
                      <span
                        key={stretch.column}
                        data-cells={stretch.piece.cells}
                        style={{
                          ...styleOf(stretch.piece.rendition, palette),
                          display: 'inline-block',
                          width: `${stretch.text.length}ch`,
                          overflow: 'hidden',
                          verticalAlign: 'top'
                        }}
                      >
                        {stretch.text}
                      </span>
                    )
                  )}
                  {'\n'}
                </span>
              ))
            : null}
        </pre>
      </div>
    </div>
  )
}

/**
 * One document node, as the phone shows it.
 *
 * A phone shows less than a desktop window does, and what it shows is the node's own words rather
 * than a rendering of every kind it could be. Each kind names itself, so a node this build does
 * not draw fully is still a node the person can see is there.
 */
function readNode(item: ConversationItem, index: number): ReadNode {
  if (item.source === 'entry') {
    const { entry } = item
    return {
      id: item.id,
      role: entryLabel(entry.kind),
      kind: entry.kind,
      text: entry.text,
      markdown: entry.kind === 'message'
    }
  }
  const outer = item.node as { id?: string; body?: Record<string, unknown> }
  const body = outer.body ?? {}
  // Only a string is text. A field that is not one is a node shape this build does not draw, and
  // showing "[object Object]" to a person would be worse than showing the kind alone.
  const text = (name: string): string => (typeof body[name] === 'string' ? body[name] : '')
  const kind = text('kind') || 'node'
  const id = outer.id ?? String(index)
  const read = (role: string, shown: string, markdown?: true): ReadNode => ({
    id,
    role,
    kind,
    text: shown,
    markdown
  })
  switch (kind) {
    case 'message':
      return read(text('author') || nodeKindLabel(kind), text('text'))
    case 'markdown':
      return read(nodeKindLabel(kind), text('source'), true)
    case 'tool': {
      const summary = text('summary')
      return read(
        `${nodeKindLabel(kind)} · ${text('name')}`,
        summary ? `${text('outcome')} · ${summary}` : text('outcome')
      )
    }
    case 'diff': {
      const files = (body['files'] as { path?: string; added?: number; removed?: number }[]) ?? []
      return {
        ...read(
          nodeKindLabel(kind),
          files.map((file) => `${file.path ?? ''} +${file.added ?? 0} −${file.removed ?? 0}`).join(', ')
        ),
        technical: true
      }
    }
    case 'approval_ref':
      return read(nodeKindLabel(kind), 'A decision is waiting in the inbox.')
    case 'action_group':
      return read(nodeKindLabel(kind), text('label'))
    default:
      // A kind this build does not draw fully is still named, in words: its identifier is data.
      return read(nodeKindLabel(kind), '')
  }
}
