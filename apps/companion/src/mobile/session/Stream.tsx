/**
 * The conversation as the phone draws it: what the agent has said, one row for each entry of the
 * host's log, under the pane that scrolls them. The pane, its scroll position and its link hooks
 * belong to the session's screen; this draws what is inside it.
 *
 * Every host row is one `.m-node` and the rows are siblings, so the links that lie across two
 * neighbours still find each other. Nothing here moves or fades: the stream's own rule stops every
 * transition and animation under it.
 */

import {
  Fragment,
  memo,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
  type RefObject
} from 'react'

import { useApp } from '../../app/state'
import { Sheet } from '../../components/ui'
import type { ConversationItem } from '../../model/conversation'
import { renderMarkdown, type MarkdownContext } from '../../markdown/render'
import {
  buildStream,
  earlierOf,
  phaseWords,
  showEarlier,
  type Aim,
  type HostRow,
  type OwnRow,
  type OwnSend,
  type Row
} from '../model/stream'
import type { Keeper } from './stream-keeper'
import { useImages, type Images } from './use-images'
import { useReaderPlace } from './use-place'
import './stream.css'

/** What the image maps hold for a text with no image in it: nothing, and the same nothing each time. */
const NO_IMAGES: ReadonlyMap<string, string> = new Map()

/**
 * The words of an entry as Markdown. They are drawn again only where the text changes, or where the image maps do and
 * the text holds an image: the renderer reads the maps for an image and for nothing else, and every image is written
 * with `![`. A row that is drawn again for another reason (a key typed in the composer, a row opened elsewhere) keeps
 * the elements it had instead of reading the text once more.
 */
function Markdown({
  text,
  openLink,
  images
}: {
  readonly text: string
  readonly openLink: (url: string) => void
  readonly images: Images
}): ReactNode {
  const { importImage } = images
  const pictured = text.includes('![')
  const urls = pictured ? images.urls : NO_IMAGES
  const failures = pictured ? images.failures : NO_IMAGES
  return useMemo(
    () => {
      // What the renderer needs of the stream: a link opens through the host, an image is imported only when asked for.
      const context: MarkdownContext = { openLink, importImage, importedImages: urls, importFailures: failures }
      return renderMarkdown(text, context)
    },
    [text, openLink, importImage, urls, failures]
  )
}

/** What a row gives the sheet: the words of the entry it shows, as they are when the person asks for all of them. */
interface Held {
  /** The entry's identity in the stream: the host's row, or the send of this device. */
  readonly id: string
  readonly title: string
  /** What the words are: a message, the agent's or the person's, or the output of a tool or of another entry. */
  readonly kind: 'message' | 'output'
  readonly text: string
  readonly markdown: boolean
  readonly omitted: number
}

/** What shuts the sheet of each kind: one fixed label for the kind, whatever the title says. */
const CLOSE_LABEL: Readonly<Record<Held['kind'], string>> = {
  message: 'Close this message',
  output: 'Close this output'
}

/**
 * The copy of one entry's words that the sheet holds. It stays a copy: a later revision of the entry
 * changes the row and not the sheet. It carries the opening it was taken under, and ends with that opening
 * and with the entry.
 */
interface Snapshot extends Held {
  readonly opening: string
}

/** What the conversation holds, and what stands about it that a row cannot say. */
export function Stream({
  items,
  caption,
  notes,
  panel,
  launcher = null,
  foot,
  emptyWords,
  openLink,
  session,
  opening,
  over,
  keeper,
  sends,
  aim,
  earlierRun
}: {
  readonly items: readonly ConversationItem[]
  /** What this device sent to the session from here. */
  readonly sends: readonly OwnSend[]
  /** The conversation the session is in now, for telling a send that went to an earlier one. */
  readonly aim: Aim | null
  /** Whether this run began after an earlier one, so that the earlier run's sends are not all here. */
  readonly earlierRun: boolean
  /** Where the session is, in one line, or null where the route named nothing. */
  readonly caption: string | null
  /** What the conversation does not show, said above what it does. */
  readonly notes: readonly string[]
  /** The pictures the host lists for the session, or nothing. */
  readonly panel: ReactNode
  /** What stands under the history, whatever it holds: the palette of agent starts where no agent runs, or nothing. */
  readonly foot: ReactNode
  readonly launcher?: 'ready' | 'blocked' | null
  /** What an empty conversation says, or null where something else already says why it is empty. */
  readonly emptyWords: string | null
  readonly openLink: (url: string) => void
  /** The session that is shown. */
  readonly session: string
  /** The screen's opening of the session, or the empty string before it has one: what the stream holds of it ends with it. */
  readonly opening: string
  /** Whether the opening has ended or been refused, so that nothing more may be sent and what a sheet holds is not kept. */
  readonly over: boolean
  readonly keeper: Keeper
}): ReactNode {
  const { port } = useApp()
  const images = useImages(port, opening)
  const { view, setView } = keeper
  const stream = useMemo(() => buildStream(items, sends, view, aim), [items, sends, view, aim])
  const root = useRef<HTMLDivElement | null>(null)
  const scroller = useRef<HTMLElement | null>(null)
  useLayoutEffect(() => {
    scroller.current = root.current?.closest<HTMLElement>('.m-pane') ?? null
  }, [])
  const opener = useRef<HTMLElement | null>(null)
  const [snapshot, setSnapshot] = useState<Snapshot | null>(null)
  const [sheetOpen, setSheetOpen] = useState(false)
  // What the opening stands for: its token, and whether it still lets the person read. Each of its changes ends a copy.
  const standing = `${opening}|${over ? 'over' : 'open'}`
  // Every entry that the stream holds, drawn or not: the host's rows of the log and the sends of this device.
  const holds = useMemo(() => new Set([...stream.ids, ...sends.map((send) => send.localId)]), [stream.ids, sends])
  // The copy is the sheet's only while the entry it was taken from is held and the opening it was taken under stands.
  const copy = snapshot !== null && snapshot.opening === standing && holds.has(snapshot.id) ? snapshot : null
  // A copy that has ended is cleared in the render that finds it so, never drawn once more, and its sheet closes.
  if (snapshot !== null && copy === null) {
    setSnapshot(null)
    setSheetOpen(false)
  }
  // Whether the sheet is wanted open, read by the cleanup of its words when the sheet has gone.
  const sheetWanted = useRef(false)
  useEffect(() => {
    sheetWanted.current = sheetOpen && copy !== null
  })
  // The sheet has gone after a close: the copy goes with it, so that no later sheet can show it.
  const sheetGone = useCallback(() => {
    if (!sheetWanted.current) setSnapshot(null)
  }, [])
  // The first message moves the launcher below the history. Keep its visit and open review.
  const launcherFoot = <Fragment key="launcher">{foot}</Fragment>
  const startsFirst = launcher !== null && stream.rows.length === 0
  const first = stream.rows[0]?.id ?? ''
  const last = stream.rows.at(-1)?.id ?? ''
  const { fresh, toEnd, hold } = useReaderPlace({
    root,
    keeper,
    ids: stream.ids,
    messages: stream.messages,
    sendCount: sends.length,
    keepTop: startsFirst && launcher === 'ready',
    commandScope: aim && JSON.stringify([opening, aim.applicationInstanceId, aim.agentBindingRevision]),
    rowsKey: `${String(stream.rows.length)}|${first}|${last}`,
    scope: opening === '' ? session : opening
  })
  // The person's own message fades in once, when it is made, for a press or a touch and never for a key: whether the
  // last input was a key is read as the rows change, not while drawing.
  const typed = useRef(false)
  useLayoutEffect(() => {
    const key = () => {
      typed.current = true
    }
    const pointer = () => {
      typed.current = false
    }
    document.addEventListener('keydown', key, true)
    document.addEventListener('pointerdown', pointer, true)
    return () => {
      document.removeEventListener('keydown', key, true)
      document.removeEventListener('pointerdown', pointer, true)
    }
  }, [])
  const seen = useRef<Set<string> | null>(null)
  const [fading, setFading] = useState<ReadonlySet<string>>(new Set())
  useLayoutEffect(() => {
    const own = stream.rows.flatMap((row) => (row.kind === 'own' ? [row.id] : []))
    const known = seen.current
    // Every send of this device counts as seen, drawn or not: an older send that 'Show earlier' brings into the window
    // has not just been made, and does not fade in.
    seen.current = new Set([...(known ?? []), ...sends.map((send) => send.localId)])
    if (known === null) return
    const added = own.filter((id) => !known.has(id))
    if (added.length > 0 && !typed.current) setFading((current) => new Set([...current, ...added]))
  }, [stream.rows, sends])
  // The last press of 'Show earlier' takes the control away. The focus it had goes to what the press brought in: the line
  // that says why there are no more, or else the first row, which takes the focus by script and no key reaches.
  const limitLine = useRef<HTMLParagraphElement | null>(null)
  const focusAfterLast = useRef(false)
  useLayoutEffect(() => {
    if (!focusAfterLast.current || stream.earlier === 'more') return
    focusAfterLast.current = false
    const mark = limitLine.current ?? root.current?.querySelector<HTMLElement>('[data-row]') ?? null
    if (mark === null) return
    if (!mark.hasAttribute('tabindex')) mark.setAttribute('tabindex', '-1')
    mark.focus({ preventScroll: true })
  }, [stream.earlier])
  const control = useRef<HTMLButtonElement | null>(null)
  const showsNew = fresh > 0
  useLayoutEffect(() => {
    if (showsNew && !typed.current) control.current?.setAttribute('data-fade', '')
  }, [showsNew])
  // What the person opens or shuts holds their place first: the row grows or shrinks under them, and the end does not
  // pull the view away from what they asked to read. The keeper that the rows get changes only where the keeper does, so
  // that a row is not drawn again for a render that changed nothing of it; `hold` is read when it is called.
  const holding = useRef(hold)
  useLayoutEffect(() => {
    holding.current = hold
  })
  const kept: Keeper = useMemo(
    () => ({
      ...keeper,
      toggle: (key) => {
        holding.current()
        keeper.toggle(key)
      }
    }),
    [keeper]
  )
  const showAll = useCallback(
    (from: HTMLElement, words: Held) => {
      opener.current = from
      setSnapshot({ ...words, opening: standing })
      setSheetOpen(true)
    },
    [standing]
  )
  const faded = useCallback((id: string) => {
    setFading((current) => {
      const next = new Set(current)
      next.delete(id)
      return next
    })
  }, [])
  return (
    <>
      <div className="m-stream" data-launcher={startsFirst || undefined} data-testid="mobile-conversation" ref={root}>
        {startsFirst ? launcherFoot : null}
        {caption === null ? null : <p className="m-caption">{caption}</p>}
        {earlierRun ? (
          <p className="m-caption" data-testid="restart-line">
            Messages that you sent before the app was closed are shown only while they are not yet settled.
          </p>
        ) : null}
        {panel}
        {notes.length > 0 ? (
          <ul className="m-notes" data-testid="history-notes">
            {notes.map((note) => (
              <li key={note}>{note}</li>
            ))}
          </ul>
        ) : null}
        {stream.earlier === 'more' ? (
          <button
            type="button"
            className="m-earlier-button"
            onClick={(event) => {
              focusAfterLast.current =
                document.activeElement === event.currentTarget && earlierOf(stream.ids, showEarlier(stream.ids, view)) !== 'more'
              hold()
              setView((current) => showEarlier(stream.ids, current))
            }}
          >
            Show earlier
          </button>
        ) : null}
        {stream.earlier === 'limit' ? (
          <p className="m-caption" data-testid="earlier-limit" tabIndex={-1} ref={limitLine}>
            Earlier messages stay on the computer.
          </p>
        ) : null}
        {stream.rows.length === 0
          ? emptyWords === null
            ? null
            : <p className="m-empty">{emptyWords}</p>
          : stream.rows.map((row) => (
              <RowView
                key={row.id}
                row={row}
                keeper={kept}
                openLink={openLink}
                images={images}
                showAll={showAll}
                fading={fading.has(row.id)}
                faded={faded}
              />
            ))}
        {startsFirst ? null : launcherFoot}
      </div>
      {fresh > 0 ? (
        <div className="m-new-wrap">
          <button
            type="button"
            className="m-new"
            ref={control}
            onClick={(event) => {
              const held = document.activeElement === event.currentTarget
              toEnd()
              // The control goes with the press. The focus it had goes to the pane that holds the conversation, which it
              // does not scroll.
              if (held) scroller.current?.focus({ preventScroll: true })
            }}
          >
            New messages
          </button>
        </div>
      ) : null}
      <Sheet
        open={sheetOpen && copy !== null}
        title={copy?.title ?? 'Message'}
        closeLabel={CLOSE_LABEL[copy?.kind ?? 'message']}
        onClose={() => {
          setSheetOpen(false)
        }}
        returnTo={opener}
        returnWithin={scroller}
        focusWhenGone={() => scroller.current}
      >
        <SheetWords gone={sheetGone}>
          {/* The sheet's text is a message to the page, as a row is: the box and the press of a link in a row (the
              stylesheet's `.m-node .md-link`, and the pane's measure and press of its messages) reach a link here. */}
          <div className="m-sheet-text m-node" data-testid="stream-sheet">
            {copy === null ? null : copy.markdown ? (
              <Markdown text={copy.text} openLink={openLink} images={images} />
            ) : (
              <p className="m-pre">{copy.text}</p>
            )}
            <Omitted bytes={copy?.omitted ?? 0} />
          </div>
        </SheetWords>
      </Sheet>
    </>
  )
}

/** The words inside the sheet: the sheet draws them only while it is on the screen, so their going is its going. */
function SheetWords({ gone, children }: { readonly gone: () => void; readonly children: ReactNode }): ReactNode {
  useEffect(() => gone, [gone])
  return children
}

/**
 * One row. It is drawn again only where something it shows changed: its own words and phase, the keeper, the image
 * maps, and nothing else, so a key typed in the composer draws no row.
 */
const RowView = memo(function RowView({
  row,
  keeper,
  openLink,
  images,
  showAll,
  fading,
  faded
}: {
  readonly row: Row
  readonly keeper: Keeper
  readonly openLink: (url: string) => void
  readonly images: Images
  readonly showAll: (from: HTMLElement, words: Held) => void
  /** Whether the row is the person's own and first stands here, so that it fades in. */
  readonly fading: boolean
  /** Said with the row's identity once its fade has ended. */
  readonly faded: (id: string) => void
}): ReactNode {
  if (row.kind === 'own') return <OwnRowView row={row} keeper={keeper} showAll={showAll} fading={fading} faded={faded} />
  return <HostRowView row={row} keeper={keeper} openLink={openLink} images={images} showAll={showAll} />
})

/**
 * What the person sent from here, and what became of it. The row says what the phone has been told and no
 * more: only a send that the host applied carries no word, and no other reads as sent.
 */
function OwnRowView({
  row,
  keeper,
  showAll,
  fading,
  faded
}: {
  readonly row: OwnRow
  readonly keeper: Keeper
  readonly showAll: (from: HTMLElement, words: Held) => void
  readonly fading: boolean
  readonly faded: (id: string) => void
}): ReactNode {
  const words = phaseWords(row.phase)
  return (
    <div className="m-own" data-row="own" data-own="" data-id={row.id} data-phase={row.phase}>
      <div
        className="m-own-bubble"
        data-fresh={fading ? '' : undefined}
        onAnimationEnd={() => {
          faded(row.id)
        }}
      >
        <span className="visually-hidden">You: </span>
        {row.text === '' ? (
          <p className="m-pre">With files.</p>
        ) : (
          <Clipped
            id={row.id}
            keeper={keeper}
            speaker="your message"
            signature={row.text.length}
            onAll={(from) => {
              showAll(from, { id: row.id, title: 'Your message', kind: 'message', text: row.text, markdown: false, omitted: 0 })
            }}
          >
            <p className="m-pre">{row.text}</p>
          </Clipped>
        )}
        {row.files && row.text !== '' ? <p className="m-own-files">With files.</p> : null}
      </div>
      {words === null ? null : (
        <p className="m-own-state" data-testid="own-state">
          {words}
        </p>
      )}
      {row.reason === null ? null : <p className="m-own-state m-own-reason">{row.reason}</p>}
      {row.earlier ? <p className="m-own-state">For an earlier conversation.</p> : null}
    </div>
  )
}

function HostRowView({
  row,
  keeper,
  openLink,
  images,
  showAll
}: {
  readonly row: HostRow
  readonly keeper: Keeper
  readonly openLink: (url: string) => void
  readonly images: Images
  readonly showAll: (from: HTMLElement, words: Held) => void
}): ReactNode {
  switch (row.kind) {
    case 'message':
      return (
        <div className="m-node" data-kind={row.entryKind} data-row="message" data-id={row.id}>
          <span className="visually-hidden">Agent: </span>
          <Clipped
            id={row.id}
            keeper={keeper}
            speaker="the agent’s message"
            signature={row.text.length}
            onAll={(from) => {
              showAll(from, { id: row.id, title: 'Message', kind: 'message', text: row.text, markdown: true, omitted: row.omitted })
            }}
          >
            <div className="m-text">
              <Markdown text={row.text} openLink={openLink} images={images} />
            </div>
          </Clipped>
          <Omitted bytes={row.omitted} />
        </div>
      )
    case 'done':
      return (
        <div className="m-node" data-kind={row.entryKind} data-row="done" data-id={row.id}>
          <span className="m-done">Done</span>
        </div>
      )
    case 'tool': {
      const canOpen = row.text.trim() !== ''
      const open = canOpen && keeper.opened.has(`${row.id}:open`)
      const head = (
        <>
          <ToolMark failed={row.failed} />
          <span className="m-label">{row.label}</span>
          {open ? null : <span className="m-preview">{firstLine(row.text)}</span>}
          {canOpen ? <Chevron /> : null}
        </>
      )
      return (
        <div className="m-node" data-kind={row.entryKind} data-row="tool" data-id={row.id} data-failed={row.failed ? '' : undefined}>
          {canOpen ? (
            <button
              type="button"
              className="m-head"
              aria-expanded={open}
              onClick={() => {
                keeper.toggle(`${row.id}:open`)
              }}
            >
              {head}
            </button>
          ) : (
            <div className="m-head">{head}</div>
          )}
          {open ? (
            <div className="m-body">
              <Clipped
                id={row.id}
                keeper={keeper}
                speaker="this output"
                signature={row.text.length}
                onAll={(from) => {
                  showAll(from, { id: row.id, title: row.label, kind: 'output', text: row.text, markdown: false, omitted: row.omitted })
                }}
              >
                <p className="m-pre">{row.text}</p>
              </Clipped>
              <Omitted bytes={row.omitted} />
            </div>
          ) : null}
        </div>
      )
    }
    case 'quiet':
      return (
        <div className="m-node" data-kind={row.entryKind} data-row="quiet" data-id={row.id}>
          <p className="m-quiet-label">{row.label}</p>
          {row.text.trim() === '' ? null : (
            <Clipped
              id={row.id}
              keeper={keeper}
              speaker="this output"
              signature={row.text.length}
              onAll={(from) => {
                showAll(from, { id: row.id, title: row.label, kind: 'output', text: row.text, markdown: false, omitted: row.omitted })
              }}
            >
              <p className="m-pre m-quiet-text">{row.text}</p>
            </Clipped>
          )}
          <Omitted bytes={row.omitted} />
        </div>
      )
  }
}

/**
 * Text that shows twelve lines and offers the rest. Whether it is cut is measured after layout, from
 * the box it is drawn in, and again where the box changes. Opened in place it shows more, and where
 * even that is cut a sheet holds the whole.
 */
function Clipped({
  id,
  keeper,
  speaker,
  signature,
  onAll,
  children
}: {
  readonly id: string
  readonly keeper: Keeper
  /** Whose words are cut, as the controls name them: 'the agent’s message', 'your message' or 'this output'. */
  readonly speaker: string
  /** Changes when the text does, so that the measure is taken again. */
  readonly signature: number
  readonly onAll: (from: HTMLElement) => void
  readonly children: ReactNode
}): ReactNode {
  const box: RefObject<HTMLDivElement | null> = useRef(null)
  const text: RefObject<HTMLDivElement | null> = useRef(null)
  const controls: RefObject<HTMLDivElement | null> = useRef(null)
  // Set when the person shuts the row: its controls are then brought back into view, since the row has shrunk.
  const closing = useRef(false)
  const more = keeper.opened.has(`${id}:more`)
  const [cut, setCut] = useState(false)
  useLayoutEffect(() => {
    const element = box.current
    const inner = text.current
    if (element === null || inner === null) return
    // The box that cuts may be padded (see `.m-clip` in the stylesheet), so the room for the words is what it holds less its padding.
    const measure = () => {
      const style = getComputedStyle(element)
      const padding = (Number.parseFloat(style.paddingTop) || 0) + (Number.parseFloat(style.paddingBottom) || 0)
      const room = element.clientHeight - padding
      setCut(inner.offsetHeight > room + 1)
    }
    measure()
    if (!more && closing.current) {
      closing.current = false
      requestAnimationFrame(() => {
        const pane = element.closest<HTMLElement>('.m-pane')
        const own = controls.current?.getBoundingClientRect()
        if (pane === null || own === undefined) return
        const frame = pane.getBoundingClientRect()
        if (own.bottom > frame.bottom) pane.scrollTop += own.bottom - frame.bottom
        else if (own.top < frame.top) pane.scrollTop -= frame.top - own.top
      })
    }
    const watch = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(measure)
    watch?.observe(element)
    watch?.observe(inner)
    return () => {
      watch?.disconnect()
    }
  }, [more, signature])
  return (
    <>
      <div className="m-clip" data-more={more ? '' : undefined} data-cut={cut ? '' : undefined} ref={box}>
        <div ref={text}>{children}</div>
      </div>
      {cut || more ? (
        <div className="m-clip-controls" ref={controls}>
          {more && cut ? (
            <button
              type="button"
              className="m-more"
              onClick={(event) => {
                onAll(event.currentTarget)
              }}
            >
              Show all
            </button>
          ) : null}
          <button
            type="button"
            className="m-more"
            aria-expanded={more}
            aria-label={`${more ? 'Show less' : 'Show more'} of ${speaker}`}
            onClick={() => {
              closing.current = more
              keeper.toggle(`${id}:more`)
            }}
          >
            {more ? 'Show less' : 'Show more'}
          </button>
        </div>
      ) : null}
    </>
  )
}

/** How much of an entry's text the host did not carry, where it did not carry all. */
function Omitted({ bytes }: { readonly bytes: number }): ReactNode {
  if (bytes <= 0) return null
  return (
    <p className="m-omitted" data-testid="entry-cut">
      {bytes.toLocaleString()} bytes of this entry were not carried.
    </p>
  )
}

/** The first line of a text that holds any words. */
function firstLine(text: string): string {
  return (
    text
      .split('\n')
      .map((line) => line.trim())
      .find((line) => line !== '') ?? ''
  )
}

function Chevron(): ReactNode {
  return (
    <svg className="m-chevron" viewBox="0 0 16 16" width="16" height="16" aria-hidden="true" focusable="false">
      <path d="M6 3l5 5-5 5" fill="none" stroke="currentColor" strokeWidth="1.75" strokeLinecap="round" strokeLinejoin="round" />
    </svg>
  )
}

function ToolMark({ failed }: { readonly failed: boolean }): ReactNode {
  return (
    <svg className="m-tool-mark" viewBox="0 0 16 16" width="16" height="16" aria-hidden="true" focusable="false">
      {failed ? (
        <>
          <circle cx="8" cy="8" r="6.25" fill="none" stroke="currentColor" strokeWidth="1.5" />
          <path d="M8 4.75v3.9M8 10.9v.1" fill="none" stroke="currentColor" strokeWidth="1.75" strokeLinecap="round" />
        </>
      ) : (
        <path d="M3.5 8.5l3 3 6-7" fill="none" stroke="currentColor" strokeWidth="1.75" strokeLinecap="round" strokeLinejoin="round" />
      )}
    </svg>
  )
}
