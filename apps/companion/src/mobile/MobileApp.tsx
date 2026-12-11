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
import { BACK_LAYER, useBackItem } from '../components/back-stack'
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
import { SessionBar } from './components/SessionBar'
import { backName, backTarget, type Place, type Tab } from './model/back'
import { lostSinceOf } from './model/terminal-status'
import { titleOf, type Where } from './model/where'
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
import { useSayNewWaiting } from './session/announce'
import { useKeyboardInset, useLifecycle } from './useLifecycle'
import { PHONE_SHOWS } from './hidden-features'
import { detectSurface, type Surface } from './platform'
import './mobile.css'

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
    /** When this phone first saw the host out of contact, on its own clock; null while it is in contact. */
    readonly lostSince: number | null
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
          const at = Date.now()
          setConnection((was) => ({
            connected: state.connected,
            environmentId: state.environment_id,
            reason: state.reason,
            reaching: state.still_reaching,
            rights: state.connected ? state.rights : null,
            paired: state.connected && state.paired,
            lostSince: lostSinceOf(was, state.connected, at)
          }))
        },
        (failure) => {
          const at = Date.now()
          setConnection((was) => ({
            connected: false,
            environmentId: null,
            reason: failureMessage(failure),
            reaching: null,
            rights: null,
            paired: false,
            lostSince: lostSinceOf(was, false, at)
          }))
        }
      ),
    [port, rememberRights]
  )

  // What waits for the person, as the chip on Needs you counts it: the same reader, the same number.
  const waiting = useNeedsYouCount()
  // A new thing that waits for the person is said once, wherever the person is.
  useSayNewWaiting()
  const destinations = useMemo<readonly Destination[]>(
    () => [
      { id: 'attention', label: 'Needs you', glyph: <AttentionGlyph />, badge: waiting },
      { id: 'sessions', label: 'Sessions', glyph: <SessionsGlyph /> },
      { id: 'hosts', label: 'Computers', glyph: <HostsGlyph /> }
    ],
    [waiting]
  )

  // A session remembers where it was opened from, so its way back leads there: the inbox, the list.
  const openTerminal = useCallback((sessionId: string) => {
    setPlace((current) => ({
      tab: 'sessions',
      sessionId,
      pane: 'terminal',
      from: { ...current, from: undefined }
    }))
  }, [])
  // A start names no view: the session opens on the conversation. Only a start with no window of the
  // computer's own carries the mark, which the screen spends at the first press of an agent's start:
  // where a window opens, its program takes the input at its own attach, and the keyboard stays with
  // it until the person's press of the switch takes it. A caller that does not say that a window
  // stayed closed gets no mark.
  const openStarted = useCallback((sessionId: string, windowOpened = true) => {
    setPlace(
      windowOpened
        ? { tab: 'sessions', sessionId }
        : { tab: 'sessions', sessionId, startedHere: true }
    )
  }, [])
  // The session screen has spent the mark of its start: no place that comes back later carries it.
  const spendStart = useCallback(() => {
    setPlace(withoutStartMark)
  }, [])
  const openSession = useCallback((sessionId: string, grantId?: string | null, where?: Where) => {
    setPlace((current) => ({
      tab: 'sessions',
      sessionId,
      ...(grantId === undefined || grantId === null ? {} : { grantId }),
      ...(where === undefined ? {} : { where }),
      from: { ...current, from: undefined }
    }))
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

  // Android's system Back does what the bar's control does, so the two are one behaviour rather than
  // two. A place with a way back (a session, the voice screen, the kept drafts, the account page)
  // stands in the phone's stack of open surfaces as one item, under the sheets and the settings,
  // which stand there themselves: a Back closes what is on top first and leaves the place with the
  // next. The ways out that the application has of its own (the bar's control, the bottom bar) only
  // change the place, and the item goes with the way back. The account page gives back the screen it
  // was opened over, which is another place with a way back: the item stands again for that screen,
  // so that the next Back leaves it too.
  const withWayBack = inSession || inVoice || inDrafts || inAccount
  const comeBackTo = place.from
  useBackItem(
    BACK_LAYER.place,
    withWayBack,
    () => {
      if (inAccount) setPlace(comeBackTo ?? { tab: 'attention' })
      else setPlace(backTarget(place))
    },
    shownKey
  )

  const openSettings = useCallback(() => {
    setSettings(true)
  }, [setSettings])
  // The bar's way back, the screen's own and the system's all lead where the session was opened from.
  const leaveSession = useCallback(() => {
    setPlace(backTarget(place))
  }, [place])
  const openComputers = useCallback(() => {
    setPlace({ tab: 'hosts' })
  }, [])
  // The account page opens over the place the settings were opened on, and goes back to it.
  const openAccount = useCallback(() => {
    setPlace((current) => ({ tab: 'account', from: { ...current, settings: false } }))
  }, [])

  const held = useMemo(
    () => ({ rights: connection?.rights ?? null, paired: connection?.paired ?? false }),
    [connection]
  )
  // The book of what is shared with this phone is told where the connection stands from here, where
  // it is heard, and not from the screens that draw it, which come and go.
  useReachedHost(connection)

  const shell = (
    <div className="m-shell" data-surface={resolved}>
      {inSession && place.sessionId !== undefined ? (
        // A session has a bar of its own and no tab bar. It stands here, outside the screen's
        // boundary, so that Back and Settings stay when the screen throws.
        <SessionBar
          sessionId={place.sessionId}
          title={titleOf(place.where)}
          backName={backName(backTarget(place), waiting)}
          waiting={waiting}
          surface={resolved}
          connected={connection?.connected ?? null}
          onBack={leaveSession}
          onClosed={leaveSession}
          onSettings={openSettings}
        />
      ) : (
        <TopBar
          title={title}
          surface={resolved}
          connection={connection}
          onBack={
            inAccount
              ? () => {
                  setPlace(place.from ?? { tab: 'attention' })
                }
              : inVoice || inDrafts
                ? () => {
                    setPlace({ tab: 'sessions' })
                  }
                : undefined
          }
          backLabel={inAccount ? 'Back' : 'Back to sessions'}
          action={<SettingsButton surface={resolved} onPress={openSettings} />}
        />
      )}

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
              where={place.where}
              surface={resolved}
              lifecycle={lifecycle}
              connected={connection?.connected ?? null}
              lostSince={connection?.lostSince ?? null}
              onOpenKept={openDrafts}
              onBack={leaveSession}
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

      {inSession ? null : (
        <TabBar
          destinations={destinations}
          current={place.tab}
          surface={resolved}
          onChoose={(id) => {
            setPlace({ tab: id as Tab })
          }}
        />
      )}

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
