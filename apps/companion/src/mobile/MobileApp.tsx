/**
 * The phone's shell.
 *
 * Three places along the bottom, one screen at a time, and one settings control on every screen. The
 * settings open as a sheet over whatever is there, so a person who changes how the application
 * looks has not left it. The account has a page of its own, reached from the settings and not from
 * the bar. Navigation is used dozens of times a day, so nothing about it animates: a transition
 * between tabs is a delay between a person deciding and the interface agreeing.
 *
 * The shell owns the connection state and the lifecycle, because both are facts about the device
 * rather than about a screen, and both are what the recovery banner and the inbox are drawn from.
 */

import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from 'react'

import type { ActionRight } from '@kalareach/protocol'

import { ShellConnection } from '../app/rights'
import { useApp } from '../app/state'
import { takeSheetPop } from '../components/sheet-back'
import { Toast } from '../components/ui'
import { failureMessage, type StillReaching } from '../host/port'
import {
  AttentionGlyph,
  HostsGlyph,
  SessionsGlyph,
  SettingsButton,
  TabBar,
  TopBar,
  type Destination
} from './components/chrome'
import { PhoneBoundary } from './components/PhoneBoundary'
import { Account } from './views/Account'
import { Inbox } from './views/Inbox'
import { MobileHosts, MobileSessions } from './views/Places'
import { MobileSession } from './views/MobileSession'
import { MobileSettings } from './views/Settings'
import { VoiceRoute } from '../voice/VoiceRoute'
import { useRebind } from '../app/drafts'
import { KeptDrafts } from '../views/KeptDrafts'
import type { Channel } from '../model/account'
import { useReachedHost } from './model/held'
import { NeedsYouReader, useNeedsYouCount } from './model/needs-you-reader'
import { useKeyboardInset, useLifecycle } from './useLifecycle'
import { PHONE_SHOWS } from './hidden-features'
import { detectSurface, type Surface } from './platform'
import './mobile.css'

/**
 * The places. The first three are on the bar, under the names a person reads: Needs you, Sessions
 * and Computers. Their addresses stay as links and notifications know them. The account page is not
 * on the bar: the settings lead to it.
 */
type Tab = 'attention' | 'sessions' | 'hosts' | 'account'

/**
 * Where the shell is: a destination, and the session open inside it when there is one, and whether
 * the settings are open over it.
 */
interface Place {
  readonly tab: Tab
  /** Where the account page was opened from, which its way back returns to. */
  readonly from?: Place
  readonly sessionId?: string
  /** The share the session is opened under, for a session that is shared with this phone. */
  readonly grantId?: string
  /** The pane the session opens on, where the way into it names one. */
  readonly pane?: 'terminal'
  /**
   * Set on the one opening that follows this phone's own applied start of a session with no window
   * of the computer's own. The session screen takes control once for it, and tells the shell when it
   * has spent the mark; the shell then takes it out of this place and out of every place it keeps.
   * It lives in memory with the place: no other way into a session sets it.
   */
  readonly startedHere?: boolean
  readonly settings?: boolean
  /** The voice screen, over the sessions list: opened from it, and left the way a session is. */
  readonly voice?: boolean
  /** The list of kept drafts, over the sessions list, and left the way the voice screen is. */
  readonly drafts?: boolean
}

const TABS: readonly Tab[] = ['attention', 'sessions', 'hosts', 'account']

/**
 * The place without the mark of a start, and without it in every place it keeps to come back to.
 * The place itself is returned where it held no mark.
 */
function withoutStartMark(place: Place): Place {
  const from = place.from === undefined ? undefined : withoutStartMark(place.from)
  if (place.startedHere !== true && from === place.from) return place
  return from === undefined
    ? { ...place, startedHere: false }
    : { ...place, startedHere: false, from }
}

/**
 * Where an address says to open.
 *
 * A notification about one session has to open that session, so the address the system hands the
 * application when a person taps it names where to go. An address that names nowhere opens the
 * inbox, which is where the application opens anyway.
 */
export function placeFromAddress(search: string): Place {
  const parameters = new URLSearchParams(search)
  const tab = parameters.get('tab')
  const sessionId = parameters.get('session')
  if (sessionId) return { tab: 'sessions', sessionId }
  const named = TABS.find((each) => each === tab)
  return { tab: named ?? 'attention' }
}

/**
 * What this build is, which decides only what the account screen may show. Where the device stands
 * with an account is the backend's to say, so it is read from the host port, not from the build.
 */
export interface MobileBuild {
  readonly channel: Channel
}

const DEFAULT_BUILD: MobileBuild = {
  channel: 'app_store'
}

interface MobileAppProps {
  readonly surface?: Surface
  readonly build?: MobileBuild
  readonly storage?: Storage | null
}

/**
 * The phone application. What waits for the person is read once, above the tab switch, so the bar's
 * badge is current in every place, in a session and with the settings open.
 */
export function MobileApp(props: MobileAppProps): ReactNode {
  return (
    <NeedsYouReader>
      <MobileShell {...props} />
    </NeedsYouReader>
  )
}

function MobileShell({ surface, build = DEFAULT_BUILD, storage }: MobileAppProps): ReactNode {
  const { port, toast, dismissToast, rememberRights } = useApp()
  const resolved =
    surface ??
    detectSurface(
      typeof navigator === 'undefined' ? '' : navigator.userAgent,
      typeof navigator === 'undefined' ? 0 : navigator.maxTouchPoints
    )
  const [place, setPlace] = useState<Place>(() =>
    placeFromAddress(typeof window === 'undefined' ? '' : window.location.search)
  )
  // Where the connection stands, as the shell's first answer or a change since said it: null until
  // then, so neither the bar nor a session claims contact or its loss before anything has answered.
  const [connection, setConnection] = useState<{
    readonly connected: boolean
    readonly environmentId: string | null
    readonly reason: string | null
    readonly reaching: StillReaching | null
    readonly rights: readonly ActionRight[] | null
    readonly paired: boolean
  } | null>(null)
  const lifecycle = useLifecycle(storage)
  useRebind(connection?.connected === true, lifecycle)
  useKeyboardInset()

  // A tap on a notification opened the application. What needs the person is on the attention
  // screen, so that is where it opens: the system says it once, at the start or on coming to the
  // front, and native code gives it to the page once.
  useEffect(() => {
    let watching = true
    port.notificationRoute().then((route) => {
      if (watching && route === 'attention') setPlace({ tab: 'attention' })
    }).catch(() => undefined)
    return () => {
      watching = false
    }
  }, [port, lifecycle.resumed])

  // A page that is loaded while the device holds a call opens on the call. The window can be made
  // again while the call goes on (the system took the scene away and gave one back), and the call's
  // state with its mute and end controls is on the voice screen, so the person is not left to look
  // for it. The voice screen takes up a call it did not start. Only a page still where the address
  // put it is moved, and not one that a notification's tap already sent to the attention screen.
  const firstPlace = useRef(place)
  useEffect(() => {
    let watching = true
    port
      .voiceCallState()
      .then((call) => {
        if (!watching || !PHONE_SHOWS.voice || !(call.running || call.setting_up)) return
        setPlace((current) =>
          current === firstPlace.current && current.tab === 'attention'
            ? { tab: 'sessions', voice: true }
            : current
        )
      })
      .catch(() => undefined)
    return () => {
      watching = false
    }
  }, [port])

  // A look at where notifications stand each time the application is in front, whichever screen it
  // is on: a token the system changed is registered again, a try that stopped for the person is
  // tried again once they have had time to act, and a registration whose outcome nobody knows is
  // asked about while the application that sent it runs, never repeated; after a restart it is left
  // to the person, and a new one is made when they ask for it.
  useEffect(() => {
    void port.pushRefresh().catch(() => undefined)
  }, [port, lifecycle.resumed])

  useEffect(() => {
    document.documentElement.dataset.surface = resolved
    return () => {
      delete document.documentElement.dataset.surface
    }
  }, [resolved])

  // The last input device decides whether anything animates. A hardware keyboard is used dozens
  // of times a minute, and a transition on every key is a delay the person feels; a finger is not.
  useEffect(() => {
    const keyboard = () => {
      document.documentElement.dataset.input = 'keyboard'
    }
    const pointer = () => {
      document.documentElement.dataset.input = 'pointer'
    }
    window.addEventListener('keydown', keyboard, true)
    window.addEventListener('pointerdown', pointer, true)
    return () => {
      window.removeEventListener('keydown', keyboard, true)
      window.removeEventListener('pointerdown', pointer, true)
    }
  }, [])

  // The port's feed gives the latest state once it has one and then each change, once and in order.
  // Each change carries the state and its reason, so nothing is read again.
  useEffect(
    () =>
      port.watchConnection(
        (state) => {
          if (state.connected && state.rights !== null) rememberRights(state.rights)
          setConnection({
            connected: state.connected,
            environmentId: state.environment_id,
            reason: state.reason,
            reaching: state.still_reaching,
            rights: state.connected ? state.rights : null,
            paired: state.connected && state.paired
          })
        },
        (failure) => {
          setConnection({
            connected: false,
            environmentId: null,
            reason: failureMessage(failure),
            reaching: null,
            rights: null,
            paired: false
          })
        }
      ),
    [port, rememberRights]
  )

  // What waits for the person, as the chip on Needs you counts it: the same reader, the same number.
  const waiting = useNeedsYouCount()
  const destinations = useMemo<readonly Destination[]>(
    () => [
      { id: 'attention', label: 'Needs you', glyph: <AttentionGlyph />, badge: waiting },
      { id: 'sessions', label: 'Sessions', glyph: <SessionsGlyph /> },
      { id: 'hosts', label: 'Computers', glyph: <HostsGlyph /> }
    ],
    [waiting]
  )

  const openTerminal = useCallback((sessionId: string) => {
    setPlace({ tab: 'sessions', sessionId, pane: 'terminal' })
  }, [])
  // A start opens on the terminal. Only a start with no window of the computer's own carries the
  // mark: where a window opens, its program takes the input at its own attach, and the keyboard
  // stays with it until the person's press of the switch takes it. A caller that does not say that a
  // window stayed closed gets no mark.
  const openStarted = useCallback((sessionId: string, windowOpened = true) => {
    setPlace(
      windowOpened
        ? { tab: 'sessions', sessionId, pane: 'terminal' }
        : { tab: 'sessions', sessionId, pane: 'terminal', startedHere: true }
    )
  }, [])
  // The session screen has spent the mark of its start: no place that comes back later carries it.
  const spendStart = useCallback(() => {
    setPlace(withoutStartMark)
  }, [])
  const openSession = useCallback((sessionId: string, grantId?: string | null) => {
    setPlace(
      grantId === undefined || grantId === null
        ? { tab: 'sessions', sessionId }
        : { tab: 'sessions', sessionId, grantId }
    )
  }, [])

  const inSession = place.tab === 'sessions' && place.sessionId !== undefined
  const inVoice = place.tab === 'sessions' && place.voice === true && !inSession
  const inDrafts = place.tab === 'sessions' && place.drafts === true && !inSession && !inVoice
  const inAccount = place.tab === 'account'
  const settingsOpen = place.settings === true
  const title = inVoice
    ? 'Voice'
    : inDrafts
      ? 'Saved drafts'
      : inSession
        ? 'Session'
        : place.tab === 'attention'
          ? 'Needs you'
          : place.tab === 'sessions'
            ? 'Sessions'
            : place.tab === 'hosts'
              ? 'Computers'
              : 'Account'
  // Which screen is drawn in the main region. The settings are a sheet over it and do not change
  // it; a move to another screen does, and clears what the boundary around the screen showed.
  const shownKey = inSession
    ? `session:${place.sessionId ?? ''}`
    : inVoice
      ? 'voice'
      : inDrafts
        ? 'drafts'
        : place.tab

  const setSettings = useCallback((open: boolean) => {
    setPlace((current) => ({ ...current, settings: open }))
  }, [])
  const openVoice = useCallback(() => {
    setPlace({ tab: 'sessions', voice: true })
  }, [])
  const openDrafts = useCallback(() => {
    setPlace({ tab: 'sessions', drafts: true })
  }, [])

  // Android's system back does what the bar's control does, so the two are one behaviour rather than
  // two. A place with a way back (a session, the voice screen, the kept drafts, the account page)
  // holds one history entry, and the open settings hold one more over it: a back closes what is on
  // top first and leaves the place with the next.
  const withWayBack = inSession || inVoice || inDrafts || inAccount
  // The entries that this code made go by `history.back()` as well, and each of those is answered by
  // a `popstate` that is not the person's.
  const ownPops = useRef(0)
  // Whether the settings' entry stands, and whether the account page takes it over as its own.
  const settingsEntry = useRef(false)
  const entryLent = useRef(false)
  useEffect(() => {
    if (!withWayBack) return
    if (entryLent.current) {
      entryLent.current = false
      return
    }
    window.history.pushState({ kr: 'place' }, '')
  }, [withWayBack])
  useEffect(() => {
    if (!settingsOpen) return
    window.history.pushState({ kr: 'settings' }, '')
    settingsEntry.current = true
    return () => {
      if (!settingsEntry.current) return
      settingsEntry.current = false
      ownPops.current += 1
      window.history.back()
    }
  }, [settingsOpen])
  const comeBackTo = place.from
  useEffect(() => {
    const onPop = (event: PopStateEvent) => {
      // A sheet that is open holds an entry of its own over the place's, so a back that takes it
      // closes the sheet and nothing else; and the entries that the sheets took away by themselves
      // are answered by a `popstate` that is not the person's.
      if (takeSheetPop(event)) return
      if (ownPops.current > 0) {
        ownPops.current -= 1
        return
      }
      if (settingsEntry.current) {
        settingsEntry.current = false
        setSettings(false)
      } else if (inAccount) {
        setPlace(comeBackTo ?? { tab: 'attention' })
      } else if (withWayBack) {
        setPlace({ tab: 'sessions' })
      }
    }
    window.addEventListener('popstate', onPop)
    return () => {
      window.removeEventListener('popstate', onPop)
    }
  }, [withWayBack, inAccount, comeBackTo, setSettings])

  const openSettings = useCallback(() => {
    setSettings(true)
  }, [setSettings])
  const openComputers = useCallback(() => {
    setPlace({ tab: 'hosts' })
  }, [])
  // The account page opens over the place the settings were opened on, and goes back to it. The
  // history entry of the open settings becomes the page's own where the place held none.
  const openAccount = useCallback(() => {
    settingsEntry.current = false
    entryLent.current = !withWayBack
    setPlace((current) => ({ tab: 'account', from: { ...current, settings: false } }))
  }, [withWayBack])

  const held = useMemo(
    () => ({ rights: connection?.rights ?? null, paired: connection?.paired ?? false }),
    [connection]
  )
  // The book of what is shared with this phone is told where the connection stands from here, where
  // it is heard, and not from the screens that draw it, which come and go.
  useReachedHost(connection)

  const shell = (
    <div className="m-shell" data-surface={resolved}>
      <TopBar
        title={title}
        surface={resolved}
        connection={connection}
        onBack={
          inAccount
            ? () => {
                setPlace(place.from ?? { tab: 'attention' })
              }
            : inSession || inVoice || inDrafts
              ? () => {
                  setPlace({ tab: 'sessions' })
                }
              : undefined
        }
        backLabel={inAccount ? 'Back' : 'Back to sessions'}
        action={<SettingsButton surface={resolved} onPress={openSettings} />}
      />

      <main className="m-main" id="main" tabIndex={-1}>
        <PhoneBoundary form="place" placeKey={shownKey}>
          {place.tab === 'attention' ? (
            <Inbox surface={resolved} onOpenSession={openSession} onOpenTerminal={openTerminal} />
          ) : null}
          {place.tab === 'sessions' && !inSession && !inVoice && !inDrafts ? (
            <MobileSessions
              surface={resolved}
              onOpen={openSession}
              onOpenStarted={openStarted}
              onOpenVoice={connection?.connected === true ? openVoice : undefined}
              onOpenDrafts={openDrafts}
              onOpenComputers={openComputers}
              connected={connection?.connected ?? null}
              environmentId={connection?.environmentId ?? null}
            />
          ) : null}
          {inVoice ? <VoiceRoute surface={resolved} embedded /> : null}
          {inDrafts ? <KeptDrafts phone /> : null}
          {inSession && place.sessionId ? (
            <MobileSession
              sessionId={place.sessionId}
              grantId={place.grantId ?? null}
              initialPane={place.pane}
              startedHere={place.startedHere === true}
              onStartSpent={spendStart}
              surface={resolved}
              lifecycle={lifecycle}
              connected={connection?.connected ?? null}
              onOpenKept={openDrafts}
              onBack={() => {
                setPlace({ tab: 'sessions' })
              }}
            />
          ) : null}
          {place.tab === 'hosts' ? (
            <MobileHosts
              surface={resolved}
              connected={connection?.connected ?? null}
              environmentId={connection?.environmentId ?? null}
            />
          ) : null}
          {place.tab === 'account' ? <Account surface={resolved} channel={build.channel} /> : null}
        </PhoneBoundary>
      </main>

      <TabBar
        destinations={destinations}
        current={place.tab}
        surface={resolved}
        onChoose={(id) => {
          setPlace({ tab: id as Tab })
        }}
      />

      <MobileSettings
        open={settingsOpen}
        surface={resolved}
        onClose={() => {
          setSettings(false)
        }}
        onOpenComputers={openComputers}
        onOpenAccount={
          inAccount
            ? () => {
                setSettings(false)
              }
            : openAccount
        }
      />

      <Toast message={toast} onDismiss={dismissToast} leaves />
    </div>
  )
  return <ShellConnection.Provider value={held}>{shell}</ShellConnection.Provider>
}
