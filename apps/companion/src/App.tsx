/**
 * The shell: the navigation model, and whichever screen it is on.
 *
 * Hosts, Sessions and Attention are the navigation. Everything else is reached from one of them,
 * and settings are never a fourth destination: they open over whatever the person is doing.
 */

import {
  useCallback,
  useEffect,
  useMemo,
  useLayoutEffect,
  useReducer,
  useRef,
  useState,
  useSyncExternalStore,
  type ComponentProps,
  type ReactNode,
  type RefObject
} from 'react'

import type { ActionRight } from '@kalareach/protocol'

import { AccountPanel, useAccount } from './components/AccountPanel'
import { Brand, Button, INERT_SUPPORTED, Sheet, StatusLine, Toast, closeWithSheets, useModalSurface } from './components/ui'
import { isSigningIn, type AccountView } from './model/account'
import { lostLine, unreadAnswerOf, unreadLine, type UnreadAnswer } from './model/connection-line'
import { ShellConnection } from './app/rights'
import { useApp, type Place } from './app/state'
import { Attention } from './views/Attention'
import { ChangeSets } from './views/ChangeSets'
import { Devices } from './views/Devices'
import { Hosts, Sessions } from './views/Sessions'
import { Pairing } from './views/Pairing'
import { Plugins } from './views/Plugins'
import { Session } from './views/Session'
import { setupLinkFor, usePlatform } from './setup/platform'
import { Setup } from './setup/Setup'
import { KeptDrafts } from './views/KeptDrafts'
import { useRebind } from './app/drafts'
import { failureMessage, type ConnectionState, type HostLabel, type StillReaching } from './host/port'
import { inContactWords } from './app/connection-words'
import { useConfirmations } from './pairing/Confirmations'

const NAVIGATION: readonly { readonly place: Place; readonly label: string }[] = [
  { place: { view: 'attention' }, label: 'Attention' },
  { place: { view: 'sessions' }, label: 'Sessions' },
  { place: { view: 'hosts' }, label: 'Hosts' },
  { place: { view: 'devices' }, label: 'Devices' },
  { place: { view: 'changesets' }, label: 'Change sets' },
  { place: { view: 'plugins' }, label: 'Plugins' }
]

/**
 * The windows in which the sidebar does not stand beside the page but opens over it from one control
 * in the top bar. It is the query the style rules of the drawer are written for, in the same words:
 * the window changes form at one width, in the page and in its styles together.
 */
const NARROW = '(max-width: 720px)'

function isNarrow(): boolean {
  return window.matchMedia(NARROW).matches
}

/**
 * Whether the words in `ref` run past their box (one that bounds their height), and whether more of
 * them lie below what is shown. Both are read again when the box changes size, when the words
 * scroll and when `text` changes: the words that show, since a change to them can leave the box its
 * size and its scroll position as they were.
 */
function useClipped(ref: RefObject<HTMLElement | null>, text: string): { clipped: boolean; more: boolean } {
  const [state, setState] = useState({ clipped: false, more: false })
  useLayoutEffect(() => {
    const element = ref.current
    if (element === null) return
    const read = (): void => {
      const clipped = element.scrollHeight > element.clientHeight + 1
      const more = clipped && element.scrollTop + element.clientHeight < element.scrollHeight - 1
      setState((was) => (was.clipped === clipped && was.more === more ? was : { clipped, more }))
    }
    read()
    element.addEventListener('scroll', read, { passive: true })
    // Every web view the application runs in has the observer; the unit tests' document has not.
    const observer = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(read)
    observer?.observe(element)
    return () => {
      element.removeEventListener('scroll', read)
      observer?.disconnect()
    }
  }, [ref, text])
  return state
}

/** The types of `input` that take text and show a caret; the others (a box to tick, a range, a file) have none. */
const TEXT_TYPES: ReadonlySet<string> = new Set(['text', 'search', 'email', 'url', 'tel', 'password', 'number'])

/**
 * Tells the workspace how much of the top of the page its top bar lies over, as `--workspace-bar-room`.
 *
 * The bar is sticky in the narrow form, so a control that the engine brings to the top of the window
 * would come to rest under it. The bar's height is the platform's to decide (its type, its text size
 * and whether the words stand beside the control or under it), so it is measured, as it changes too.
 * What takes focus in a view keeps that room above itself. In the wide form the bar scrolls away with
 * the page and lies over nothing, so no room is held there. The property is removed when the form
 * changes and when the bar goes.
 */
function useRoomUnderTopBar(bar: RefObject<HTMLElement | null>, narrow: boolean): void {
  useLayoutEffect(() => {
    const element = bar.current
    const workspace = element?.parentElement ?? null
    if (!narrow || element === null || workspace === null) return
    let written: number | null = null
    const measure = () => {
      const room = element.getBoundingClientRect().height
      if (room === written) return
      written = room
      workspace.style.setProperty('--workspace-bar-room', `${String(room)}px`)
    }
    measure()
    // Every web view the application runs in has the observer; the unit tests' document has not.
    const watching = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(measure)
    // The measure takes the bar's whole box (its padding and its line too), so that is the box that is watched.
    watching?.observe(element, { box: 'border-box' })
    return () => {
      watching?.disconnect()
      workspace.style.removeProperty('--workspace-bar-room')
    }
  }, [bar, narrow])
}

/**
 * Whether a text field lies where its scroll margins keep clear: inside the window with the room its
 * margins hold above it (the bar's and the ring) and below it (the ring), and inside what each pane
 * that scrolls inside the page and holds it shows of itself, with the room below it round it. A pane
 * cuts what lies in it at its own edge whatever the window shows, and the room above a field in a pane
 * is the page's, the bar's height among it, which a pane clear of the bar has no need of, so only the
 * ring counts there.
 */
function liesInItsRoom(field: HTMLElement): boolean {
  const style = getComputedStyle(field)
  const box = field.getBoundingClientRect()
  const ring = Number.parseFloat(style.scrollMarginBottom)
  if (box.top < Number.parseFloat(style.scrollMarginTop) || box.bottom > window.innerHeight - ring) return false
  for (let up = field.parentElement; up !== null && up !== document.body; up = up.parentElement) {
    const overflow = getComputedStyle(up).overflowY
    if (overflow !== 'auto' && overflow !== 'scroll') continue
    const top = up.getBoundingClientRect().top + up.clientTop
    if (box.top - ring < top || box.bottom + ring > top + up.clientHeight) return false
  }
  return true
}

/**
 * Brings a text field that the keyboard reached to where its scroll margins say, in the narrow form
 * and the wide one alike.
 *
 * WebKit brings a text field it focuses into view by the field's caret and not by its box, so it
 * knows nothing of the field's scroll margin and can leave the field under the bar, past the foot of
 * the window or across the edge of a pane. A frame later a field that the keyboard reached is brought
 * where its margins say, and only if it lies outside what they keep clear (`liesInItsRoom`): one
 * clear of the window's and every pane's edges stays where it is, whatever pane holds it. A field that
 * a pointer pressed is where the person pressed it, which includes the terminal's own field, that a
 * click focuses with a request not to scroll; and the focus that comes back to a field with its window
 * was not asked for. Neither moves.
 */
function useTextFieldInRoom(bar: RefObject<HTMLElement | null>): void {
  useLayoutEffect(() => {
    const workspace = bar.current?.parentElement ?? null
    if (workspace === null) return
    let regained = false
    let waiting = 0
    const windowRegained = (): void => {
      regained = true
      requestAnimationFrame(() => {
        regained = false
      })
    }
    const placeField = (event: FocusEvent): void => {
      const field = event.target
      const takesText =
        field instanceof HTMLTextAreaElement || (field instanceof HTMLInputElement && TEXT_TYPES.has(field.type))
      if (!takesText || regained || document.documentElement.dataset.input !== 'keyboard') return
      cancelAnimationFrame(waiting)
      waiting = requestAnimationFrame(() => {
        if (document.activeElement !== field) return
        if (!liesInItsRoom(field)) field.scrollIntoView({ block: 'nearest' })
      })
    }
    window.addEventListener('focus', windowRegained)
    workspace.addEventListener('focusin', placeField)
    return () => {
      cancelAnimationFrame(waiting)
      window.removeEventListener('focus', windowRegained)
      workspace.removeEventListener('focusin', placeField)
    }
  }, [bar])
}

/** The element that had the focus as the window changed form, and the form that the change led to. */
interface HeldAtChange {
  readonly control: Element | null
  readonly narrow: boolean
}

/**
 * The element that held the focus as the window changed form to `narrow`, read now. A record of the
 * other form names none. While the focus is on no control the record's element holds it; when the
 * focus is on a control, the person put it there since, that control is where they are, and the
 * record is let go. The telling and the drawing of the new form both read the record by this rule,
 * so that whichever comes first leaves the focus where the person is.
 */
function heldBy(record: HeldAtChange | null, narrow: boolean): Element | null {
  if (record === null || record.narrow !== narrow) return null
  const active = document.activeElement
  return active === null || active === document.body ? record.control : active
}

/**
 * Whether the window is narrow now, and again each time it becomes or stops being so, and how many
 * times the page has been told of a change of form. The element that has the focus when the window
 * changes form is kept in `held`, with the form that the change leads to: the change is told before
 * the page is drawn again, while the controls the new form takes away are still there. An engine
 * that draws the new form first has taken the focus off a control that the form hides, and `held` is
 * that one. The record holds a form, not the identity of a change: a later change to that form keeps
 * it while the focus is on the body or on nothing, whichever change made it, and a focus that rests
 * on a control replaces it, for that is where the person is.
 *
 * The page may be drawn again between the engine's answer and the telling, for a reason of its own,
 * and then it has the new form when it is told: what it reads as the form is already that, and the
 * telling alone does not draw it again. The count moves with each telling that changes the form, so
 * the page is drawn again and what reads the record runs, whichever came first, the drawing or the
 * telling. A telling of the form that the page was last told of draws nothing again and moves no
 * count. The record is read by one rule at the draw and at the telling (`heldBy`): a focus that has
 * gone to a control since the engine took it off one is where the person is, and stays. A page drawn
 * wide before it is told has removed "Menu" or "Close menu" before the telling can name it, and an
 * engine may say nothing as a control that has the focus goes, so each of the two writes itself into
 * the record as it goes. The schedules in which the engine never tells of a change have no case; two
 * are these. In the first, a record is never told of: it stays until a change to its form finds the
 * focus on the body, and the record then moves the focus. In the second, the window widens and
 * narrows again before the engine tells of the widening: the page drew its wide form first and gave
 * the focus to the item, the engine then hides the sidebar and takes the focus off the item, and
 * `blurred` writes nothing, for the query answers the form that the page was last told of; the next
 * draw finds no record, and the focus stays on the body.
 */
function useNarrow(held: { current: HeldAtChange | null }): { narrow: boolean; told: number } {
  const [told, tell] = useReducer((count: number) => count + 1, 0)
  const subscribe = useCallback(
    (notify: () => void): (() => void) => {
      const query = window.matchMedia(NARROW)
      let form = query.matches
      // An engine may draw the new form before it tells of the change, and by then it has taken the
      // focus off a control that the new form hides and given it to no other: that control is the
      // one that held it. A focus that went to another control was moved, not lost, and is not kept.
      // A focus that left for no control does not say why: a press on a part that takes no focus, or a
      // window that lost the focus, leaves it the same way, and is kept the same way.
      const blurred = (event: FocusEvent): void => {
        if (query.matches !== form && event.relatedTarget === null && event.target instanceof Element) {
          held.current = { control: event.target, narrow: query.matches }
        }
      }
      const changed = (): void => {
        const turned = query.matches !== form
        form = query.matches
        held.current = { control: heldBy(held.current, form) ?? document.activeElement, narrow: form }
        if (turned) tell()
        notify()
      }
      document.addEventListener('focusout', blurred, true)
      query.addEventListener('change', changed)
      return () => {
        document.removeEventListener('focusout', blurred, true)
        query.removeEventListener('change', changed)
      }
    },
    [held]
  )
  const narrow = useSyncExternalStore(subscribe, isNarrow, () => false)
  return { narrow, told }
}

/**
 * "Menu" and "Close menu", the controls that only the narrow form has. A page drawn wide before it is
 * told of the change removes the one that has the focus before the telling can name it, and an engine
 * may say nothing as a control that has the focus goes. So the control says, as it goes and while it
 * is still in the page, that it had the focus, and the page hands the focus on from there. It speaks
 * only when the window is wide: no other form takes it away. A development build also runs the
 * clean-up as the control mounts, when the window is narrow and "Menu" may already have the focus;
 * the check keeps that run from writing a record, which the next widening would read as a focus that
 * "Menu" still had. A unit case draws the page under `StrictMode` to hold the check.
 */
function MenuControl({
  kind,
  wentWithFocus,
  ...rest
}: {
  readonly kind: 'open' | 'close'
  readonly wentWithFocus: (control: HTMLElement) => void
} & ComponentProps<typeof Button>): ReactNode {
  useLayoutEffect(
    () => () => {
      const active = document.activeElement
      if (!isNarrow() && active instanceof HTMLElement && active.dataset.menuControl === kind) wentWithFocus(active)
    },
    [kind, wentWithFocus]
  )
  return <Button data-menu-control={kind} {...rest} />
}

/**
 * What the toast says when the host withdrew the connection and the application replaced it. A
 * request refused on the old connection was answered with a failure just before, and a request in
 * flight when the host withdrew it has an outcome nobody knows, so the person is told to check and
 * nothing is sent a second time for them.
 */
const CONNECTION_REPLACED =
  'The connection to this computer was replaced. Check anything that just failed.'

/** The application. */
export function App(): ReactNode {
  const { place, go, toast, dismissToast, port, say, rememberRights } = useApp()
  const confirmations = useConfirmations()
  const waiting = confirmations?.requests.length ?? 0
  // Where the connection stands, as its first answer or a change since said it: null until then,
  // so the bar claims neither contact nor its loss before anything has answered.
  const [connection, setConnection] = useState<{
    readonly connected: boolean
    readonly reason: string | null
    readonly reaching: StillReaching | null
    readonly rights: readonly ActionRight[] | null
    readonly paired: boolean
    // The host in use, which names the host in the bar's words while the connection is live.
    readonly host: HostLabel | null
    // The host in use, where it answered and this application could not read the answer.
    readonly unread: UnreadAnswer | null
  } | null>(null)
  // The connection's latest state whole, which the inbox draws its row of contact from.
  const [latest, setLatest] = useState<ConnectionState | null>(null)
  const account = useAccount(port)
  // What the setup link is called depends on the platform, which only the host's own reading says.
  const platform = usePlatform(port)
  const [accountOpen, setAccountOpen] = useState(false)
  // Drafts the application was started or disconnected with are bound to their conversations again
  // once the host says where those stand.
  useRebind(connection?.connected === true)

  // A sign-in carries on while the sheet is closed. When it finishes then, the toast says so.
  const lastAccount = useRef<AccountView | null>(null)
  useEffect(() => {
    const before = lastAccount.current
    lastAccount.current = account.view
    if (accountOpen || !before || !isSigningIn(before)) return
    if (account.view?.state === 'signed_in') {
      say(account.view.email === null ? 'Signed in.' : `Signed in as ${account.view.email}.`)
    }
  }, [account.view, accountOpen, say])

  // How many replacements the last state counted: none until a state has been taken in, so the
  // count the page starts with is not a replacement it saw.
  const replacements = useRef<number | null>(null)

  // The port's feed gives the latest state once it has one and then each change, once and in order.
  useEffect(
    () =>
      port.watchConnection(
        (state) => {
          if (replacements.current !== null && state.replaced > replacements.current) {
            say(CONNECTION_REPLACED, 'pending')
          }
          replacements.current = Math.max(replacements.current ?? 0, state.replaced)
          setLatest(state)
          if (state.connected && state.rights !== null) rememberRights(state.rights)
          setConnection({
            connected: state.connected,
            reason: state.reason,
            reaching: state.still_reaching,
            rights: state.connected ? state.rights : null,
            paired: state.connected && state.paired,
            host: state.host,
            unread: unreadAnswerOf(state)
          })
        },
        // A failure to answer is itself an answer: the window says it is not connected, and why.
        (failure) => {
          setConnection({
            connected: false,
            reason: failureMessage(failure),
            reaching: null,
            rights: null,
            paired: false,
            host: null,
            unread: null
          })
        }
      ),
    [port, rememberRights, say]
  )

  // The last input device decides whether anything animates. A keyboard-driven change is instant;
  // a pointer-driven one gets its transition back.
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

  const held = useMemo(
    () => ({ rights: connection?.rights ?? null, paired: connection?.paired ?? false }),
    [connection]
  )

  // Below the sidebar's width it is a drawer, which one control in the top bar opens. While it is
  // open the page behind takes no focus and no scroll, and the drawer closes by Escape, by a press
  // outside it, by its own control or by a choice. Where the focus goes then is decided by how it
  // closed: back to the control that opened it, or onto the page that was chosen.
  const words = useRef<HTMLSpanElement | null>(null)
  // What the top bar says of the connection, worked out once: the line shows it, and the box that
  // clips it is read again whenever it changes, since a host's name can make it longer while the box
  // keeps its size and nothing scrolls.
  const connectionWords =
    connection === null
      ? 'Checking the connection…'
      : connection.connected
        ? inContactWords(connection.paired, connection.host)
        : connection.unread !== null
          ? unreadLine(connection.unread)
          : lostLine(connection).words
  const { clipped, more } = useClipped(words, connectionWords)
  const heldAtChange = useRef<HeldAtChange | null>(null)
  const { narrow, told } = useNarrow(heldAtChange)
  // The wide form is the one that a control of the narrow form goes with.
  const wentWithFocus = useCallback((control: HTMLElement) => {
    heldAtChange.current = { control, narrow: false }
  }, [])
  const topBar = useRef<HTMLElement | null>(null)
  useRoomUnderTopBar(topBar, narrow)
  useTextFieldInRoom(topBar)
  const [wasNarrow, setWasNarrow] = useState(narrow)
  const [navigationOpen, setNavigationOpen] = useState(false)
  // Motion answers a person's own act. The drawer goes out by a transition only once a person has
  // opened it in this form; a window that changes form puts the sidebar in its place without one.
  // Where the web view has no `inert`, the closed drawer is out of reach only by being hidden, and
  // a drawer that is still going out is not: there it leaves at once, with no exit.
  const [navigationUsed, setNavigationUsed] = useState(false)
  // A window widened past the drawer's width while it was open leaves the sidebar where it stands,
  // and one narrowed again meets the drawer closed, and not yet used.
  if (wasNarrow !== narrow) {
    setWasNarrow(narrow)
    if (!narrow) {
      setNavigationOpen(false)
      setNavigationUsed(false)
    }
  }
  const open = narrow && navigationOpen
  const sidebar = useRef<HTMLElement | null>(null)
  const workspace = useRef<HTMLDivElement | null>(null)
  const skipLink = useRef<HTMLAnchorElement | null>(null)
  const menu = useRef<HTMLButtonElement | null>(null)
  const page = useRef<HTMLElement | null>(null)
  const focusAfter = useRef<HTMLElement | null>(null)
  const openNavigation = useCallback(() => {
    focusAfter.current = menu.current
    setNavigationOpen(true)
    setNavigationUsed(true)
  }, [])
  const closeNavigation = useCallback((returnTo: 'menu' | 'page') => {
    focusAfter.current = returnTo === 'menu' ? menu.current : page.current
    setNavigationOpen(false)
  }, [])
  const closeToMenu = useCallback(() => {
    closeNavigation('menu')
  }, [closeNavigation])
  // The destination that is shown has the focus as the drawer opens, so a person sees where they are.
  const firstStop = useCallback(
    () =>
      sidebar.current?.querySelector<HTMLElement>('[aria-current="page"]') ??
      sidebar.current?.querySelector<HTMLElement>('.nav-item') ??
      null,
    []
  )
  // A window that changes form takes some controls away. Narrowed, the sidebar becomes the closed
  // drawer, and a control of it that had the focus hands it to "Menu", the control that now stands for
  // the sidebar; the drawer does not open, for a resize is not an act that it answers. Widened,
  // "Menu" and "Close menu" go, and when one of them had the focus it goes to the item of the
  // destination that is shown, where the sidebar now stands. The record is read against the form
  // that is drawn, by the rule that the telling reads it by, and it is read again when the page is
  // told of a change: a page that was drawn in the new form before it was told has a record to read
  // at the draw only if the focus had left a control for no other by then, or if "Menu" or "Close
  // menu" had it as it went, and has one when told. A focus that the person put on a control since
  // the record was written is where they are, and is not moved.
  useLayoutEffect(() => {
    const record = heldAtChange.current
    heldAtChange.current = null
    const held = heldBy(record, narrow)
    if (!(held instanceof HTMLElement)) return
    if (narrow) {
      if (sidebar.current?.contains(held) === true) menu.current?.focus()
      return
    }
    if (!held.hasAttribute('data-menu-control')) return
    const item = firstStop()
    focusAfter.current = item
    item?.focus()
  }, [narrow, told, firstStop])
  // Where the focus goes as Account closes when the control that led there is gone: to "Menu" in the
  // window's narrow form, and in the wide one, which has no "Menu", to the shown destination's item.
  const whenMenuIsGone = useCallback(() => menu.current ?? firstStop(), [firstStop])
  useModalSurface(sidebar, open, closeToMenu, {
    firstStop,
    returnTo: focusAfter,
    inactive: [workspace, skipLink],
    still: true
  })
  // An action that takes the person to another view closes what is over the page, as it closes the
  // sheets, and the page is where the focus goes.
  useEffect(() => {
    if (!open) return
    return closeWithSheets(() => {
      closeNavigation('page')
    })
  }, [open, closeNavigation])
  // A choice in the drawer closes it and leaves the focus on the page that was chosen.
  const chose = (): void => {
    if (narrow) closeNavigation('page')
  }

  const shell = (
    <div className="app-shell">
      <a className="skip-link" href="#main" ref={skipLink}>
        Skip to content
      </a>
      <aside
        id="workspace-navigation"
        className="sidebar"
        aria-label="Workspace navigation"
        ref={sidebar}
        data-open={narrow ? String(open) : undefined}
        data-used={narrow ? String(navigationUsed && INERT_SUPPORTED) : undefined}
        inert={narrow && !open}
      >
        {narrow ? (
          <div className="drawer-head">
            <MenuControl kind="close" wentWithFocus={wentWithFocus} onClick={closeToMenu}>
              Close menu
            </MenuControl>
            <Brand />
          </div>
        ) : (
          <Brand />
        )}
        <nav className="nav-group">
          <p className="eyebrow">Workspace</p>
          {NAVIGATION.map((item) => (
            <button
              key={item.label}
              type="button"
              className="nav-item"
              aria-current={item.place.view === place.view ? 'page' : undefined}
              onClick={() => {
                go(item.place)
                chose()
              }}
            >
              {item.label}
              {item.place.view === 'attention' && waiting > 0 ? (
                <span className="count" aria-label={`${waiting} waiting for confirmation`}>
                  {waiting}
                </span>
              ) : null}
            </button>
          ))}
        </nav>
        <div className="sidebar-bottom">
          <button
            type="button"
            className="nav-item"
            aria-current={place.view === 'pairing' ? 'page' : undefined}
            onClick={() => {
              go({ view: 'pairing' })
              chose()
            }}
          >
            Pair with a host
          </button>
          <button
            type="button"
            className="nav-item"
            aria-current={place.view === 'setup' ? 'page' : undefined}
            onClick={() => {
              go({ view: 'setup' })
              chose()
            }}
          >
            {setupLinkFor(platform)}
          </button>
          <button
            type="button"
            className="nav-item nav-item-account"
            aria-haspopup="dialog"
            onClick={() => {
              setAccountOpen(true)
              // The sheet that opens is the Account sheet's: the focus waits on the control that
              // led here, which is where closing Account returns it.
              if (narrow) closeNavigation('menu')
            }}
          >
            <span className="nav-item-lines">
              <span>Account</span>
              <AccountDetail view={account.view} />
            </span>
          </button>
        </div>
      </aside>
      {narrow ? (
        <div
          className="scrim drawer-scrim"
          data-open={String(open)}
          data-testid="drawer-scrim"
          role="presentation"
          onClick={closeToMenu}
        />
      ) : null}

      <div className="workspace" ref={workspace}>
        <header className="topbar" ref={topBar}>
          <span className="row">
            {narrow ? (
              <MenuControl
                ref={menu}
                kind="open"
                wentWithFocus={wentWithFocus}
                aria-expanded={open}
                aria-controls="workspace-navigation"
                onClick={openNavigation}
              >
                Menu
              </MenuControl>
            ) : null}
            <span
              className="connection"
              ref={words}
              data-more={clipped ? String(more) : undefined}
              {...(clipped ? { tabIndex: 0, role: 'group', 'aria-label': 'Connection status' } : {})}
            >
              {connection === null ? (
                connectionWords
              ) : (
                // A host that answered and could not be read is there: its dot is the one of a host in contact.
                <StatusLine connected={connection.connected || connection.unread !== null}>{connectionWords}</StatusLine>
              )}
            </span>
          </span>
        </header>

        <main id="main" tabIndex={-1} ref={page}>
          {place.view === 'attention' ? <Attention latest={latest} /> : null}
          {place.view === 'sessions' ? <Sessions /> : null}
          {place.view === 'hosts' ? <Hosts /> : null}
          {place.view === 'devices' ? <Devices /> : null}
          {place.view === 'changesets' ? <ChangeSets /> : null}
          {place.view === 'plugins' ? <Plugins /> : null}
          {place.view === 'pairing' ? <Pairing /> : null}
          {place.view === 'setup' ? <Setup /> : null}
          {place.view === 'drafts' ? (
            <KeptDrafts
              onBack={() => {
                go({ view: 'sessions' })
              }}
            />
          ) : null}
          {place.view === 'session' ? (
            <Session sessionId={place.sessionId} pane={place.pane} />
          ) : null}
        </main>

        <footer className="statusbar">
          <span>Sessions stay on your hosts</span>
        </footer>
      </div>

      <Sheet
        open={accountOpen}
        title="Account"
        description="Sessions keep running while this is open."
        closeLabel="Close the account panel"
        focusWhenGone={whenMenuIsGone}
        onClose={() => {
          setAccountOpen(false)
        }}
      >
        <AccountPanel account={account} port={port} surface="desktop" />
      </Sheet>

      <Toast message={toast} onDismiss={dismissToast} />
    </div>
  )
  return <ShellConnection.Provider value={held}>{shell}</ShellConnection.Provider>
}

/** The Account item's second line: signing in, or who is signed in. */
function AccountDetail({ view }: { readonly view: AccountView | null }): ReactNode {
  if (view && isSigningIn(view)) return <span className="nav-item-detail">Signing in…</span>
  if (view?.state === 'signed_in' && view.email !== null) {
    return <span className="nav-item-detail">{view.email}</span>
  }
  return null
}
