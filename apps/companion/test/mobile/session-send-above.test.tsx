/**
 * What the phone's composer and its Stop button send while the terminal's window stands above the
 * live screen (KR-REQ-13.12, 13.18).
 *
 * The composer's send, a steer and Stop each bring the window back to the live screen first, and the
 * host gets the command once native code has answered that move. Where the move is refused the host
 * gets nothing. The order is read from the answers of the calls: the stand-in view's moves are held
 * until the case answers or refuses them, and the host's commands are written down as they arrive.
 */

import { type ReactNode } from 'react'
import { afterEach, describe, expect, it } from 'vitest'
import { act, cleanup, render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'

import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import type { AttachmentHandle, HostPort, TerminalMove } from '../../src/host/port'
import { MobileApp } from '../../src/mobile/MobileApp'
import { SETTLE_MS } from '../../src/mobile/session/settle'
import { MobileSession } from '../../src/mobile/views/MobileSession'
import { useLifecycle } from '../../src/mobile/useLifecycle'

const SESSION_MAIN = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

/** The rights of a paired phone that may type, send prompts and add files. */
const RIGHTS = ['session.view', 'files.upload', 'agent.prompt', 'terminal.input'] as const

/** A file that the device kept for the session on a paired host: it is bound to the draft. */
function handleOf(id: string): AttachmentHandle {
  return {
    transfer_id: id,
    environment_id: 'env',
    byte_len: '10',
    content_digest: 'b'.repeat(64),
    declared_media_type: 'application/pdf',
    original_file_name: `${id}.pdf`,
    presented_as_image: false,
    session_id: null,
    preview: null,
    published_at_ms: '1',
    expires_at_ms: '2',
    submitted: false
  }
}

/** A move native code refused, as the page's port rejects with it. */
const REFUSED = { code: 'INVALID_ARGUMENT', message: 'That move was refused.', retry: 'never' }

/** What a person reads of a send that was not made because the window did not come back. */
const NOT_SENT = 'Not sent: the terminal could not go back to the live screen.'

/** The session view on its own, for one session, as the phone's shell renders it. */
function OnSession({ sessionId }: { readonly sessionId: string }): ReactNode {
  const lifecycle = useLifecycle(null)
  return (
    <MobileSession
      sessionId={sessionId}
      surface="ios"
      lifecycle={lifecycle}
      connected={true}
      onBack={() => undefined}
    />
  )
}

afterEach(() => {
  cleanup()
})

type Person = ReturnType<typeof userEvent.setup>

/**
 * Wraps a port so the page's calls are written down in the order they were made: the moves of its
 * terminal views, whose answers wait for the case once `gate.holding` is set, and the composer's
 * commands. A held move reaches the stand-in host only as the case answers it. While `gate.holdsWrite`
 * is set the write of the draft's text, which a prompt with a bound file makes before its command, waits for
 * the case too, and is written down as 'write'.
 */
function gated(port: HostPort) {
  const order: string[] = []
  const held: { readonly move: TerminalMove; readonly answer: () => void; readonly refuse: (failure: unknown) => void }[] =
    []
  const writes: { readonly release: () => void }[] = []
  const gate = { holding: false, holdsWrite: false }
  const wrapped: HostPort = {
    ...port,
    openTerminalView: async (sessionId, grid, listener, opening, anchor) => {
      const view = await port.openTerminalView(sessionId, grid, listener, opening, anchor)
      return {
        ...view,
        move: (move) => {
          if (!gate.holding) return view.move(move)
          order.push('move')
          return new Promise<void>((resolve, reject) => {
            held.push({
              move,
              // 'answered' is written once the stand-in's call has settled, which is all the page can see of it.
              answer: () => {
                view.move(move).then(() => {
                  order.push('answered')
                  resolve()
                }, reject)
              },
              refuse: (failure) => {
                order.push('refused')
                reject(failure)
              }
            })
          })
        }
      }
    },
    draftSetText: (subject, sessionId, text, mark) => {
      if (!gate.holdsWrite) return port.draftSetText(subject, sessionId, text, mark)
      order.push('write')
      return new Promise((resolve, reject) => {
        writes.push({
          release: () => {
            port.draftSetText(subject, sessionId, text, mark).then(resolve, reject)
          }
        })
      })
    },
    composerSubmit: (params, opening, supersedes, mark) => {
      order.push('submit')
      return port.composerSubmit(params, opening, supersedes, mark)
    },
    composerSteer: (params, opening) => {
      order.push('steer')
      return port.composerSteer(params, opening)
    },
    composerQueue: (params, opening, mark) => {
      order.push('queue')
      return port.composerQueue(params, opening, mark)
    },
    composerInterrupt: (params, opening) => {
      order.push('interrupt')
      return port.composerInterrupt(params, opening)
    }
  }
  return { port: wrapped, order, held, writes, gate }
}

/** Where the terminal's window stands when a case begins, and whether the tray is open. */
type Place = 'at the live screen' | 'above, tray shut' | 'above, tray open'

/**
 * Opens the session on its terminal view. Where the window is to stand above the live screen, the tray's Up
 * takes it a page into the history and the page shows the way back; the tray is left open or shut as `place`
 * says. From then on every move of the view waits for the case, and what the host was sent before is forgotten.
 */
async function scene(place: Place) {
  const host = fakeHost()
  const calls = gated(host.port)
  const person = userEvent.setup()
  render(
    <AppProvider port={calls.port}>
      <OnSession sessionId={SESSION_MAIN} />
    </AppProvider>
  )
  await screen.findByText('Looking into why the reconnect test is flaky.')
  await person.click(await screen.findByRole('tab', { name: 'Terminal' }, { timeout: 8000 }))
  await screen.findAllByTestId('mobile-terminal-line', {}, { timeout: 8000 })
  if (place !== 'at the live screen') {
    await person.click(await screen.findByRole('button', { name: 'More keys and options' }, { timeout: 1500 }))
    await person.click(screen.getByRole('button', { name: 'Move the window up' }))
    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Back to the live screen' })).toBeInTheDocument()
    })
    if (place === 'above, tray shut') {
      await person.click(screen.getByRole('button', { name: 'More keys and options' }))
    }
  }
  calls.order.length = 0
  calls.gate.holding = true
  return { person, controls: host.controls, ...calls }
}

/** Lets what a press started, and what its answers set off, run in real time. */
async function quiet(): Promise<void> {
  await act(async () => {
    await new Promise<void>((done) => setTimeout(done, 30))
  })
}

/**
 * Types into the composer's field, and lets the settle time of the control that has taken the place
 * of Send pass, so the press that follows commits.
 */
async function written(person: Person, text: string): Promise<void> {
  await person.type(screen.getByLabelText('Message this session'), text)
  await act(async () => {
    await new Promise<void>((done) => setTimeout(done, SETTLE_MS + 50))
  })
}

/** One way to send from the terminal view, and what stays after it was held back. */
interface Way {
  readonly name: string
  readonly command: 'submit' | 'steer' | 'queue' | 'interrupt'
  readonly place: Place
  readonly press: (person: Person) => Promise<void>
  /** What the composer's field holds once a press that was held back has ended. */
  readonly field: string
}

const WAYS: readonly Way[] = [
  {
    name: "the composer's Send",
    command: 'submit',
    place: 'above, tray shut',
    press: async (person) => {
      await written(person, 'ls')
      await person.click(screen.getByRole('button', { name: 'Send' }))
    },
    field: 'ls'
  },
  {
    name: 'Steer',
    command: 'steer',
    place: 'above, tray shut',
    press: async (person) => {
      await written(person, 'ls')
      await person.click(screen.getByRole('button', { name: 'More ways to send' }))
      await person.click(screen.getByRole('button', { name: 'Steer' }))
    },
    field: 'ls'
  },
  {
    // Queue is the same send as Send and Steer, behind the same sheet.
    name: 'Queue',
    command: 'queue',
    place: 'above, tray shut',
    press: async (person) => {
      await written(person, 'ls')
      await person.click(screen.getByRole('button', { name: 'More ways to send' }))
      await person.click(screen.getByRole('button', { name: 'Queue' }))
    },
    field: 'ls'
  },
  {
    // In the terminal view Stop stands in the tray: the composer's own slot does not hold it.
    name: 'Stop',
    command: 'interrupt',
    place: 'above, tray open',
    press: async (person) => {
      await person.click(screen.getByTestId('composer-interrupt'))
    },
    field: ''
  }
]

describe("what the phone's composer and Stop send from a window above the live screen (KR-REQ-13.12, 13.18)", () => {
  for (const way of WAYS) {
    it(`${way.name} brings the window back to the live screen first, and sends once that move has answered`, async () => {
      const { person, order, held } = await scene(way.place)
      await way.press(person)
      // The return is made and not answered: the host has been sent nothing. The first call is waited for
      // and then read once, so a send that went at once fails here in these words, not at the time limit.
      await waitFor(() => {
        expect(order.length).toBeGreaterThan(0)
      })
      expect(order).toEqual(['move'])
      await quiet()
      expect(order).toEqual(['move'])
      expect(held.map((each) => each.move)).toEqual([expect.objectContaining({ live: true })])
      await act(async () => {
        held[0]?.answer()
      })
      await waitFor(() => {
        expect(order).toEqual(['move', 'answered', way.command])
      })
      // Sent once, and no second move.
      await quiet()
      expect(order).toEqual(['move', 'answered', way.command])
      expect(held).toHaveLength(1)
    })

    it(`${way.name} sends nothing where the move to the live screen is refused, and what was written stays`, async () => {
      const { person, order, held } = await scene(way.place)
      await way.press(person)
      await waitFor(() => {
        expect(order.length).toBeGreaterThan(0)
      })
      expect(order).toEqual(['move'])
      await act(async () => {
        held[0]?.refuse(REFUSED)
      })
      await waitFor(() => {
        expect(order).toEqual(['move', 'refused'])
      })
      await quiet()
      expect(order).toEqual(['move', 'refused'])
      // The refused move moved nothing: the window is still above the live screen.
      expect(screen.getByRole('button', { name: 'Back to the live screen' })).toBeInTheDocument()
      expect(screen.getByLabelText('Message this session')).toHaveValue(way.field)
      // The host was sent nothing, and the line a person reads says that and why: the page's own words,
      // not 'Refused by the host'.
      const line = screen.getByTestId('send-state')
      expect(line).toHaveTextContent(NOT_SENT)
      expect(line).not.toHaveTextContent('Refused by the host')
    })
  }

  it('sends once after one move where Send is pressed again while the move waits', async () => {
    const { person, order, held } = await scene('above, tray shut')
    await written(person, 'ls')
    await person.click(screen.getByRole('button', { name: 'Send' }))
    await waitFor(() => {
      expect(order.length).toBeGreaterThan(0)
    })
    expect(order).toEqual(['move'])
    // The first press is on its way, and Send is held back until it ends: the second press makes nothing.
    await person.click(screen.getByRole('button', { name: 'Send' }))
    await quiet()
    expect(order).toEqual(['move'])
    expect(held).toHaveLength(1)
    await act(async () => {
      held[0]?.answer()
    })
    await waitFor(() => {
      expect(order).toEqual(['move', 'answered', 'submit'])
    })
    await quiet()
    expect(order).toEqual(['move', 'answered', 'submit'])
  })

  it('says the send was not made, never that its outcome is unknown, where the move to the live screen failed so', async () => {
    const { person, order, held } = await scene('above, tray shut')
    await written(person, 'ls')
    await person.click(screen.getByRole('button', { name: 'Send' }))
    await waitFor(() => {
      expect(order.length).toBeGreaterThan(0)
    })
    expect(order).toEqual(['move'])
    await act(async () => {
      held[0]?.refuse({ code: 'OUTCOME_UNKNOWN', message: 'The host could not say.', retry: 'outcome_unknown' })
    })
    await quiet()
    expect(screen.getByTestId('send-state')).toHaveTextContent(NOT_SENT)
    // The page knows nothing went: the record is no unknown outcome, and what was written stays.
    expect(screen.getByTestId('send-state')).not.toHaveAttribute('data-state', 'unknown')
    expect(order).toEqual(['move', 'refused'])
    expect(screen.getByLabelText('Message this session')).toHaveValue('ls')
  })

  it('sends one interrupt after one move to the live screen where Stop is pressed again while the move waits', async () => {
    const { person, order, held } = await scene('above, tray open')
    await person.click(screen.getByTestId('composer-interrupt'))
    await waitFor(() => {
      expect(order.length).toBeGreaterThan(0)
    })
    expect(order).toEqual(['move'])
    await person.click(screen.getByTestId('composer-interrupt'))
    await quiet()
    expect(order).toEqual(['move'])
    expect(held).toHaveLength(1)
    await act(async () => {
      held[0]?.answer()
    })
    await waitFor(() => {
      expect(order).toEqual(['move', 'answered', 'interrupt'])
    })
    await quiet()
    expect(order).toEqual(['move', 'answered', 'interrupt'])
  })

  it("sends the composer's text with no move from a view that has ended, where its window was left above", async () => {
    // A view that has ended has no live screen to return to, in any position of its window: the composer's
    // command goes from it as it goes from a view at the live screen. This is meant, not an omission.
    const { person, order, held, controls } = await scene('above, tray shut')
    act(() => {
      controls.terminalViews[0]?.end('The session ended.')
    })
    await quiet()
    await written(person, 'ls')
    await person.click(screen.getByRole('button', { name: 'Send' }))
    await waitFor(() => {
      expect(order.length).toBeGreaterThan(0)
    })
    expect(order).toEqual(['submit'])
    expect(held).toEqual([])
  })

  it("sends the composer's text with no move while the view's link is being held again, where its window was left above", async () => {
    // A view that attaches again has no link yet, and the screen it drew before stays with its window above. As an
    // ended view has none, it has no live screen to return to: the composer's command goes with no move, as it goes
    // from a view at the live screen. This is meant, not an omission. It is a guard too.
    const { person, order, held, controls } = await scene('above, tray shut')
    // The link of the next opening is not given to the page until the case lets it go.
    controls.holdTerminalOpens()
    act(() => {
      controls.terminalViews[0]?.end('The connection went.')
    })
    await person.click(await screen.findByTestId('attach-again'))
    await waitFor(() => {
      expect(controls.terminalViews).toHaveLength(2)
    })
    await written(person, 'ls')
    await person.click(screen.getByRole('button', { name: 'Send' }))
    await waitFor(() => {
      expect(order.length).toBeGreaterThan(0)
    })
    expect(order).toEqual(['submit'])
    expect(held).toEqual([])
  })

  it("sends the composer's text with no move of the window while the window is at the live screen", async () => {
    const { person, order, held } = await scene('at the live screen')
    await written(person, 'ls')
    await person.click(screen.getByRole('button', { name: 'Send' }))
    await waitFor(() => {
      expect(order).toEqual(['submit'])
    })
    expect(held).toEqual([])
  })
})

/**
 * The session of a paired phone, on its terminal view, with a file bound to the draft and the window a page above the
 * live screen. From then on every move of the view waits for the case, and so does the write of the draft's text.
 */
async function boundFileScene() {
  const host = fakeHost()
  host.controls.reachAsPhone({ rights: RIGHTS, organisation: true })
  host.controls.pairedUploads.keep(SESSION_MAIN, handleOf('t-kept'))
  const calls = gated(host.port)
  const person = userEvent.setup({ applyAccept: false })
  render(
    <AppProvider port={calls.port} uploadPollMs={10}>
      <MobileApp surface="ios" storage={null} />
    </AppProvider>
  )
  await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
  await person.click(await screen.findByRole('button', { name: /Session 1/ }))
  await person.click(await screen.findByRole('tab', { name: 'Terminal' }, { timeout: 8000 }))
  await screen.findAllByTestId('mobile-terminal-line', {}, { timeout: 8000 })
  await waitFor(() => {
    expect(screen.getAllByTestId('m-upload')).toHaveLength(1)
  })
  await person.click(await screen.findByRole('button', { name: 'More keys and options' }, { timeout: 1500 }))
  await person.click(screen.getByRole('button', { name: 'Move the window up' }))
  await waitFor(() => {
    expect(screen.getByRole('button', { name: 'Back to the live screen' })).toBeInTheDocument()
  })
  await person.click(screen.getByRole('button', { name: 'More keys and options' }))
  calls.order.length = 0
  calls.gate.holding = true
  calls.gate.holdsWrite = true
  return { person, ...calls }
}

describe('what a prompt with a bound file on a paired host sends from a window above the live screen (KR-REQ-13.12)', () => {
  it('returns again before the prompt goes, where a drag put the window above while the draft was written', async () => {
    const { person, order, held, writes } = await boundFileScene()
    await written(person, 'read the file')
    await person.click(screen.getByRole('button', { name: /^Send/ }))
    // Moves are answered in the order they were made, one at a time, until the write of the draft's text is on its
    // way and held: where the page makes its return first, that one is answered here, and where it writes first, none is.
    let answered = 0
    const answerNext = async () => {
      if (held.length <= answered) return
      const next = answered
      answered += 1
      await act(async () => {
        held[next]?.answer()
      })
    }
    for (let step = 0; step < 100 && writes.length === 0; step += 1) {
      await answerNext()
      await quiet()
    }
    expect(writes).toHaveLength(1)
    // The person drags the window up again while the draft is being written.
    const moved = held.length
    await person.click(screen.getByRole('button', { name: 'More keys and options' }))
    await person.click(screen.getByRole('button', { name: 'Move the window up' }))
    expect(held.length, 'a move of the window was made').toBe(moved + 1)
    expect(held.at(-1)?.move).not.toHaveProperty('live')
    await act(async () => {
      writes[0]?.release()
    })
    for (let step = 0; step < 100 && !order.includes('submit'); step += 1) {
      await answerNext()
      await quiet()
    }
    expect(order).toContain('submit')
    // The prompt goes with the window at the live screen: the last move before it is a return, made after the drag
    // and answered, and the host is given nothing else between the two.
    expect(held.at(-1)?.move).toEqual(expect.objectContaining({ live: true }))
    expect(order.slice(-2)).toEqual(['answered', 'submit'])
  })
})
