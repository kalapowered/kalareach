/**
 * What every screen shares: the port, the current place, the passing messages, and this
 * computer's owner confirmations.
 *
 * There is no store framework here. The application's state is small and almost all of it belongs
 * to one screen; the things that do not are the host port, the toast and the confirmations, and a
 * context is the plainest way to hold those.
 */

import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useState,
  useSyncExternalStore,
  type ReactNode
} from 'react'

import type { ActionRight } from '@kalareach/protocol'

import type { HostPort, StoredHold, TerminalPlace } from '../host/port'
import { AnnouncementScope } from '../components/announcements'
import { sheetsHeld } from '../components/reviewGuard'
import { closeSheets, type ToastAction, type ToastMessage } from '../components/ui'
import { ChannelShelf } from '../model/channel-messages'
import { AccountMark, ConnectedHost, stampedPort } from '../host/stamped'
import { followAccountChange } from './account-clear'
import { DraftBook } from '../model/draft-book'
import { ManualPaths } from '../model/manual-paths'
import { PairedUploads } from '../model/paired-uploads'
import { QuestionForms } from '../model/question-forms'
import { Openings } from '../model/openings'
import { ReceiptReads } from '../model/receipt-reads'
import { holdRemovable, type Submission } from '../model/receipts'
import { SessionAnswers } from '../model/session-answers'
import { SessionStates, type SessionState } from '../model/sessions'
import { ConfirmationStore } from '../pairing/confirmationStore'
import { applyMode, modeApplications } from '../theme-init'

/** The screens the navigation model has. */
export type Place =
  | { readonly view: 'attention' }
  | { readonly view: 'sessions' }
  | { readonly view: 'hosts' }
  | { readonly view: 'devices' }
  | { readonly view: 'changesets' }
  | { readonly view: 'plugins' }
  | { readonly view: 'pairing' }
  | { readonly view: 'setup' }
  | { readonly view: 'drafts' }
  | {
      readonly view: 'session'
      readonly sessionId: string
      readonly pane: 'semantic' | 'terminal' | 'output'
    }


interface AppValue {
  readonly port: HostPort
  /** The account this window acts under: what a submission reads once, as it is pressed. */
  readonly account: AccountMark
  /** What every session's views share, kept apart from every other session's. */
  readonly sessions: SessionStates
  /** The newest opening of each session a screen has made, and what the host said of it. */
  readonly openings: Openings
  /** The newest answer to a read of each session, for the screen that draws the session's state. */
  readonly sessionAnswers: SessionAnswers
  /**
   * The drafts of this window, and the writer that keeps them on this device. It lives above both
   * layouts and every tab, so closing a tab or switching views forgets no draft.
   */
  readonly drafts: DraftBook
  /**
   * The messages sent over a channel that confirms nothing, and the records of sends under way, as
   * this device keeps them apart from the drafts. Like the book, it lives above both layouts.
   */
  readonly channelMessages: ChannelShelf
  /** The paths the host gave for the files attached to drafts, for the person to give to an agent. */
  readonly paths: ManualPaths
  /**
   * The files this window sends to a host the device is paired with, and where each stands. Like the
   * application's own upload, it outlives the screen that started it.
   */
  readonly uploads: PairedUploads
  /** The answers people have begun to give, which outlive the screen that showed each. */
  readonly questionForms: QuestionForms
  /**
   * What the host last said, in a read, of the actions this window sent: the revision a later
   * prompt quotes when it supersedes an outcome nobody could establish.
   */
  readonly receiptReads: ReceiptReads
  /**
   * The rights the connection last reported, kept while contact is out and for a screen that opens
   * after it ended. The shell writes it as it hears the connection; a control that only keeps what
   * a person typed reads it.
   */
  readonly lastRights: readonly ActionRight[] | null
  /** Notes the rights the connection has just reported. */
  readonly rememberRights: (rights: readonly ActionRight[]) => void
  readonly place: Place
  readonly go: (place: Place) => void
  readonly toast: ToastMessage | null
  /**
   * Shows a passing message, with the one thing it offers to do, if any, and the words a screen
   * reader is told in place of the written ones, if they are better said another way.
   */
  readonly say: (
    text: string,
    presentation?: ToastMessage['tone'] | Pick<ToastMessage, 'tone' | 'held'>,
    action?: ToastAction,
    spoken?: string
  ) => void
  readonly dismissToast: () => void
  /** The open session tabs, in the order the person opened them. */
  readonly tabs: readonly string[]
  readonly openTab: (sessionId: string) => void
  readonly closeTab: (sessionId: string) => void
  /** This computer's owner confirmations, which every screen reads. */
  readonly confirmations: ConfirmationStore
  /**
   * How many times the answers kept on this device have changed since the window opened. A list of
   * them reads again when it moves, so an answer given on one screen is listed on another at once.
   */
  readonly keptVersion: number
  /** Says the answers kept on this device changed. */
  readonly keptChanged: () => void
}

const AppContext = createContext<AppValue | null>(null)

/** The topic of the messages that announce owner confirmations. */
const CONFIRMATIONS_TOPIC = 'owner-confirmations'

/** Provides the port and the place to everything under it. */
export function AppProvider({
  port: hostPort,
  children,
  initialPlace = { view: 'attention' },
  uploadPollMs
}: {
  readonly port: HostPort
  readonly children: ReactNode
  readonly initialPlace?: Place
  /** How often the application is asked how far the open uploads are. A case asks often. */
  readonly uploadPollMs?: number
}): ReactNode {
  // The account the window acts under: every command that acts for an account carries its mark,
  // which native code compares with the account signed in at the command's entry.
  const [accountMark] = useState(() => new AccountMark())
  const markNow = accountMark.read
  const [connectedHost] = useState(() => new ConnectedHost())
  const port = useMemo(
    () => stampedPort(hostPort, markNow, connectedHost),
    [hostPort, markNow, connectedHost]
  )
  const [place, setPlace] = useState<Place>(initialPlace)
  const [toast, setToast] = useState<ToastMessage | null>(null)
  const [tabs, setTabs] = useState<readonly string[]>([])
  const [keptVersion, setKeptVersion] = useState(0)
  const keptChanged = useCallback(() => {
    setKeptVersion((current) => current + 1)
  }, [])
  // One store per window, created once. A store built during render would be a different store on
  // every render, and every session's state would go with the old one.
  const [sessions] = useState(() => new SessionStates())
  const [openings] = useState(() => new Openings())
  const [sessionAnswers] = useState(() => new SessionAnswers())
  const [drafts] = useState(() => new DraftBook(port))
  const [channelMessages] = useState(() => new ChannelShelf(port))
  const [paths] = useState(() => new ManualPaths(port))
  const [uploads] = useState(() => new PairedUploads(port, uploadPollMs))
  const [questionForms] = useState(() => new QuestionForms())
  const [receiptReads] = useState(() => new ReceiptReads())
  const [lastRights, setLastRights] = useState<readonly ActionRight[] | null>(null)
  const rememberRights = useCallback((rights: readonly ActionRight[]) => {
    setLastRights((held) =>
      held !== null && held.length === rights.length && held.every((each, i) => each === rights[i])
        ? held
        : rights
    )
  }, [])

  const say = useCallback<AppValue['say']>(
    (text, presentation = 'success', action, spoken) => {
      const { tone, held } = typeof presentation === 'string' ? { tone: presentation, held: undefined } : presentation
      setToast({ id: Date.now() + Math.random(), text, held, spoken, tone, action })
    },
    []
  )

  // When the account changes, what this window holds for the earlier one goes from the screen.
  useEffect(
    () => followAccountChange({ port: hostPort, mark: accountMark, host: connectedHost, uploads, drafts, say }),
    [hostPort, accountMark, connectedHost, uploads, drafts, say]
  )

  // The window is in the colour mode native code keeps, whoever changed it and whatever is on
  // screen: one made on another device and followed, a choice kept in the account sheet, and the
  // mode as it stands when the window starts, which a reload would otherwise leave as the window
  // was first opened. The first read is made once the listener is live, so no change falls between
  // them, and its answer is dropped when a mode was applied after it was asked for: a press or a
  // change heard since is newer than it.
  useEffect(() => {
    let stop: (() => void) | null = null
    let ended = false
    // The drafts of other devices that were brought down are in the store, and this window reads
    // the store again when their number moves.
    let arrivals: number | null = null
    void port
      .onSettings((view) => {
        applyMode(view.colour_mode)
        const brought = view.sync.drafts.arrivals
        if (arrivals !== null && brought !== arrivals) void drafts.reload()
        arrivals = brought
      })
      .then(
        (unlisten) => {
          if (ended) unlisten()
          else stop = unlisten
        },
        // A listener that could not be had leaves the read, which is still worth making.
        () => undefined
      )
      .then(() => {
        if (ended) return
        const asked = modeApplications()
        port
          .settingsView()
          .then((view) => {
            if (!ended && modeApplications() === asked) applyMode(view.colour_mode)
            arrivals ??= view.sync.drafts.arrivals
          })
          .catch(() => undefined)
      })
    return () => {
      ended = true
      stop?.()
    }
  }, [port, drafts])

  // The drafts kept on this device are read once, and written as the window is hidden or closed.
  // A write is also made at every change, so these two are a second chance, not the only one.
  useEffect(() => {
    // The shelf is read once the book's first read has answered, whether or not it worked, and no
    // read of it, from the page or the window showing again, starts before: the shelf holds each
    // one until then. It is read again at the end of each later read of the drafts.
    channelMessages.after(drafts.hydrate())
    void channelMessages.refresh()
    const reread = drafts.onReloaded(() => {
      void channelMessages.refresh()
    })
    const told = drafts.onNotice((words) => {
      say(words, 'pending')
    })
    const write = () => {
      drafts.writeAll()
    }
    const hidden = () => {
      if (document.visibilityState === 'hidden') write()
      else void channelMessages.refresh()
    }
    window.addEventListener('pagehide', write)
    document.addEventListener('visibilitychange', hidden)
    return () => {
      told()
      reread()
      window.removeEventListener('pagehide', write)
      document.removeEventListener('visibilitychange', hidden)
    }
  }, [drafts, channelMessages, say])

  const openTab = useCallback((sessionId: string) => {
    setTabs((current) => (current.includes(sessionId) ? current : [...current, sessionId]))
  }, [])

  const closeTab = useCallback(
    (sessionId: string) => {
      setTabs((current) => current.filter((each) => each !== sessionId))
      sessions.forget(sessionId)
      openings.forget(sessionId)
    },
    [sessions, openings]
  )

  const go = useCallback(
    (next: Place) => {
      setPlace(next)
      if (next.view === 'session') openTab(next.sessionId)
    },
    [openTab]
  )

  // One store for the window's life: requests are announced once, on whichever screen the person
  // is, and "Review" takes them to the first of them in Attention. A message that is already
  // announcing requests takes in the ones that arrive after it, in place, so what the person is
  // using in it stays where it is.
  const [confirmations] = useState(
    () =>
      new ConfirmationStore(port, (arrived, waiting, review) => {
        const [first] = arrived
        const text =
          waiting === 1 && first !== undefined
            ? `${first.host_name} needs your confirmation`
            : `${waiting} requests need your confirmation`
        const action: ToastAction = {
          label: 'Review',
          act: () => {
            if (sheetsHeld() || !review()) return
            closeSheets()
            go({ view: 'attention' })
          }
        }
        setToast((current) =>
          current?.topic === CONFIRMATIONS_TOPIC
            ? { ...current, text, action, said: (current.said ?? 0) + 1 }
            : { id: Date.now() + Math.random(), text, tone: 'pending', action, topic: CONFIRMATIONS_TOPIC }
        )
      })
  )

  useEffect(() => {
    if (place.view !== 'attention') confirmations.cancelFocus()
  }, [confirmations, place])

  const value = useMemo<AppValue>(
    () => ({
      port,
      account: accountMark,
      sessions,
      openings,
      sessionAnswers,
      drafts,
      channelMessages,
      paths,
      uploads,
      questionForms,
      receiptReads,
      lastRights,
      rememberRights,
      place,
      go,
      toast,
      say,
      dismissToast: () => {
        setToast(null)
      },
      tabs,
      openTab,
      closeTab,
      confirmations,
      keptVersion,
      keptChanged
    }),
    [
      port,
      accountMark,
      sessions,
      openings,
      sessionAnswers,
      drafts,
      channelMessages,
      paths,
      uploads,
      questionForms,
      receiptReads,
      lastRights,
      rememberRights,
      place,
      go,
      toast,
      say,
      tabs,
      openTab,
      closeTab,
      confirmations,
      keptVersion,
      keptChanged
    ]
  )

  return (
    <AppContext.Provider value={value}>
      <AnnouncementScope>{children}</AnnouncementScope>
    </AppContext.Provider>
  )
}

/** Reads the shared value. */
export function useApp(): AppValue {
  const value = useContext(AppContext)
  if (!value) throw new Error('This component must be rendered inside the application.')
  return value
}

/** What a raw terminal view keeps of its place for the next one: read once at open, written at close. */
export interface KeptPlace {
  /** Begins an opening of the view: the place it restores, and its one right to keep the place it ends at. */
  readonly begin: () => KeptOpening
}

export interface KeptOpening {
  /** The place the session's last view was left at. */
  readonly place: TerminalPlace | null
  /** Keeps the place this opening ended at, unless the session was forgotten after the opening began. */
  readonly keep: (place: TerminalPlace | null) => void
}

/**
 * The place the raw terminal view of `sessionId` was left at. The functions are the same for as long
 * as the session is, and each reaches this session's state alone: a view that closes after the pane
 * moved on to another session still writes the session it was opened for.
 */
export function useKeptPlace(sessionId: string): KeptPlace {
  const { sessions } = useApp()
  return useMemo(
    () => ({
      begin: () => {
        const began = sessions.forgotten(sessionId)
        return {
          place: sessions.get(sessionId).terminal,
          keep: (place: TerminalPlace | null) => {
            // A tab that was closed after this opening began has forgotten its place, though its
            // state is held for what is still owed: the view that closes with it keeps nothing.
            if (sessions.forgotten(sessionId) !== began) return
            sessions.update(sessionId, (current) =>
              current.terminal === place ? current : { ...current, terminal: place }
            )
          }
        }
      }
    }),
    [sessions, sessionId]
  )
}

/** What this device has sent to one session, read without making a state for it. */
export function useSubmissions(sessionId: string): readonly Submission[] {
  const { sessions } = useApp()
  return useSyncExternalStore(
    useCallback((listener) => sessions.subscribe(listener), [sessions]),
    () => sessions.submissionsOf(sessionId)
  )
}

/**
 * How many of these records of sends this window gives no Remove: the row it holds for the record
 * waits for the host's answer (see `holdRemovable`).
 */
export function useWaitingHolds(holds: readonly StoredHold[]): number {
  const { sessions } = useApp()
  return useSyncExternalStore(
    useCallback((listener) => sessions.subscribe(listener), [sessions]),
    () => holds.filter((hold) => !holdRemovable(sessions.submissionsOf(hold.sessionId), hold.holdId)).length
  )
}

/**
 * Reads and writes one session's state.
 *
 * The update function is bound to this session, so a view cannot write another session's state
 * even by mistake.
 */
export function useSession(sessionId: string): {
  readonly state: SessionState
  readonly update: (change: (current: SessionState) => SessionState) => void
} {
  const { sessions } = useApp()
  const state = useSyncExternalStore(
    useCallback((listener) => sessions.subscribe(listener), [sessions]),
    () => sessions.get(sessionId)
  )
  const update = useCallback(
    (change: (current: SessionState) => SessionState) => {
      sessions.update(sessionId, change)
    },
    [sessions, sessionId]
  )
  return { state, update }
}
