/**
 * Starting a session from the phone: the control in the sessions place and the sheet it opens.
 *
 * The session is made on the computer this phone is connected to. The sheet names that computer, lets
 * the person choose where the session starts from the home folder and the folders of the sessions
 * the list already shows (no path is typed), and says whether the computer opens a terminal window
 * of its own for it. That last choice belongs to this phone and is kept on it. `Start` asks the host
 * for the session with the parameters the desktop's sheet builds, and opens the new session's screen
 * when the host applies it.
 *
 * A refusal keeps the sheet and says the host's reason. An answer that does not say whether the
 * session was made is never taken for either: the sheet says so, and the list is read again, which
 * shows the session if there is one.
 */

import { useId, useRef, useState, type ReactNode } from 'react'

import type { SessionCreateParams } from '@kalareach/protocol'

import { useApp } from '../../app/state'
import { Banner, Button, Sheet, Switch } from '../../components/ui'
import { failureMessage, isHostError } from '../../host/port'
import { directoryName } from '../../model/describe'
import { answeredState, leavesOutcomeUnknown, outcomeMessage } from '../../model/receipts'
import { ask } from '../model/call'
import { deviceStore, readRecord, writeRecord, type DurableStore } from '../model/store'
import { minimumTarget, type Surface } from '../platform'
import { ControlRow, Group } from '../settings/rows'

import './new-session.css'

/** The most folders the sheet offers besides the home folder. */
export const MOST_FOLDERS = 5

/** The key this phone keeps the choice of a terminal window under. */
export const WINDOW_KEY = 'kr.mobile.new-session.window'

/** What the sheet says when the session was not started, whichever way that is known. */
export const NOT_STARTED = 'The session was not started'

/** What the sheet says when the host did not say whether the session was started. */
export const NOT_KNOWN = 'It is not known whether it started. The list shows it if it did.'

/** The shell a host without an answer of its own starts a session in. */
const DEFAULT_SHELL_MODE: SessionCreateParams['shell_mode'] = 'managed'

/** A path longer than this is shown cut in the middle. */
const MOST_SHOWN = 48

/** One session of the list, as far as the folders are concerned. */
export interface StartedSession {
  readonly cwd: string
  readonly createdAtMs: number
  readonly number: string
}

/**
 * The folders to offer: where the listed sessions started, each once, the newest session first, and
 * at most `MOST_FOLDERS` of them.
 */
export function startFolders(sessions: readonly StartedSession[]): readonly string[] {
  const newest = [...sessions].sort(
    (left, right) => right.createdAtMs - left.createdAtMs || Number(right.number) - Number(left.number)
  )
  const seen = new Set<string>()
  for (const session of newest) {
    if (session.cwd.length === 0 || seen.has(session.cwd)) continue
    seen.add(session.cwd)
    if (seen.size === MOST_FOLDERS) break
  }
  return [...seen]
}

/** A path as one line of a row, cut in the middle where it is long: its two ends say most. */
function shortened(path: string): string {
  const characters = Array.from(path)
  if (characters.length <= MOST_SHOWN) return path
  return `${characters.slice(0, 20).join('')}…${characters.slice(-27).join('')}`
}

/** A folder's last name, which is what a row says first. */
function folderName(path: string): string {
  return directoryName(path.replaceAll('\\', '/')) ?? path
}

function readWindow(store: DurableStore): boolean {
  const kept = readRecord<boolean>(store, WINDOW_KEY)
  return kept.kind === 'read' && kept.value === true
}

/** The plus that starts a session. */
function PlusGlyph(): ReactNode {
  return (
    <svg viewBox="0 0 24 24" width="22" height="22" aria-hidden="true" focusable="false">
      <path
        d="M12 5v14M5 12h14"
        fill="none"
        stroke="currentColor"
        strokeWidth="1.8"
        strokeLinecap="round"
      />
    </svg>
  )
}

/** The mark of the folder that is chosen. */
function CheckGlyph(): ReactNode {
  return (
    <svg className="ns-check" viewBox="0 0 24 24" width="20" height="20" aria-hidden="true" focusable="false">
      <path
        d="m5 12.5 4.5 4.5L19 7.5"
        fill="none"
        stroke="currentColor"
        strokeWidth="1.8"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
    </svg>
  )
}

/** The control at the end of the sessions place that opens the sheet. */
export function NewSessionControl({
  surface,
  onPress
}: {
  readonly surface: Surface
  readonly onPress: () => void
}): ReactNode {
  const target = minimumTarget(surface)
  return (
    <div className="pl-bar">
      <button
        type="button"
        className="pl-new"
        aria-label="New session"
        data-testid="new-session-control"
        style={{ minBlockSize: target, minInlineSize: target }}
        onClick={onPress}
      >
        <PlusGlyph />
      </button>
    </div>
  )
}

/** One place a session can start in: its name and, where there is one, its path under it. */
function Choice({
  surface,
  group,
  id,
  name,
  path,
  checked,
  disabled,
  onChoose
}: {
  readonly surface: Surface
  readonly group: string
  readonly id: string
  readonly name: string
  /** The whole path, or null for the home folder, whose path only the host knows. */
  readonly path: string | null
  readonly checked: boolean
  readonly disabled: boolean
  readonly onChoose: () => void
}): ReactNode {
  return (
    <label className="ms-row ns-choice" style={{ minBlockSize: minimumTarget(surface) }} title={path ?? undefined}>
      <input
        type="radio"
        name={group}
        checked={checked}
        disabled={disabled}
        aria-label={name}
        aria-describedby={path === null ? undefined : id}
        onChange={onChoose}
      />
      <span className="ms-row-text">
        <span className="ms-row-title">{name}</span>
        {path === null ? null : (
          <span className="ms-row-detail" id={id}>
            {shortened(path)}
          </span>
        )}
      </span>
      <CheckGlyph />
    </label>
  )
}

/** Why the last start did not make a session, in the words the sheet shows under its title. */
interface Failure {
  readonly detail: string
}

/** The sheet that starts a session on the computer in use. */
export function NewSessionSheet({
  open,
  surface,
  computer,
  several,
  folders,
  onClose,
  onOpenComputers,
  onStarted,
  onUnknown
}: {
  readonly open: boolean
  readonly surface: Surface
  /** The name of the computer in use, or null where none is known yet. */
  readonly computer: string | null
  /** Whether another computer is paired, so that the person may want to change the one in use. */
  readonly several: boolean
  /** The start folders of the listed sessions, newest first. */
  readonly folders: readonly string[]
  readonly onClose: () => void
  /** Goes to the computers place, as `Change` does after the sheet has closed. */
  readonly onOpenComputers: () => void
  /** Opens the screen of the session that was made, as one that this phone has just started. */
  readonly onStarted: (sessionId: string) => void
  /** Called when the host did not say whether a session was made, so that the list is read again. */
  readonly onUnknown: () => void
}): ReactNode {
  const { port } = useApp()
  const [store] = useState<DurableStore>(() =>
    deviceStore(typeof localStorage === 'undefined' ? null : localStorage)
  )
  const group = useId()
  const heading = useId()
  const [chosen, setChosen] = useState<string | null>(null)
  const [windowOpen, setWindowOpen] = useState(() => readWindow(store))
  const [starting, setStarting] = useState(false)
  const [failure, setFailure] = useState<Failure | null>(null)
  // A second press that comes before the first has rendered is still the first press's.
  const pressed = useRef(false)

  const [wasOpen, setWasOpen] = useState(open)
  if (open !== wasOpen) {
    // Each opening starts on the home folder, with the window as this phone last kept it, and with
    // nothing said about an earlier start.
    setWasOpen(open)
    if (open) {
      setChosen(null)
      setWindowOpen(readWindow(store))
      setFailure(null)
    }
  }

  // A folder that has left the list since it was chosen is no longer offered, and is not started in.
  const selected = chosen !== null && folders.includes(chosen) ? chosen : null

  const start = (): void => {
    if (pressed.current) return
    pressed.current = true
    setStarting(true)
    setFailure(null)
    void (async () => {
      let sent = false
      try {
        const info = await ask(() => port.hostInfo())
        const mode = info.default_shell_mode?.mode ?? DEFAULT_SHELL_MODE
        const params: SessionCreateParams = {
          environment_id: info.environment_id,
          // The home folder is the host's own start: the host is told no folder.
          cwd: selected,
          presentation: windowOpen ? 'terminal' : 'invisible',
          shell: null,
          shell_mode: mode,
          dimensions: null,
          worker_profile: info.default_worker_profile,
          // None of this device's environment is sent: the host decides what the session starts with.
          environment_snapshot: [],
          palette: null,
          launch_profile: {
            startup: 'host_default',
            // A stock shell has no fenced launch to allow.
            fenced_launch: mode === 'managed',
            command_integrations: []
          },
          terminal: null
        }
        sent = true
        const answer = await ask(() => port.sessionCreate(params, {}))
        const created = answer.value?.session ?? null
        const state = answeredState(answer)
        if (state === 'applied' && created !== null) {
          onClose()
          onStarted(created.session_id)
          return
        }
        if (state === 'refused' || state === 'rejected' || state === 'not_taken') {
          setFailure({ detail: outcomeMessage('Started', answer) })
          return
        }
        setFailure({ detail: NOT_KNOWN })
        onUnknown()
      } catch (error: unknown) {
        if (sent && isHostError(error) && leavesOutcomeUnknown(error)) {
          setFailure({ detail: NOT_KNOWN })
          onUnknown()
          return
        }
        setFailure({ detail: failureMessage(error) })
      } finally {
        pressed.current = false
        setStarting(false)
      }
    })()
  }

  const change = (): void => {
    onClose()
    onOpenComputers()
  }

  return (
    <Sheet
      open={open}
      title="New session"
      closeLabel="Close new session"
      // While the host is being asked, nothing leaves the sheet: the answer says where the person goes.
      onClose={starting ? () => undefined : onClose}
      footer={
        <div className="ns-footer">
          <Button
            tone="primary"
            size="large"
            style={{ minBlockSize: minimumTarget(surface) }}
            disabled={starting}
            aria-busy={starting}
            onClick={start}
          >
            {starting ? 'Starting…' : 'Start'}
          </Button>
        </div>
      }
    >
      <div className="ns-body" data-testid="new-session-sheet">
        {failure === null ? null : <Banner tone="danger" title={NOT_STARTED} detail={failure.detail} />}

        <div className="ns-on">
          <p data-testid="new-session-computer">On {computer ?? 'your computer'}</p>
          {several ? (
            <button
              type="button"
              className="ns-change"
              style={{ minBlockSize: minimumTarget(surface) }}
              disabled={starting}
              onClick={change}
            >
              Change
            </button>
          ) : null}
        </div>

        <section className="ms-group">
          <h2 className="ms-heading" id={heading}>
            Start in
          </h2>
          <div className="ms-card" role="radiogroup" aria-labelledby={heading}>
            <Choice
              surface={surface}
              group={group}
              id={`${group}-home`}
              name="Home folder"
              path={null}
              checked={selected === null}
              disabled={starting}
              onChoose={() => {
                setChosen(null)
              }}
            />
            {folders.map((path, index) => (
              <Choice
                key={path}
                surface={surface}
                group={group}
                id={`${group}-${index}`}
                name={folderName(path)}
                path={path}
                checked={selected === path}
                disabled={starting}
                onChoose={() => {
                  setChosen(path)
                }}
              />
            ))}
          </div>
        </section>

        <Group>
          <ControlRow surface={surface} title="Open a terminal window on the computer" testId="new-session-window">
            <Switch
              checked={windowOpen}
              label="Open a terminal window on the computer"
              disabled={starting}
              onChange={(next) => {
                setWindowOpen(next)
                writeRecord(store, WINDOW_KEY, next)
              }}
            />
          </ControlRow>
        </Group>
      </div>
    </Sheet>
  )
}
