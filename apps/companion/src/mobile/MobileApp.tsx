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

import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from 'react'

import type { ActionRight } from '@kalareach/protocol'

import { ShellConnection } from '../app/rights'
import { useApp } from '../app/state'
import { BACK_LAYER, useBackItem } from '../components/back-stack'
import { Toast } from '../components/ui'
import { failureMessage, holdsFor, keyOfState, sameKey, type ConnectionState, type StillReaching } from '../host/port'
import { unreadAnswerOf, unreadLine, type UnreadAnswer } from '../model/connection-line'
import { rightsOf } from '../model/openings'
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
import { backName, backTarget, type Place, type SessionVisit, type Tab } from './model/back'
import { ask } from './model/call'
import type { View } from './session/view'
import { lostSinceOf } from './model/terminal-status'
import { useSessionStatus } from './model/session-status'
import { titleOf, whereNow } from './model/where'
import { Account } from './views/Account'
import type { OpenStarted, StartList } from './places/new-session'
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
import type { AgentVisit } from './needs-you/cards'
import { useSayNewWaiting } from './session/announce'
import { useKeyboardInset, useLifecycle } from './useLifecycle'
import { PHONE_SHOWS } from './hidden-features'
import { detectSurface, type Surface } from './platform'
import './mobile.css'

const TABS: readonly Tab[] = ['attention', 'sessions', 'hosts', 'account']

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
  if (sessionId) return { tab: 'sessions', sessionId, visitComputerKey: null }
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
  const { port, toast, dismissToast, rememberRights, confirmations, openings } = useApp()
  // Back and a tab change can replace the list while a Start request is out.
  const currentList = useRef<StartList | null>(null)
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
    readonly snapshot: ConnectionState | null
    readonly reason: string | null
    readonly reaching: StillReaching | null
    readonly rights: readonly ActionRight[] | null
    readonly paired: boolean
    /** When this phone first saw the host out of contact, on its own clock; null while it is in contact. */
    readonly lostSince: number | null
    // The host in use, where it answered and this application could not read the answer.
    readonly unread: UnreadAnswer | null
  } | null>(null)
  const lifecycle = useLifecycle(storage)
  useRebind(connection?.connected === true, lifecycle)
  const iosShell = useKeyboardInset()

  useLayoutEffect(() => {
    if (place.tab !== 'attention') confirmations.cancelFocus()
  }, [confirmations, place])

  // Review requests focus on a confirmation row. The phone keeps its own place,
  // so open Needs you for that request, without navigating on ordinary updates.
  useEffect(() => {
    let previous = confirmations.current().focusing
    return confirmations.subscribe(() => {
      const { focusing } = confirmations.current()
      if (focusing !== null && focusing !== previous) setPlace({ tab: 'attention' })
      previous = focusing
    })
  }, [confirmations])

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
          const unread = unreadAnswerOf(state)
          const at = Date.now()
          setConnection((was) => ({
            connected: state.connected,
            environmentId: state.environment_id,
            snapshot: state,
            reason: state.reason,
            reaching: state.still_reaching,
            rights: state.connected ? state.rights : null,
            paired: state.connected && state.paired,
            unread,
            lostSince: unread === null ? lostSinceOf(was, state.connected, at) : null
          }))
        },
        (failure) => {
          const at = Date.now()
          setConnection((was) => ({
            connected: false,
            environmentId: null,
            snapshot: null,
            reason: failureMessage(failure),
            reaching: null,
            rights: null,
            paired: false,
            unread: null,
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
      { id: 'attention', label: 'Needs you', glyph: <AttentionGlyph />, badge: waiting ?? undefined },
      { id: 'sessions', label: 'Sessions', glyph: <SessionsGlyph /> },
      { id: 'hosts', label: 'Computers', glyph: <HostsGlyph /> }
    ],
    [waiting]
  )

  // A session remembers where it was opened from, so its way back leads there: the inbox, the list.
  const openTerminal = useCallback((visit: SessionVisit) => {
    setPlace((current) => ({
      tab: 'sessions',
      ...visit,
      pane: 'terminal',
      from: { ...current, from: undefined }
    }))
  }, [])
  // Keep the reply with this visit. The list supplies its own captions.
  const openStarted = useCallback<OpenStarted>((sessionId, number, environmentId, differentFolder) => {
    const state = connection?.snapshot
    const started = state?.connected && state.host && environmentId && environmentId === state.environment_id &&
      typeof number === 'string' && /^[1-9][0-9]{0,19}$/.test(number) &&
      (number.length < 20 || number <= '18446744073709551615')
      ? { number, environmentId, key: keyOfState(state), differentFolder }
      : undefined
    setPlace({ tab: 'sessions', sessionId, visitComputerKey: null, started })
  }, [connection])
  const openSession = useCallback((visit: SessionVisit) => {
    setPlace((current) => ({
      tab: 'sessions',
      ...visit,
      from: { ...current, from: undefined }
    }))
  }, [])

  const inSession = place.tab === 'sessions' && place.sessionId !== undefined
  const main = useRef<HTMLElement>(null)
  const returnTo = useRef<{ origin: string; selector: string } | null>(null)
  const openAgent = ({ facts, sessionId, origin, pane }: AgentVisit) => {
    // The card's computer has been taken into use, so the visit names it; this computer reads the feed.
    const visitComputerKey = facts.entry.host.reference === null ? null : facts.computerKey
    if (pane === 'terminal') {
      returnTo.current = { origin, selector: '[data-open-terminal]' }
      openTerminal({ sessionId, visitComputerKey })
    } else {
      returnTo.current = { origin, selector: '.nu-chat' }
      openSession({
        sessionId,
        visitComputerKey,
        where: { title: facts.session, computer: facts.computer, application: null, folder: null, listedAt: null }
      })
    }
  }

  // Both Back paths remount the list. Never focus the next item that took the opener's place.
  useLayoutEffect(() => {
    if (!inSession) {
      const target = returnTo.current
      returnTo.current = null
      if (target !== null && place.tab === 'attention' && !place.settings && main.current !== null) {
        const card = [...main.current.querySelectorAll<HTMLElement>('[data-agent-origin]')]
          .find((element) => element.dataset.agentOrigin === target.origin)
        const fallback = main.current.querySelector<HTMLElement>('.m-filter[aria-pressed="true"]')
        const opener = card?.querySelector<HTMLElement>(target.selector) ?? fallback
        opener?.focus()
      }
    }
  }, [inSession, place])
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

  const { status, application, instanceAtRequest } = useSessionStatus(
    inSession ? place.sessionId : undefined,
    connection?.connected ?? null,
    connection?.environmentId ?? null,
    place.where?.listedAt ?? null
  )

  const started = place.started
  const currentStart = started && connection?.snapshot?.connected &&
    connection.environmentId === started.environmentId && holdsFor(started.key, connection.snapshot)
    ? started
    : null
  const origin = place.where?.titleOrigin
  const here = !origin || (connection?.snapshot?.connected && connection.rights?.includes('session.view') &&
    connection.environmentId === origin.environmentId && holdsFor(origin.key, connection.snapshot))
  const listedTitle = titleOf(here ? place.where : undefined)
  const sessionTitle = currentStart ? { number: currentStart.number }
    : origin?.pinned && here ? { pinned: listedTitle } : listedTitle
  // A session summary has no title. Recheck only the pin of the row that opened this visit.
  const changeNumber = useRef(0)
  const onViewChange = useCallback((next: View) => {
    const change = ++changeNumber.current
    const { sessionId, where } = place
    if (next !== 'semantic' || !where?.titleOrigin?.pinned || !sessionId || !here || document.hidden) return
    const state = port.connectionLatest()
    const opening = openings.get(sessionId)
    if (!state?.connected || state.contact.state !== 'in_contact' ||
        state.environment_id !== where.titleOrigin.environmentId || !sameKey(where.titleOrigin.key, keyOfState(state)) ||
        opening?.standing?.state !== 'open' || opening.grantId !== null || opening.standing.via === 'share' ||
        !rightsOf(opening, state.rights)?.includes('session.view')) return

    const original = where.titleOrigin
    void ask(() => port.sessionDescribe({ session_id: sessionId })).then(answer => {
      // A later switch, opening or connection publication retires this answer.
      if (change !== changeNumber.current || port.connectionLatest() !== state || openings.get(sessionId) !== opening ||
          answer.session_id !== sessionId) return
      // The source can change even if the words stay the same.
      const pinned = answer.source === 'pinned'
      const name = answer.title.trim()
      if (pinned && (!name || name === where.title)) return
      const titleOrigin = { ...original, pinned }
      setPlace(current => current.sessionId === sessionId && current.where === where
        ? { ...current, where: { ...where, title: name, titleOrigin } }
        : current)
    }).catch(() => undefined)
  }, [here, openings, place, port])
  const differentFolder = currentStart && connection?.snapshot && sameKey(currentStart.key, keyOfState(connection.snapshot))
    ? currentStart.differentFolder
    : null

  const shell = (
    <div ref={resolved === 'ios' ? iosShell : null} className="m-shell" data-surface={resolved}>
      {inSession && place.sessionId !== undefined ? (
        // A session has a bar of its own and no tab bar. It stands here, outside the screen's
        // boundary, so that Back and Settings stay when the screen throws.
        <SessionBar
          sessionId={place.sessionId}
          visitComputerKey={place.visitComputerKey}
          title={sessionTitle}
          backName={backName(backTarget(place), waiting)}
          waiting={waiting}
          surface={resolved}
          status={status}
          agent={status?.kind === 'working' || status?.kind === 'needs' ? (application ?? null) : null}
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

      <main ref={main} className="m-main" id="main" tabIndex={-1}>
        <PhoneBoundary form="place" placeKey={shownKey}>
          {place.tab === 'attention' ? (
            <Inbox
              surface={resolved}
              place={place}
              onVisitAgent={openAgent}
              onOpenSession={openSession}
              onOpenTerminal={openTerminal}
            />
          ) : null}
          {place.tab === 'sessions' && !inSession && !inVoice && !inDrafts ? (
            <MobileSessions
              currentList={currentList}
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
              onViewChange={origin?.pinned ? onViewChange : undefined}
              where={differentFolder === null ? whereNow(place.where, application) : { differentFolder }}
              instanceAtRequest={instanceAtRequest}
              surface={resolved}
              lifecycle={lifecycle}
              connected={connection?.connected ?? null}
              lostSince={connection?.lostSince ?? null}
              unreadHost={connection?.unread ? unreadLine(connection.unread) : null}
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
