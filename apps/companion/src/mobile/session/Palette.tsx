/**
 * What the conversation of a session says at its foot: where no agent runs, the palette of agent starts, or
 * the one line that says why there is none; where an agent is bound and its package declares its terminal
 * commands, the list of them (each entry shows the terminal and writes nothing to it), or the one line that
 * says that this version's are not listed.
 *
 * Each start is the row's own control, with its words and its size (`launch-chips.ts`), and its press is
 * guarded by the row's own guard (`useStartPress`): the settle time, the run of dimmed intervals, the
 * command and the prompt's identity at the release. The guard has a limit: an editor that is not verified
 * gives no identity, so the two identities that it compares are empty and a re-read that keeps the editor
 * unverified passes it; the launch quotes the terminal view's own reading, so that affects no launch. A
 * press does not start anything here: it arms that offer, and the terminal makes the launch
 * (`useAgentStart`). The starts are dimmed while a launch of this screen is pending, with the surface's
 * words for it, since the row and the palette share one flight.
 */

import { useId, useMemo, type ReactNode } from 'react'

import { TechnicalWord } from '../../components/TechnicalWord'
import { Button, CommitButton } from '../../components/ui'
import { UNVERIFIED_WORDS, type LaunchOffer } from '../../model/launch'
import { commandText } from '../../model/terminal-commands'
import { CHIPS_NAME, chipName, type ChipsDrawing } from './launch-chips'
import {
  IN_TERMINAL_WORDS,
  missingWords,
  NO_OFFER_WORDS,
  SHOWS_TERMINAL_WORDS,
  UNLISTED_WORDS,
  type PaletteState
} from './palette-rules'
import { useEntryPress } from './useEntryPress'
import { useStartPress, type RowStands } from './useStartPress'
import './palette.css'

/** The room a control has, in points, at the least. */
const LEAST_TARGET = 44

/** Keep keyboard focus in Chat when the host withdraws a focused command. */
function keepCommandFocus(row: HTMLLIElement | null) {
  if (!row) return
  return () => {
    if (row.contains(document.activeElement)) row.closest<HTMLElement>('.m-pane')?.focus({ preventScroll: true })
  }
}

// A browser can centre the whole description and leave the command above the pane.
// Reveal the label after native focus navigation finishes.
function revealChoice(button: HTMLButtonElement) {
  if (!button.matches(':focus-visible')) return
  requestAnimationFrame(() => {
    const pane = button.closest<HTMLElement>('.m-pane')
    const session = pane?.closest('.m-session[data-keyboard]')
    if (!pane || !session || document.activeElement !== button || session.querySelector(':active')) return
    const main = pane.closest<HTMLElement>('.m-main')
    const start = main?.getBoundingClientRect().top ?? 0
    const end = window.visualViewport?.height ?? window.innerHeight
    const composer = session.querySelector('.ms-composer-line')
    // WebKit can scroll the outer page on Tab. Recover only the part of the
    // composer it put below the keyboard, leaving a full target in Chat.
    if (main && composer && main.scrollHeight > main.clientHeight) {
      const hidden = composer.getBoundingClientRect().bottom - end
      const room = pane.getBoundingClientRect().bottom - start - parseFloat(getComputedStyle(button).minHeight) - 8
      if (hidden > 0.5 && room > 0) main.scrollTop += Math.min(hidden, room)
    }
    const frame = pane.getBoundingClientRect()
    const tabs = session.querySelector('.ms-switch')?.getBoundingClientRect().bottom ?? 0
    const top = Math.max(frame.top, tabs, start) + 4
    const bottom = Math.min(frame.bottom, end) - 4
    const box = button.getBoundingClientRect()
    if (box.top < top || box.height > bottom - top) pane.scrollTop += box.top - top
    else if (box.bottom > bottom) pane.scrollTop += box.bottom - bottom
  })
}

/** The palette, or the line that stands for it, or nothing. */
export function Palette({
  state,
  armed,
  flying,
  target,
  onStart,
  onTerminal
}: {
  readonly state: PaletteState
  /** The plugin of the offer that is armed, or null. */
  readonly armed: string | null
  /** Whether a launch of this screen is pending: the starts are dimmed and a press arms nothing. */
  readonly flying: boolean
  /** The size of a target on this platform, in points. */
  readonly target: number
  /** Presses a start. */
  readonly onStart: (offer: LaunchOffer) => void
  /** Shows the terminal. */
  readonly onTerminal: () => void
}): ReactNode {
  const offers = state.kind === 'starts' ? state.offers : null
  const lit = state.kind === 'starts' && state.lit && armed === null && !flying
  const stands: RowStands = offers === null ? 'none' : lit ? 'row' : 'place'
  // What the guard meets again at a press's release: the offers and the prompt's identity of the reading.
  const drawing = useMemo<ChipsDrawing>(
    () =>
      state.kind === 'starts' && lit
        ? {
            kind: 'row',
            offers: state.offers,
            shell: null,
            promptGeneration: state.prompt.generation,
            bufferRevision: state.prompt.revision
          }
        : { kind: 'absent', because: 'prompt' },
    [state, lit]
  )
  const guard = useStartPress({ stands, live: lit, controlNumber: null, drawing, offers })
  const commands = state.kind === 'commands' ? state.commands : null
  const entries = useEntryPress({
    names: useMemo(() => commands?.map((each) => each.name) ?? [], [commands]),
    live: state.kind === 'commands' && state.act
  })
  const reasonId = useId()
  const headingId = useId()
  const showsId = useId()
  const size = Math.max(LEAST_TARGET, target)
  // The starts' words: while a launch of this screen is pending, the surface's own sentence for a launch in
  // progress; otherwise the reason that none is lit.
  const words = state.kind !== 'starts' ? null : flying ? UNVERIFIED_WORDS.launch_in_progress : state.words
  // The offers the host made and the page does not draw, because the host found no program for them.
  const missing = state.kind === 'starts' || state.kind === 'no-offer' ? missingWords(state.missing) : null
  switch (state.kind) {
    case 'none':
    case 'waiting':
      return null
    case 'in-terminal':
      return (
        <div className="m-palette" data-testid="palette" data-state="in-terminal">
          <p className="m-caption">{IN_TERMINAL_WORDS}</p>
          <Button data-testid="palette-terminal" style={{ minBlockSize: size }} onClick={onTerminal}>
            Terminal
          </Button>
        </div>
      )
    case 'no-offer':
      return (
        <div className="m-palette" data-testid="palette" data-state="no-offer">
          <p className="m-caption">{NO_OFFER_WORDS}</p>
          {missing === null ? null : (
            <p className="m-caption" data-testid="palette-missing">
              {missing}
            </p>
          )}
        </div>
      )
    case 'unlisted':
      return (
        <div className="m-palette" data-testid="palette" data-state="unlisted">
          <p className="m-caption" data-testid="palette-reason">
            {UNLISTED_WORDS}
          </p>
          {state.act ? (
            <Button data-testid="palette-terminal" style={{ minBlockSize: size }} onClick={onTerminal}>
              Terminal
            </Button>
          ) : null}
        </div>
      )
    case 'commands':
      // The agent's own commands, as its package declares them for this version. An entry shows the terminal and
      // writes nothing to it; where the share does not hold the live screen the entries are text and offer no act.
      return (
        <div className="m-palette" data-testid="palette" data-state="commands">
          <div className="m-command-heading">
            <p className="m-caption" id={headingId} data-testid="palette-commands-heading">
              {state.heading}
            </p>
            {state.act ? <span id={showsId}>{SHOWS_TERMINAL_WORDS}</span> : null}
          </div>
          <ul className="m-palette-commands" aria-labelledby={headingId} data-testid="palette-commands">
            {state.commands.map((command) => (
              <li key={command.name} ref={keepCommandFocus}>
                {state.act ? (
                  <CommitButton
                    data-command={command.name}
                    onFocus={event => revealChoice(event.currentTarget)}
                    guard={entries}
                    // A tap switches panes on release. Keep the later mouse event off the terminal.
                    onPointerDownCapture={(event) => {
                      if (event.isPrimary && event.pointerType === 'touch') event.preventDefault()
                    }}
                    aria-describedby={showsId}
                    style={{ minBlockSize: size }}
                    onCommit={() => {
                      onTerminal()
                    }}
                  >
                    <code>
                      <TechnicalWord text={commandText(command.name)} />
                    </code>
                    <span className="m-palette-summary">{command.summary}</span>
                  </CommitButton>
                ) : (
                  <p className="m-palette-entry">
                    <code>
                      <TechnicalWord text={commandText(command.name)} />
                    </code>
                    <span className="m-palette-summary">{command.summary}</span>
                  </p>
                )}
              </li>
            ))}
          </ul>
        </div>
      )
    case 'reason':
      return (
        <div className="m-palette" data-testid="palette" data-state="reason">
          <p className="m-caption" data-testid="palette-reason">
            {state.words}
          </p>
          {state.act ? (
            <Button data-testid="palette-terminal" style={{ minBlockSize: size }} onClick={onTerminal}>
              Terminal
            </Button>
          ) : null}
        </div>
      )
    case 'starts':
      return (
        <div className="m-palette" data-testid="palette" data-state={lit ? 'lit' : 'unlit'}>
          <p className="m-caption m-shortcut-title" id={headingId}>Run in Terminal</p>
          <div className="m-starts" role="group" aria-label={CHIPS_NAME}>
            {state.offers.map((offer) => (
              <CommitButton
                key={offer.plugin_id}
                data-offer={offer.plugin_id}
                onFocus={event => revealChoice(event.currentTarget)}
                disabled={!lit}
                guard={guard}
                // The release replaces this button. Its compatibility mousedown would focus the new pane.
                onPointerDownCapture={(event) => {
                  if (lit && event.isPrimary && event.pointerType === 'touch') event.preventDefault()
                }}
                aria-describedby={lit ? headingId : words !== null ? reasonId : undefined}
                style={{ minBlockSize: size }}
                onCommit={() => {
                  onStart(offer)
                }}
              >
                <span>{chipName(offer)}</span>
                <svg aria-hidden="true" width="20" height="20" viewBox="0 0 20 20">
                  <path fill="currentColor" d="M5 4.6a1 1 0 0 1 1.5-.86l9.3 5.4a1 1 0 0 1 0 1.72l-9.3 5.4A1 1 0 0 1 5 15.4Z" />
                </svg>
              </CommitButton>
            ))}
          </div>
          {words === null ? null : (
            <p className="m-caption" data-testid="palette-reason" id={reasonId}>
              {words}
            </p>
          )}
          {missing === null ? null : (
            <p className="m-caption" data-testid="palette-missing">
              {missing}
            </p>
          )}
          {state.act ? (
            <Button data-testid="palette-terminal" style={{ minBlockSize: size }} onClick={onTerminal}>
              Terminal
            </Button>
          ) : null}
        </div>
      )
  }
}
