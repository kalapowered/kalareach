/**
 * One session, in whichever view the person is using.
 *
 * The two views share a session, a draft and a position. Switching between them is a switch of
 * presentation, not of place: the composer keeps what was typed and the raw view keeps where it was
 * looking. Settings open over this screen rather than replacing it, because a person adjusting a
 * setting is still in the session.
 */

import { useCallback, useEffect, useState, type ReactNode } from 'react'

import type { LaunchShell, SessionReadResult } from '@kalareach/protocol'

import { ShownTitle } from '../components/ShownTitle'
import { TechnicalWord } from '../components/TechnicalWord'
import { Badge, Banner, Button, Card, CommitButton, Segmented, Sheet, Switch, ThemeChooser } from '../components/ui'
import { useApp, useSession } from '../app/state'
import {
  failureMessage,
  watch,
  type SessionSubject,
  type TerminalScreen,
  type Watch
} from '../host/port'
import {
  answeredState,
  CLOSE_UNKNOWN_WORDS,
  outcomeMessage,
  outcomeOf,
  outcomeTone
} from '../model/receipts'
import { readSemanticArchive } from '../model/exports'
import { recorded, recordingExport } from '../model/recording'
import { Conversation } from './Conversation'
import { LaunchCommands } from './LaunchCommands'
import { RetainedOutput } from './Output'
import { Sharing } from './Sharing'
import { RawTerminal } from '../terminal/RawTerminal'
import { ask } from '../mobile/model/call'
import { sourceLabel, useDescriptions } from '../model/describe'
import { describeApplicationState, sessionDescription } from './Sessions'

/** What the view has read of one session. */
interface SessionReading {
  readonly sessionId: string
  readonly session: SessionReadResult
}

/** The view of one session. */
export function Session({
  sessionId,
  pane
}: {
  readonly sessionId: string
  readonly pane: 'semantic' | 'terminal' | 'output'
}): ReactNode {
  const { port, go, say, tabs, closeTab, sessions } = useApp()
  // Each screen the raw terminal draws is kept, bounded, for the recording export. The view only
  // writes to the store: nothing here redraws because a screen was recorded.
  const record = useCallback(
    (screen: TerminalScreen) => {
      sessions.update(sessionId, (current) => {
        const next = recorded(current.recording, screen, Date.now())
        return next === current.recording ? current : { ...current, recording: next }
      })
    },
    [sessions, sessionId]
  )
  const [reading, setReading] = useState<SessionReading | null>(null)
  const [connected, setConnected] = useState(true)
  const [settingsOpen, setSettingsOpen] = useState(false)
  const [closing, setClosing] = useState(false)
  // "Try again" registers the listeners again, and reads only once they are.
  const [attempt, setAttempt] = useState(0)

  // The session is read once the listeners are registered, and only within that watch: a read it
  // did not start, or an answer after it ended, is never shown.
  useEffect(() => {
    // The changes heard in this watch, counted, so a read can tell whether one overtook it.
    let connectionChanges = 0
    let watching: Watch | null = null
    const load = () => {
      const current = watching?.read() ?? null
      if (current === null) return
      const connectionAt = connectionChanges
      ask(() => port.sessionRead({ session_id: sessionId }))
        .then((result) => {
          if (!current()) return
          setReading({ sessionId, session: result })
          // An answer says the host was reached when it was read; a change heard since is newer.
          if (connectionChanges === connectionAt) setConnected(true)
        })
        .catch(() => {
          if (current() && connectionChanges === connectionAt) setConnected(false)
        })
    }
    watching = watch(
      [
        port.onConnection((state) => {
          connectionChanges += 1
          setConnected(state.connected)
        })
      ],
      load,
      () => {
        // A view that cannot follow the host says so. Its banner's "Try again" registers the
        // listeners again before it reads.
        setConnected(false)
      }
    )
    const started = watching
    return () => {
      started.stop()
    }
  }, [port, sessionId, attempt])

  const session = reading?.sessionId === sessionId ? reading.session : null

  const summary = session?.session
  const state = summary ? describeApplicationState(summary) : null
  // The header names the session as the list does: by what the host says it is, and by its
  // directory until the host has said.
  const described = useDescriptions(port, [sessionId], sessionId).get(sessionId)
  const label = sourceLabel(described)
  // What every mutation about this session names. The epoch comes from the host's own record of
  // the session, beside its identifier, so an action can never be aimed at a session that has been
  // replaced since the person looked at it.
  const subject: SessionSubject = summary
    ? { sessionId: summary.session_id, sessionEpoch: summary.session_epoch }
    : {}

  return (
    <>
      {tabs.length > 1 ? (
        <div className="session-tabs" role="tablist" aria-label="Open sessions" data-testid="session-tabs">
          {tabs.map((tab) => (
            <span className="session-tab" key={tab} data-active={tab === sessionId}>
              <button
                type="button"
                role="tab"
                aria-selected={tab === sessionId}
                onClick={() => {
                  go({ view: 'session', sessionId: tab, pane })
                }}
              >
                Session {tab.slice(-2)}
              </button>
              <button
                type="button"
                aria-label={`Close the tab for session ${tab.slice(-2)}`}
                onClick={() => {
                  closeTab(tab)
                  if (tab === sessionId) go({ view: 'sessions' })
                }}
              >
                ×
              </button>
            </span>
          ))}
        </div>
      ) : null}

      <header className="page-heading session-header">
        <div>
          <p className="eyebrow">
            Session {summary?.display_number ?? ''}
            {state ? ` · ${state.label}` : ''}
          </p>
          <h1>
            {summary ? <ShownTitle directoryName={sessionDescription(summary)} described={described} /> : 'Session'}
            {summary && label ? (
              <>
                {' '}
                <Badge tone="neutral" data-testid="description-source">
                  {label}
                </Badge>
              </>
            ) : null}
          </h1>
          <p className="session-meta mono">
            <TechnicalWord text={summary?.cwd ?? ''} />
          </p>
          {summary?.shell_mode === 'native_compat' ? (
            // A stock shell is labelled wherever the session is shown, with what that means here.
            <p className="session-shell" data-testid="shell-mode">
              <Badge tone="neutral">Stock shell</Badge>
              <span className="small muted">
                Ctrl-D can close this session, and launch buttons show the command for you to type.
              </span>
            </p>
          ) : null}
        </div>
        <div className="page-actions">
          <Segmented
            label="View"
            value={pane}
            options={[
              { value: 'semantic', label: 'Conversation' },
              { value: 'terminal', label: 'Terminal' },
              { value: 'output', label: 'Output' }
            ]}
            onChange={(next) => {
              go({ view: 'session', sessionId, pane: next })
            }}
          />
          <span className="session-commands">
            <Button
              data-testid="open-settings"
              onClick={() => {
                setSettingsOpen(true)
              }}
            >
              Settings
            </Button>
            <Button
              tone="danger"
              data-testid="close-session"
              onClick={() => {
                setClosing(true)
              }}
            >
              Close session
            </Button>
          </span>
        </div>
      </header>

      {!connected ? (
        <Banner
          tone="warning"
          title="Not in contact with this host"
          detail="This session may still be running. Nothing here says otherwise."
          action={
            <Button
              onClick={() => {
                setAttempt((count) => count + 1)
              }}
            >
              Try again
            </Button>
          }
        />
      ) : null}

      {pane === 'semantic' ? (
        // One view of the conversation per session: it opens where the person left that session's
        // conversation, and records where they leave it.
        <Conversation
          key={sessionId}
          sessionId={sessionId}
          subject={subject}
          connected={connected}
          retried={attempt}
        />
      ) : pane === 'output' ? (
        // What the session wrote, as the host keeps it: one view per session, opening where the
        // person left it.
        <RetainedOutput key={sessionId} sessionId={sessionId} />
      ) : (
        <RawTerminal
          sessionId={sessionId}
          retried={attempt}
          onLeave={() => {
            go({ view: 'session', sessionId, pane: 'semantic' })
          }}
          onFrame={record}
        />
      )}

      <SessionSettings
        open={settingsOpen}
        sessionId={sessionId}
        session={summary ?? null}
        subject={subject}
        onClose={() => {
          setSettingsOpen(false)
        }}
      />

      <CloseConsequence
        open={closing}
        session={summary ?? null}
        onCancel={() => {
          setClosing(false)
        }}
        onConfirm={() => {
          port
            .sessionClose({ session_id: sessionId }, subject)
            .then((result) => {
              setClosing(false)
              // A close is one of two named exceptions to "not offered again after unknown" (see
              // `CLOSE_UNKNOWN_WORDS`): the button stays, and the words say where the outcome shows.
              const state = answeredState(result)
              say(
                state === 'unknown'
                  ? CLOSE_UNKNOWN_WORDS
                  : outcomeMessage('The session is closed, and its history is kept', result),
                outcomeTone(result)
              )
              if (state === 'applied') go({ view: 'sessions' })
            })
            .catch((error: unknown) => {
              setClosing(false)
              // The request left with the call above. A failure of which nothing is known says so,
              // as an answer of which nothing is known does; the computer's refusal of a second
              // close is told as the refusal it is.
              say(outcomeOf(error, true) === 'unknown' ? CLOSE_UNKNOWN_WORDS : failureMessage(error), 'danger')
            })
        }}
      />
    </>
  )
}

/**
 * What closing does, shown before the person commits to it.
 *
 * Section 7 is specific about what close means and what it does not: it invalidates pending
 * approvals and stops supervised backends, and it does not delete retained history. Both sentences
 * belong in front of the person, because "close" reads like "delete" to most people and it is not.
 */
function CloseConsequence({
  open,
  session,
  onCancel,
  onConfirm
}: {
  readonly open: boolean
  readonly session: SessionReadResult['session'] | null
  readonly onCancel: () => void
  readonly onConfirm: () => void
}): ReactNode {
  return (
    <Sheet
      open={open}
      title="Close this session?"
      description="This is what closing does."
      closeLabel="Cancel closing this session"
      onClose={onCancel}
      footer={
        <>
          <Button onClick={onCancel}>Keep it open</Button>
          <CommitButton tone="danger" data-testid="confirm-close" onCommit={onConfirm}>
            Close the session
          </CommitButton>
        </>
      }
    >
      <ul className="consequence-list" data-testid="close-consequence">
        <li>
          The root shell stops, and every process it owns is asked to finish. Anything still running
          after five seconds is ended.
        </li>
        <li>Approvals that are waiting are invalidated. Nothing pending is answered for you.</li>
        <li>
          {session ? `${session.attachment_count} attached ` : 'Attached '}
          {session?.attachment_count === '1' ? 'view stops' : 'views stop'} following it.
        </li>
        <li>
          <strong>Retained history is kept.</strong> Closing is not deleting: the conversation and
          the recording stay until you remove them.
        </li>
        <li>
          Resources launched through the desktop broker keep their own lifetime, as they were
          started to.
        </li>
      </ul>
    </Sheet>
  )
}

/**
 * Settings, over the session rather than instead of it.
 *
 * The session is still behind this, still running and still connected. That is the whole reason it
 * is a sheet: a person changing the appearance has not left what they were doing.
 */
function SessionSettings({
  open,
  sessionId,
  session,
  subject,
  onClose
}: {
  readonly open: boolean
  readonly sessionId: string
  /** The session as the host reported it, or null before it has. */
  readonly session: SessionReadResult['session'] | null
  readonly subject: SessionSubject
  readonly onClose: () => void
}): ReactNode {
  const { port } = useApp()
  const [tab, setTab] = useState<'appearance' | 'session' | 'launch' | 'sharing' | 'export'>(
    'appearance'
  )
  const [followOutput, setFollowOutput] = useState(true)
  // The shell this session runs, as its launch surface says, for the words of the launch commands
  // section: PowerShell finds a program that begins with ~ where the other shells do not. It is
  // taken only from an answer for this session, and asked again each time Settings is opened, so a
  // read that failed is not the last word.
  const [answered, setAnswered] = useState<{
    readonly sessionId: string
    readonly shell: LaunchShell | null
  } | null>(null)
  const shell = answered?.sessionId === sessionId ? answered.shell : null
  useEffect(() => {
    if (!open || tab !== 'launch') return
    let current = true
    ask(() => port.launchSurface({ session_id: sessionId })).then(
      (reading) => {
        if (current && reading.state === 'served') {
          setAnswered({ sessionId, shell: reading.surface.shell })
        }
      },
      () => undefined
    )
    return () => {
      current = false
    }
  }, [port, sessionId, open, tab])

  return (
    <Sheet
      open={open}
      title="Settings"
      description="The session behind this keeps running."
      closeLabel="Close settings"
      onClose={onClose}
    >
      <div className="settings-layout">
        <nav className="settings-nav" aria-label="Settings sections">
          {(
            [
              ['appearance', 'Appearance'],
              ['session', 'This session'],
              ['launch', 'Launch commands'],
              ['sharing', 'Sharing'],
              ['export', 'Export']
            ] as const
          ).map(([value, label]) => (
            <button
              key={value}
              type="button"
              aria-selected={tab === value}
              className={tab === value ? 'active' : ''}
              onClick={() => {
                setTab(value)
              }}
            >
              {label}
            </button>
          ))}
        </nav>
        <div className="settings-content">
          {tab === 'appearance' ? (
            <>
              <h2>Appearance</h2>
              <p className="muted">Light, dark, or whatever this device is set to.</p>
              <ThemeChooser port={port} />
            </>
          ) : null}

          {tab === 'session' ? (
            <>
              <h2>This session</h2>
              <div className="settings-row">
                <div>
                  <h3>Follow new output</h3>
                  <p>While you are at the live end. Scrolling up stops it until you come back.</p>
                </div>
                <Switch checked={followOutput} label="Follow new output" onChange={setFollowOutput} />
              </div>
              <div className="settings-row" data-testid="session-shell">
                <div>
                  <h3>Shell</h3>
                  {session === null ? (
                    <p>The host has not reported this session’s shell yet.</p>
                  ) : session.shell_mode === 'native_compat' ? (
                    <>
                      <p className="mono small">
                        Stock shell, <TechnicalWord text={session.shell_path} />
                      </p>
                      <p>
                        Ctrl-D does what the shell does, and can close this session. Launch
                        buttons show the command for you to type, and the shell’s editor is not
                        read. Detach is always there.
                      </p>
                    </>
                  ) : (
                    <>
                      <p className="mono small">
                        Managed shell, <TechnicalWord text={session.shell_path} />
                      </p>
                      <p>
                        Ctrl-D at an empty prompt detaches this view, and the session keeps
                        running. Launch buttons start the agent at the prompt for you.
                      </p>
                    </>
                  )}
                </div>
              </div>
              <div className="settings-row">
                <div>
                  <h3>Conversation and process</h3>
                  <p>
                    The conversation outlives the agent that wrote it. The terminal process keeps
                    running when every view disconnects. These are different things and this
                    application keeps them apart.
                  </p>
                </div>
              </div>
            </>
          ) : null}

          {tab === 'launch' ? <LaunchCommands place="desktop" shell={shell} /> : null}

          {tab === 'sharing' ? <Sharing sessionId={sessionId} subject={subject} /> : null}

          {tab === 'export' ? <ExportPanel sessionId={sessionId} session={session} /> : null}
        </div>
      </div>
    </Sheet>
  )
}

/** Two exports, both to a file the person picks. */
function ExportPanel({
  sessionId,
  session
}: {
  readonly sessionId: string
  readonly session: SessionReadResult['session'] | null
}): ReactNode {
  const { port, say } = useApp()
  const { state } = useSession(sessionId)
  // The session's own size, as the host reported it: an export states the dimensions it was made
  // at, and a size this page invented would be a claim about a terminal nobody measured.
  const dimensions =
    session === null
      ? null
      : { columns: Number(session.dimensions.columns), rows: Number(session.dimensions.rows) }

  const exportSemantic = () => {
    if (dimensions === null) return
    void port.chooseExportPath(`session-${sessionId}.json`).then((path) => {
      if (!path) return
      readSemanticArchive(port, sessionId)
        .then((archive) =>
          port.exportSemanticJson({
            path,
            sessionId,
            exportedAtMs: Date.now(),
            dimensions,
            nodes: archive.nodes,
            omissions: archive.omissions
          })
        )
        .then((written) => {
          say(
            written.omissions.length > 0
              ? `Written to ${written.path}, with ${written.omissions.length} declared omission${written.omissions.length === 1 ? '' : 's'}.`
              : `Written to ${written.path}.`
          )
        })
        .catch((error: unknown) => {
          say(failureMessage(error), 'danger')
        })
    })
  }

  // What the raw terminal view drew while it was open, at the grid it drew it in.
  const recording = recordingExport(state.recording)

  const exportRecording = () => {
    if (recording === null) return
    void port.chooseExportPath(`session-${sessionId}.cast`).then((path) => {
      if (!path) return
      port
        .exportAsciicast({
          path,
          title:
            session === null ? `Session ${sessionId}` : `Session ${session.display_number}`,
          startedAtUnixSeconds: recording.startedAtUnixSeconds,
          dimensions: recording.dimensions,
          frames: recording.frames,
          omissions: recording.omissions
        })
        .then((written) => {
          say(
            written.omissions.length > 0
              ? `Written to ${written.path}, with ${written.omissions.length} declared omission${written.omissions.length === 1 ? '' : 's'}.`
              : `Written to ${written.path}.`
          )
        })
        .catch((error: unknown) => {
          say(failureMessage(error), 'danger')
        })
    })
  }

  return (
    <>
      <h2>Export</h2>
      <p className="muted">
        Both write a file where you choose. Nothing is uploaded, and both say what they left out.
      </p>
      <Card>
        <div className="card-body">
          <div className="divided-row">
            <div className="spacer">
              <strong>Semantic archive</strong>
              <p className="muted small">
                The conversation as JSON, with its timestamps, the terminal size and anything the
                archive does not carry.
              </p>
            </div>
            <Button data-testid="export-json" disabled={dimensions === null} onClick={exportSemantic}>
              Export JSON
            </Button>
          </div>
          <div className="divided-row">
            <div className="spacer">
              <strong>Terminal recording</strong>
              <p className="muted small">
                An asciicast of each screen the terminal view drew, when it drew it, at the size it
                drew it. Sequences that would act on the machine that plays it back, such as a
                clipboard write, are removed and declared.
              </p>
              <p className="small faint" data-testid="recording-held">
                {recording === null
                  ? 'The terminal view has drawn nothing yet. Open the terminal, and what it shows is recorded.'
                  : `${recording.frames.length} ${recording.frames.length === 1 ? 'screen' : 'screens'} at ${recording.dimensions.columns}×${recording.dimensions.rows}.`}
              </p>
            </div>
            <Button data-testid="export-cast" disabled={recording === null} onClick={exportRecording}>
              Export recording
            </Button>
          </div>
        </div>
      </Card>
      <p className="small faint">
        <Badge tone="neutral">Session {sessionId.slice(-4)}</Badge>
      </p>
    </>
  )
}
