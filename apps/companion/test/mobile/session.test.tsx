/**
 * The phone's session view shows only what it read for the session on screen.
 *
 * Every read's answer is kept with the session it was read for and shown only for that session,
 * from the first render after a change of session, and a read made for a session the view has left
 * is never shown. Before its first answer the conversation says it is reading, and a refused read
 * says so rather than calling the conversation empty.
 */

import { Profiler, type ReactNode } from 'react'
import { describe, expect, it, vi } from 'vitest'
import { act, cleanup, fireEvent, render, renderHook, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'

import { useRebind } from '../../src/app/drafts'
import { AppProvider } from '../../src/app/state'
import { fakeHost, LOST_CONTROL, terminalScreen, type HeldReads } from '../../src/host/fake'
import type { TerminalInput, TerminalMove } from '../../src/host/port'
import { receivedFailure } from '../../src/host/tauri'
import { DraftBook } from '../../src/model/draft-book'
import capacityRefusals from '../fixtures/capacity-refusals.json'
import tieRefusals from '../../../../tests/fixtures/tie-refusals.json'
import { watched } from '../live-regions'
import { SETTLE_MS } from '../../src/mobile/session/settle'
import { MobileSession } from '../../src/mobile/views/MobileSession'
import { useLifecycle } from '../../src/mobile/useLifecycle'
import { SLOW_MS, WAITING } from '../../src/terminal/modes'
import { useTerminalView } from '../../src/terminal/view'

const SESSION_MAIN = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const SESSION_BUILD = '8a7b6c50-22bb-4c3d-8e4f-000000000102'

/** The session view on its own, for one session, as the phone's shell renders it. */
function OnSession({ sessionId, android = false }: {
  readonly sessionId: string
  readonly android?: boolean
}): ReactNode {
  const lifecycle = useLifecycle(null)
  return (
    <MobileSession
      sessionId={sessionId}
      surface={android ? 'android' : 'ios'}
      lifecycle={lifecycle}
      connected={true}
      onBack={() => undefined}
    />
  )
}

/**
 * The same, with what the shell does for a draft that was kept from before: it binds the draft to its conversation
 * again once the host says where that conversation stands.
 */
function OnSessionThatRebinds({ sessionId }: { readonly sessionId: string }): ReactNode {
  useRebind(true)
  return <OnSession sessionId={sessionId} />
}

/** The same, for a route that names the terminal, which is then the first pane. */
function OnFirstPane({ sessionId }: { readonly sessionId: string }): ReactNode {
  const lifecycle = useLifecycle(null)
  return (
    <MobileSession
      sessionId={sessionId}
      surface="ios"
      initialPane="terminal"
      lifecycle={lifecycle}
      connected={true}
      onBack={() => undefined}
    />
  )
}

/**
 * A stand-in for the browser's ResizeObserver: it records what each observer watches, and a case says
 * that an element changed size to the observers that watch it.
 */
class SurfaceWatch {
  static all: SurfaceWatch[] = []
  readonly watched = new Set<Element>()

  constructor(private readonly callback: ResizeObserverCallback) {
    SurfaceWatch.all.push(this)
  }

  observe(element: Element): void {
    this.watched.add(element)
  }

  unobserve(element: Element): void {
    this.watched.delete(element)
  }

  disconnect(): void {
    this.watched.clear()
  }

  /** The observers that watch `element` now. */
  static watching(element: Element): SurfaceWatch[] {
    return SurfaceWatch.all.filter((each) => each.watched.has(element))
  }

  /** Says that `element` changed size, to every observer that watches it. */
  static say(element: Element): void {
    for (const each of SurfaceWatch.watching(element)) each.callback([], each)
  }
}

/** Puts the stand-in observer in the browser's place. Returns what puts the browser's back. */
function watchSurfaces(): () => void {
  SurfaceWatch.all = []
  vi.stubGlobal('ResizeObserver', SurfaceWatch)
  return () => {
    vi.unstubAllGlobals()
  }
}

/**
 * Gives the phone's view what jsdom does not measure: cells of 8 by 16 pixels (of the size `cell` holds at
 * each measure, which a case may change as the text changes size), 8 pixels of padding round the grid, and a
 * terminal surface of the size `surface` holds at each measure, which a case may change.
 * Returns what puts jsdom's own answers back.
 */
function measuredSurface(
  surface: { width: number; height: number },
  cell: { width: number; height: number } = { width: 8, height: 16 }
): () => void {
  const ownStyle = window.getComputedStyle.bind(window)
  const rects = vi.spyOn(Element.prototype, 'getBoundingClientRect').mockImplementation(function (
    this: Element
  ) {
    const text = this.textContent ?? ''
    if (this.getAttribute('aria-hidden') !== 'true' || !/^M+$/.test(text)) return new DOMRect()
    return DOMRect.fromRect({ x: 0, y: 0, width: text.length * cell.width, height: cell.height })
  })
  const widths = vi.spyOn(Element.prototype, 'clientWidth', 'get').mockImplementation(function (
    this: Element
  ) {
    return this.getAttribute('data-testid') === 'mobile-terminal' ? surface.width : 0
  })
  const heights = vi.spyOn(Element.prototype, 'clientHeight', 'get').mockImplementation(function (
    this: Element
  ) {
    return this.getAttribute('data-testid') === 'mobile-terminal' ? surface.height : 0
  })
  const styles = vi.spyOn(window, 'getComputedStyle').mockImplementation((element, pseudo) =>
    element.classList.contains('m-terminal-grid')
      ? ({
          paddingLeft: '8px',
          paddingRight: '8px',
          paddingTop: '8px',
          paddingBottom: '8px',
          borderLeftWidth: '0px',
          borderTopWidth: '0px',
          lineHeight: `${String(cell.height)}px`,
          fontSize: '12px'
        } as CSSStyleDeclaration)
      : ownStyle(element, pseudo)
  )
  return () => {
    rects.mockRestore()
    widths.mockRestore()
    heights.mockRestore()
    styles.mockRestore()
  }
}

/** Answers the held read at `index`, and lets everything that answer sets off run. */
async function answer(held: HeldReads, index: number): Promise<void> {
  await act(async () => {
    held.answer(index)
    await new Promise((resolve) => {
      setTimeout(resolve, 0)
    })
  })
}

async function made(held: HeldReads, count: number): Promise<void> {
  await waitFor(() => {
    expect(held.count).toBe(count)
  })
}

describe("the phone's session view keeps each read to its own session", () => {
  it('shows nothing of the session it has left, from the first render after the change', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    controls.presentTerminal('viewport', 'size_mismatch')
    // What the page shows at each commit, read as each commit is made.
    const commits: string[] = []
    const onSession = (sessionId: string) => (
      <AppProvider port={port}>
        <Profiler
          id="session"
          onRender={() => {
            commits.push(document.body.textContent ?? '')
          }}
        >
          <OnSession sessionId={sessionId} />
        </Profiler>
      </AppProvider>
    )
    const { rerender } = render(onSession(SESSION_MAIN))
    await person.click(await screen.findByRole('tab', { name: 'Terminal' }, { timeout: 8000 }))
    await person.click(await screen.findByRole('button', { name: 'More keys and options' }))
    expect(screen.getByTestId('terminal-presentation')).toHaveTextContent('Size differs')
    expect((await screen.findByTestId('terminal-presentation-whole')).textContent).toContain(
      "its size is not the session's"
    )
    await waitFor(() => {
      expect(screen.getByTestId('mobile-terminal').textContent).toContain('cargo test')
    })

    // Session 2's view publishes nothing, so nothing of it is shown either.
    controls.holdTerminalViews()
    commits.length = 0
    rerender(onSession(SESSION_BUILD))

    expect(commits.length).toBeGreaterThan(0)
    for (const text of commits) {
      expect(text).not.toContain('Size differs')
      expect(text).not.toContain("its size is not the session's")
      expect(text).not.toContain('cargo test')
    }
  })

  it('shows no conversation read for a session it has left', async () => {
    const { port, controls } = fakeHost()
    const held = controls.hold('agentSnapshot')
    const onSession = (sessionId: string) => (
      <AppProvider port={port}>
        <OnSession sessionId={sessionId} />
      </AppProvider>
    )
    const { rerender } = render(onSession(SESSION_MAIN))
    await made(held, 1)

    // The view changes session before the first read answers.
    rerender(onSession(SESSION_BUILD))
    await made(held, 2)

    // The build session's read finds its entry and reads on from after it before it is done.
    await answer(held, 1)
    await made(held, 3)
    await answer(held, 2)
    expect(await screen.findByText('Claude Code started.')).toBeInTheDocument()
    await answer(held, 0)
    expect(screen.queryByText('Looking into why the reconnect test is flaky.')).toBeNull()
    expect(screen.getByText('Claude Code started.')).toBeInTheDocument()
    held.release()
  })

  it('says it is reading the conversation before the first answer, not that it is empty', async () => {
    const { port, controls } = fakeHost()
    const held = controls.hold('agentSnapshot')
    render(
      <AppProvider port={port}>
        <OnSession sessionId={SESSION_MAIN} />
      </AppProvider>
    )
    await made(held, 1)

    expect(await screen.findByText('Reading the conversation…')).toBeInTheDocument()
    expect(screen.queryByText('No messages to show.')).toBeNull()
    // The read that finds the history reads on from after it before it is done.
    await answer(held, 0)
    await made(held, 2)
    expect(screen.getByText('Reading the conversation…')).toBeInTheDocument()
    await answer(held, 1)
    expect(screen.getByText('Looking into why the reconnect test is flaky.')).toBeInTheDocument()
    expect(screen.queryByText('Reading the conversation…')).toBeNull()
  })

  it('shows a refused read as a refusal, in the host’s words, not as an empty conversation', async () => {
    const { port } = fakeHost()
    render(
      <AppProvider
        port={{
          ...port,
          agentSnapshot: () =>
            Promise.reject({
              code: 'RESOURCE_UNAVAILABLE',
              message: 'This host cannot be contacted right now.',
              user_action: 'retry'
            })
        }}
      >
        <OnSession sessionId={SESSION_MAIN} />
      </AppProvider>
    )

    expect(await screen.findByText('This conversation could not be read')).toBeInTheDocument()
    expect(screen.getByText('This host cannot be contacted right now.')).toBeInTheDocument()
    expect(screen.queryByText('No messages to show.')).toBeNull()
  })

  // A refusal whose words say their own wait says it once: native code sends the words with an
  // action of `nothing`, and the banner adds no line of its own after them.
  it.each(Object.entries(capacityRefusals.agent_page))(
    'shows the whole text native code sent for a refused read, with no line of the page after it: %s',
    async (_kind, sent) => {
      const { port } = fakeHost()
      render(
        <AppProvider
          port={{
            ...port,
            sessionAgents: () =>
              Promise.reject(
                receivedFailure({
                  code: sent.code,
                  message: sent.message,
                  user_action: sent.user_action,
                  retry: 'transient'
                })
              )
          }}
        >
          <OnSession sessionId={SESSION_MAIN} />
        </AppProvider>
      )

      expect(await screen.findByText('This conversation could not be read')).toBeInTheDocument()
      expect(screen.getByText(sent.page)).toBeInTheDocument()
    }
  )

  it('shows a refusal that came with no words as a refusal, not as an empty conversation', async () => {
    const { port } = fakeHost()
    render(
      <AppProvider
        port={{
          ...port,
          agentSnapshot: () =>
            Promise.reject({ code: 'RESOURCE_UNAVAILABLE', message: '', user_action: 'retry' })
        }}
      >
        <OnSession sessionId={SESSION_MAIN} />
      </AppProvider>
    )

    expect(await screen.findByText('This conversation could not be read')).toBeInTheDocument()
    expect(screen.getByText('That did not work. Try again.')).toBeInTheDocument()
    expect(screen.queryByText('No messages to show.')).toBeNull()
  })

  it('shows the conversation it read when nothing changed in between', async () => {
    const { port } = fakeHost()
    render(
      <AppProvider port={port}>
        <OnSession sessionId={SESSION_MAIN} />
      </AppProvider>
    )
    expect(await screen.findByText('Looking into why the reconnect test is flaky.')).toBeInTheDocument()
  })
})

describe("the phone's composer and the conversation it writes to (KR-REQ-13.12)", () => {
  /** The session on its conversation, with the field filled and Send pressed. */
  async function sendOn(port: Parameters<typeof AppProvider>[0]['port'], text: string) {
    const person = userEvent.setup()
    render(
      <AppProvider port={port}>
        <OnSession sessionId={SESSION_MAIN} />
      </AppProvider>
    )
    const field = await screen.findByLabelText('Message this session')
    await person.type(field, text)
    await person.click(screen.getByRole('button', { name: 'Send' }))
    return field
  }

  it('moves on from the draft field with Control-Tab and back with Control-Shift-Tab, and leaves it Tab (KR-REQ-13.19)', async () => {
    const person = userEvent.setup()
    const { port } = fakeHost()
    render(
      <AppProvider port={port}>
        <OnSession sessionId={SESSION_MAIN} />
      </AppProvider>
    )
    const field = await screen.findByLabelText('Message this session')
    await person.type(field, 'ls')
    // The stops after the field, in the page's order: the controls of the composer's row.
    const stops = [
      screen.getByRole('button', { name: 'Attach a photo or file' }),
      screen.getByRole('button', { name: 'Send' }),
      ...screen.queryAllByRole('button', { name: 'More ways to send' })
    ]
    // The page's order is the platform's own: Tab walks every stop forward, and Shift-Tab every stop back.
    field.focus()
    for (const stop of stops) {
      await person.tab()
      expect(stop).toHaveFocus()
    }
    for (const stop of stops.slice(0, -1).reverse()) {
      await person.tab({ shift: true })
      expect(stop).toHaveFocus()
    }
    await person.tab({ shift: true })
    expect(field).toHaveFocus()
    // The stop before the field, where the platform's Shift-Tab goes (a stop that stands earlier in the page).
    await person.tab({ shift: true })
    const before = document.activeElement as HTMLElement
    expect(before).not.toBe(field)
    expect(stops).not.toContain(before)
    expect(before.compareDocumentPosition(field)).toBe(Node.DOCUMENT_POSITION_FOLLOWING)

    // The chord's default is prevented and the field moves the focus itself; a browser does
    // nothing with Control-Tab in a field. Control-Tab goes to the first stop after the field, as Tab does.
    field.focus()
    expect(fireEvent.keyDown(field, { key: 'Tab', code: 'Tab', ctrlKey: true })).toBe(false)
    expect(stops[0]).toHaveFocus()
    // Control-Shift-Tab goes to the stop before the field, as Shift-Tab does.
    field.focus()
    expect(fireEvent.keyDown(field, { key: 'Tab', code: 'Tab', ctrlKey: true, shiftKey: true })).toBe(false)
    expect(before).toHaveFocus()
    // Tab and Shift-Tab are the platform's.
    field.focus()
    expect(fireEvent.keyDown(field, { key: 'Tab', code: 'Tab' })).toBe(true)
    expect(fireEvent.keyDown(field, { key: 'Tab', code: 'Tab', shiftKey: true })).toBe(true)
    expect(field).toHaveFocus()
    expect(field).toHaveValue('ls')
  })

  // The field takes the frame's width, but its height can change by style alone (the form, the keyboard, the window's
  // height) while a frame that is held at a height stays as it is. Only a watch of the field itself tells that, so the
  // field is watched as well as its frame.
  it("fits the field again when only the field changes size, which its frame's watch does not tell (KR-REQ-13.19)", async () => {
    const restoreObserver = watchSurfaces()
    try {
      const { port } = fakeHost()
      render(
        <AppProvider port={port}>
          <OnSession sessionId={SESSION_MAIN} />
        </AppProvider>
      )
      const field = await screen.findByLabelText('Message this session')
      const frame = field.parentElement
      if (frame === null) throw new Error('the field has no frame')
      expect(frame).toHaveClass('ms-field')
      expect(SurfaceWatch.watching(frame).length).toBeGreaterThan(0)
      expect(SurfaceWatch.watching(field).length).toBeGreaterThan(0)

      // The page has no layout: the field is given a line of 20 px and no padding or border, so that a fit has a height to give.
      field.style.lineHeight = '20px'
      field.style.padding = '0px'
      field.style.borderWidth = '0px'
      act(() => {
        SurfaceWatch.say(field)
      })
      expect(field.style.height).toBe('20px')

      // The line grows by style alone, and only the field is told that its size changed.
      field.style.lineHeight = '30px'
      act(() => {
        SurfaceWatch.say(field)
      })
      expect(field.style.height).toBe('30px')
    } finally {
      restoreObserver()
    }
  })

  it('keeps every other reason Send is held back beside the field', async () => {
    const { port } = fakeHost()
    // The one answer that means nobody knows what became of a submission.
    const uncertain = {
      ...port,
      composerSubmit: () =>
        Promise.reject({
          code: 'OUTCOME_UNKNOWN',
          message: 'The host did not say what became of it.',
          user_action: 'ask'
        })
    }
    const field = await sendOn(uncertain, 'ls')
    const reason = await screen.findByText(/no confirmed outcome yet/)
    expect(field).toHaveAttribute('aria-describedby', reason.id)
    expect(screen.getByRole('button', { name: 'Send' })).toBeDisabled()
    // The reason comes before the field's line, above it, where the composer yields first.
    expect(reason.compareDocumentPosition(field) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
  })

  it('says a send the host cannot take now was not taken, and keeps what was typed', async () => {
    const { port } = fakeHost()
    // A transient code is the host saying it cannot take the send now; it is not a refusal.
    const forNow = {
      ...port,
      composerSubmit: () =>
        Promise.reject({
          code: 'RESOURCE_UNAVAILABLE',
          message: 'The host cannot take that now.',
          user_action: 'retry',
          retry: 'transient'
        })
    }
    const field = await sendOn(forNow, 'ls')
    expect(await screen.findByText('Not taken for now')).toBeInTheDocument()
    expect(field).toHaveValue('ls')
  })

  it('ends a send as unknown when the host says so by the category of its code, and not only by the code', async () => {
    const { port } = fakeHost()
    const ends = vi.spyOn(DraftBook.prototype, 'endSend')
    // A code this page has no word for, in the category the protocol gives only to a host that
    // cannot say what became of a send. The category is what native code hands over with the code.
    const uncertain = {
      ...port,
      composerSubmit: () =>
        Promise.reject({
          code: 'A_CODE_FROM_A_NEWER_HOST',
          message: 'The host did not say what became of it.',
          user_action: 'ask',
          retry: 'outcome_unknown'
        })
    }
    const field = await sendOn(uncertain, 'ls')
    expect(await screen.findByText(/no confirmed outcome yet/)).toBeInTheDocument()
    // The draft keeps its uncertain-send state: the book is told the send ended as unknown.
    expect(ends.mock.calls.map((call) => call[1])).toEqual(['unknown'])
    expect(field).toHaveValue('ls')
  })

  it('asks before sending a draft to a conversation that moved on while it was written', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    const sent: string[] = []
    render(
      <AppProvider
        port={{
          ...port,
          composerSubmit: (params) => {
            sent.push(params.target.binding_revision)
            return port.composerSubmit(params)
          }
        }}
      >
        <OnSession sessionId={SESSION_MAIN} />
      </AppProvider>
    )
    await screen.findByText('Looking into why the reconnect test is flaky.')
    await person.type(await screen.findByLabelText('Message this session'), 'Keep the timer')

    // The agent moves to another conversation, and the view reads it again, as it does when the
    // host is heard from.
    controls.records.moveBinding(SESSION_MAIN)
    act(() => {
      controls.setConnected(true)
    })
    await waitFor(() => {
      expect(screen.getByText(/The conversation changed since this was written/)).toBeInTheDocument()
    })
    expect(screen.getByRole('button', { name: 'Send' })).toBeDisabled()
    expect(screen.getByLabelText('Message this session')).toHaveValue('Keep the timer')

    await person.click(await screen.findByTestId('composer-retarget'))
    // The field and Send are drawn again for the new conversation. A person cannot press a control that is off, and
    // takes no press on one that took its place a moment ago: wait for the field and for Send to be on, find Send
    // again, and let the settle time pass on a clock of this case's own before the press (as the case below does).
    await screen.findByLabelText('Message this session')
    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Send' })).toBeEnabled()
    })
    let now = performance.now()
    const clock = vi.spyOn(performance, 'now').mockImplementation(() => now)
    now += SETTLE_MS + 50
    const send = await screen.findByRole('button', { name: 'Send' })
    const sendBefore = send.hasAttribute('disabled') ? 'off' : 'on'
    // The button that kept the draft for the new conversation left the page with the focus, so the focus stands on the
    // body. The test's document fires a blur at the window when the focus moves from the body to an element, and a
    // browser does not; a blur at the window ends a press that is under way (a window that is lost while a finger is
    // down), and the click that follows then has no press behind it. The field takes the focus first, as a person's tap
    // in the message does, so that the press on Send meets no such blur.
    act(() => {
      screen.getByLabelText('Message this session').focus()
    })
    try {
      // Focus the field first. The test document fires a window blur when focus leaves the body.
      act(() => {
        screen.getByLabelText('Message this session').focus()
      })
      await person.click(send)
    } finally {
      clock.mockRestore()
    }
    await waitFor(() => {
      // What the page says of the send and the stand-in store's record of it, so that a failure names its own cause.
      const lines = [
        ...Array.from(document.querySelectorAll('[role="status"]'), (line) => (line.textContent ?? '').trim()),
        (screen.queryByTestId('send-state')?.textContent ?? '').trim(),
        (screen.queryByTestId('press-dropped')?.textContent ?? '').trim()
      ].filter((line) => line !== '')
      const calls = controls.drafts.calls.map((call) => call.kind).join(', ')
      const stored = controls.drafts
        .all()
        .map(
          (held) =>
            `${held.id} version ${held.revision} ${held.state} binding ${held.agentBindingRevision ?? 'none'}${held.copyOf === null ? '' : ` copy of ${held.copyOf}`}`
        )
        .join('; ')
      expect(
        sent,
        `Send before the press: ${sendBefore}; status lines: ${JSON.stringify(lines)}; the store's calls: [${calls}]; the store holds: [${stored}]`
      ).toEqual(['5'])
    })
  })

  it('writes a new draft to the conversation the agent is in after a send, even if it moved since', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    const sent: string[] = []
    render(
      <AppProvider
        port={{
          ...port,
          composerSubmit: (params) => {
            sent.push(params.target.binding_revision)
            return port.composerSubmit(params)
          }
        }}
      >
        <OnSession sessionId={SESSION_MAIN} />
      </AppProvider>
    )
    await screen.findByText('Looking into why the reconnect test is flaky.')
    await person.type(screen.getByLabelText('Message this session'), 'First')
    await person.click(screen.getByRole('button', { name: 'Send' }))
    await waitFor(() => {
      expect(screen.getByLabelText('Message this session')).toHaveValue('')
    })
    expect(sent).toHaveLength(1)

    // The settle time is read on a clock of this case's own, which stands still until the case moves it: the press
    // lies inside the time however long the page takes to draw and to be queried.
    let now = performance.now()
    const clock = vi.spyOn(performance, 'now').mockImplementation(() => now)

    // The composer is empty and still names the conversation it was written for. The agent moves
    // on, and the view has read that before anything more is typed.
    const read = controls.hold('agentCapabilities')
    controls.records.moveBinding(SESSION_MAIN)
    act(() => {
      controls.setConnected(true)
    })
    await made(read, 1)
    await answer(read, 0)

    // The answer gave the place back to Send, which takes no press for the settle time. A press inside
    // that time says so and sends nothing; the draft stays in the field.
    const field = screen.getByLabelText('Message this session')
    await person.type(field, 'S')
    expect(screen.queryByText(/The conversation changed since this was written/)).toBeNull()
    expect(screen.getByRole('button', { name: 'Send' })).toBeEnabled()
    await person.click(screen.getByRole('button', { name: 'Send' }))
    expect(screen.getByTestId('press-dropped').textContent).toBe('That press did nothing: the button had just changed.')
    expect(sent).toHaveLength(1)
    expect(field).toHaveValue('S')

    // After the settle time, on this case's own clock, the same press writes the new draft.
    await person.type(field, 'econd')
    now += SETTLE_MS + 50
    await person.click(screen.getByRole('button', { name: 'Send' }))
    await waitFor(() => {
      expect(sent).toHaveLength(2)
    })
    expect(sent[1]).not.toEqual(sent[0])
    expect(screen.getByTestId('press-dropped').textContent).toBe('')
    clock.mockRestore()
  })

  it('keeps a draft written before the agent was read to the first conversation it learns', async () => {
    const { port, controls } = fakeHost()
    // No draft is typed before the agent is read: the conversation has no field until then. A draft that was kept from
    // before is another matter: the device's store holds it for this session with no binding, as it does for a draft
    // that was written before this device knew which conversation the agent was in.
    controls.drafts.save({
      id: null,
      expectedRevision: null,
      sessionId: SESSION_MAIN,
      applicationInstanceId: null,
      agentBindingRevision: null,
      state: 'open',
      text: 'Written early',
      attachments: []
    })
    const held = controls.hold('agentSnapshot')
    render(
      <AppProvider port={port}>
        <OnSessionThatRebinds sessionId={SESSION_MAIN} />
      </AppProvider>
    )
    await made(held, 1)
    expect(screen.queryByLabelText('Message this session')).toBeNull()
    held.release()
    await screen.findByText('Looking into why the reconnect test is flaky.')
    // The agent is read: the draft stands in the field, and Send is on once the draft is bound to the conversation.
    await waitFor(() => {
      expect(screen.getByLabelText('Message this session')).toHaveValue('Written early')
    })
    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Send' })).toBeEnabled()
    })

    controls.records.moveBinding(SESSION_MAIN)
    act(() => {
      controls.setConnected(true)
    })
    await waitFor(() => {
      expect(screen.getByText(/The conversation changed since this was written/)).toBeInTheDocument()
    })
    expect(screen.getByRole('button', { name: 'Send' })).toBeDisabled()
  })

  it('says why the agent will not take a prompt, in its own words', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    controls.records.suspend(SESSION_MAIN, 'The conversation changed outside this host.')
    render(
      <AppProvider port={port}>
        <OnSession sessionId={SESSION_MAIN} />
      </AppProvider>
    )
    await screen.findByText('Looking into why the reconnect test is flaky.')
    await person.type(screen.getByLabelText('Message this session'), 'go on')
    expect(await screen.findByText('The conversation changed outside this host.')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Send' })).toBeDisabled()
  })

  // The refusal of an agent that two packages of different publishers recognise equally well, read
  // from `tests/fixtures/tie-refusals.json`, the file the worker's own case holds the host's words
  // to: these cases show how the phone presents the host's text; they do not run the host.
  const TIE = tieRefusals.ties.two_publishers.refusal

  it("says why no package takes a prompt, in the host's own words, as the desktop does (KR-REQ-12.23)", async () => {
    const person = userEvent.setup()
    const { port } = fakeHost()
    render(
      <AppProvider
        port={{
          ...port,
          sessionAgents: async (...args) => {
            const read = await port.sessionAgents(...args)
            const instances = read.instances.instances.map((each) => ({
              ...each,
              plugin_id: null,
              refusal: TIE
            }))
            return { ...read, instances: { ...read.instances, instances } }
          }
        }}
      >
        <OnSession sessionId={SESSION_MAIN} />
      </AppProvider>
    )
    await screen.findByText('Looking into why the reconnect test is flaky.')
    await person.type(screen.getByLabelText('Message this session'), 'go on')
    expect(
      await screen.findByText(`No package is bound to this agent. The host says ${TIE}.`)
    ).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Send' })).toBeDisabled()
    expect(screen.queryByText('No agent is running in this session.')).toBeNull()
  })

  it('says no package recognised an agent that the host said nothing of', async () => {
    const person = userEvent.setup()
    const { port } = fakeHost()
    render(
      <AppProvider
        port={{
          ...port,
          sessionAgents: async (...args) => {
            const read = await port.sessionAgents(...args)
            const instances = read.instances.instances.map((each) => ({
              ...each,
              plugin_id: null,
              refusal: null
            }))
            return { ...read, instances: { ...read.instances, instances } }
          }
        }}
      >
        <OnSession sessionId={SESSION_MAIN} />
      </AppProvider>
    )
    await screen.findByText('Looking into why the reconnect test is flaky.')
    await person.type(screen.getByLabelText('Message this session'), 'go on')
    expect(await screen.findByText('No package recognised this agent.')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Send' })).toBeDisabled()
  })

  // The host's read of a session whose agent no package took, the refusal as the host wrote it.
  const tiedAgent = (port: ReturnType<typeof fakeHost>['port']) => ({
    ...port,
    sessionAgents: async (...args: Parameters<typeof port.sessionAgents>) => {
      const read = await port.sessionAgents(...args)
      const instances = read.instances.instances.map((each) => ({ ...each, plugin_id: null, refusal: TIE }))
      return { ...read, instances: { ...read.instances, instances } }
    }
  })
  const TIE_NOTICE = `No package is bound to this agent. The host says ${TIE}.`

  it('keeps the tie notice beside Send (KR-REQ-12.23)', async () => {
    const person = userEvent.setup()
    const { port } = fakeHost()
    render(
      <AppProvider port={tiedAgent(port)}>
        <OnSession sessionId={SESSION_MAIN} />
      </AppProvider>
    )
    const field = await screen.findByLabelText('Message this session')
    await person.type(field, 'go on')
    const notice = await screen.findByText(TIE_NOTICE)
    expect(field).toHaveAttribute('aria-describedby', notice.id)
    expect(screen.getByRole('button', { name: 'Send' })).toBeDisabled()
    expect(screen.queryByText('No agent is running in this session.')).toBeNull()
  })

  it('says the empty draft’s own words to a screen reader only, after the tie notice (KR-REQ-12.23)', async () => {
    const { port } = fakeHost()
    render(
      <AppProvider port={tiedAgent(port)}>
        <OnSession sessionId={SESSION_MAIN} />
      </AppProvider>
    )
    const field = await screen.findByLabelText('Message this session')
    expect(field).toHaveValue('')
    // What a person who asks for the field's description is told: both texts, in these words, the tie first.
    const notice = await screen.findByText(TIE_NOTICE)
    expect(field).toHaveAccessibleDescription(`${TIE_NOTICE} Write something to send.`)
    expect(notice).toHaveClass('m-hint')
    // The class is the page's own name for words that stand in the reading order and out of sight.
    const own = screen.getByText('Write something to send.')
    expect(own).toHaveClass('visually-hidden')
    expect(field).toHaveAttribute('aria-describedby', `${notice.id} ${own.id}`)
    expect(screen.getByRole('button', { name: 'Send' })).toBeDisabled()
  })

  it('says the tie before the empty draft’s own words (KR-REQ-12.23)', async () => {
    const { port } = fakeHost()
    render(
      <AppProvider port={tiedAgent(port)}>
        <OnSession sessionId={SESSION_MAIN} />
      </AppProvider>
    )
    const field = await screen.findByLabelText('Message this session')
    expect(field).toHaveValue('')
    const notice = await screen.findByText(TIE_NOTICE)
    // The empty draft's own words follow the notice, each in its own line, and both describe the field:
    // a person is told the tie, then the words, and both are in the page in these words.
    const own = screen.getByText('Write something to send.')
    expect(field).toHaveAccessibleDescription(`${TIE_NOTICE} Write something to send.`)
    expect(notice.compareDocumentPosition(own) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
    expect(field).toHaveAttribute('aria-describedby', `${notice.id} ${own.id}`)
    expect(screen.getByRole('button', { name: 'Send' })).toBeDisabled()
  })
})

describe("the phone's raw terminal view (KR-REQ-08.02, 13.18)", () => {
  /**
   * Opens the terminal view. By default the terminal's words must come and the tray must open, or the
   * case fails here. A case that stands in a state where the terminal shows nothing (its view held
   * back, or no host connection) says so with `terminalShows: false`: it waits for no words, and opens
   * the tray where there is one. A case in which the host cannot answer whether it serves a conversation
   * (no host connection) says `byRoute: true`: the switch row is not there to press, so the route names
   * the terminal.
   */
  async function onTerminal(
    port: Parameters<typeof AppProvider>[0]['port'],
    { terminalShows = true, byRoute = false, android = false } = {}
  ) {
    const person = userEvent.setup()
    render(
      <AppProvider port={port}>
        {byRoute ? <OnFirstPane sessionId={SESSION_MAIN} /> : <OnSession sessionId={SESSION_MAIN} android={android} />}
      </AppProvider>
    )
    if (!byRoute) {
      // The row appears once the host has said whether it serves a conversation, as a loaded machine allows.
      await person.click(await screen.findByRole('tab', { name: 'Terminal' }, { timeout: 8000 }))
    }
    // The tray holds the window's moves and what the view says of itself. A view that is not shown
    // yet has no tray to open: its first words are waited for, as long as a loaded machine needs, so
    // a key pressed next does not land on the tab that was pressed (an arrow key moves the view). A
    // terminal or an opener that does not come fails the case here, not at a later find.
    if (terminalShows) {
      await screen.findAllByTestId('mobile-terminal-line', {}, { timeout: 8000 })
      await person.click(await screen.findByRole('button', { name: 'More keys and options' }, { timeout: 1500 }))
    } else {
      const more = await screen.findByRole('button', { name: 'More keys and options' }, { timeout: 1500 }).catch(() => null)
      if (more !== null) await person.click(more)
    }
    return person
  }

  it('draws the screen as text, each piece at its column, in the same words as the desktop', async () => {
    const { port } = fakeHost()
    await onTerminal(port)
    await waitFor(() => {
      expect(screen.getAllByTestId('mobile-terminal-line')).toHaveLength(8)
    })
    const lines = screen.getAllByTestId('mobile-terminal-line').map((line) => line.textContent)
    expect(lines[0]).toBe('$ cargo test -p kr-client\n')
    expect(lines[3]).toBe('ok    done\n')
    // Each piece is a box of exactly its cells that cuts what it holds at its edges, so no glyph,
    // an italic one's overhang included, reaches the cells beside it.
    const pieces = Array.from(
      screen.getAllByTestId('mobile-terminal-line')[3]?.querySelectorAll<HTMLElement>('[data-cells]') ?? []
    )
    expect(pieces.map((piece) => [piece.textContent, piece.style.width])).toEqual([
      ['ok', '2ch'],
      ['  ', '2ch'],
      ['done', '4ch']
    ])
    for (const piece of pieces) {
      expect(piece.style.display).toBe('inline-block')
      expect(piece.style.overflow).toBe('hidden')
    }
    const statement = screen.getByTestId('terminal-presentation')
    expect(statement).toHaveTextContent('Compatibility')
    expect(statement).toHaveAccessibleName(/the terminal profile its client declared is not one this build has qualified/)
    expect(screen.getByTestId('mobile-terminal')).toHaveAttribute('aria-busy', 'false')
  })

  it("colours a selection in the session's selection colours, and a new palette's replace them", async () => {
    const { port, controls } = fakeHost()
    await onTerminal(port)
    await waitFor(() => {
      expect(screen.getAllByTestId('mobile-terminal-line')).toHaveLength(8)
    })
    const grid = screen.getByTestId('mobile-terminal').querySelector<HTMLElement>('.m-terminal-grid')
    const name = grid?.getAttribute('data-terminal-grid') ?? ''
    expect(name).not.toBe('')
    /** Every selection rule the grid carries. */
    const rules = () =>
      Array.from(grid?.querySelectorAll('style[data-terminal-selection]') ?? []).map((rule) => rule.textContent)
    // One rule, for this grid alone, in the palette's selection colours.
    expect(rules()).toHaveLength(1)
    expect(rules()[0]).toContain(`[data-terminal-grid="${name}"] ::selection`)
    expect(rules()[0]).toContain('background-color: #315e4a')
    expect(rules()[0]).toContain('color: #ffffff')

    const palette = terminalScreen(SESSION_MAIN, { columns: 80, rows: 8 }).palette
    act(() => {
      controls.terminalViews[0]?.show({
        palette: {
          ...palette,
          selection_background: { red: 0x12, green: 0x34, blue: 0x56 },
          selection_foreground: { red: 0xfe, green: 0xdc, blue: 0xba }
        }
      })
    })
    expect(rules()).toHaveLength(1)
    expect(rules()[0]).toContain('background-color: #123456')
    expect(rules()[0]).toContain('color: #fedcba')
    expect(rules()[0]).not.toContain('#315e4a')
  })

  it('says it is attaching before its view has attached, and draws nothing', async () => {
    const { port, controls } = fakeHost()
    controls.holdTerminalViews()
    await onTerminal(port, { terminalShows: false })
    await waitFor(() => {
      expect(controls.terminalViews).toHaveLength(1)
    })
    expect(screen.getByTestId('terminal-presentation').textContent).toBe(
      'Attaching to this session…'
    )
    expect(screen.queryAllByTestId('mobile-terminal-line')).toEqual([])
    expect(screen.getByTestId('mobile-terminal')).toHaveAttribute('aria-busy', 'true')
  })

  it('closes its view when the person goes back to the conversation', async () => {
    const { port, controls } = fakeHost()
    const person = await onTerminal(port)
    await waitFor(() => {
      expect(controls.terminalViews).toHaveLength(1)
    })
    await person.click(screen.getByRole('tab', { name: 'Chat' }))
    await waitFor(() => {
      expect(controls.terminalViews[0]?.closed).toBe(true)
    })
  })

  it('warns of cells left blank, rows cut short and a shortened screen, in the desktop words', async () => {
    const { port, controls } = fakeHost()
    await onTerminal(port)
    await waitFor(() => {
      expect(screen.getAllByTestId('mobile-terminal-line')).toHaveLength(8)
    })
    expect(screen.getByTestId('substituted-count').textContent).toBe('1 left blank')
    expect(screen.queryByTestId('rows-truncated')).toBeNull()
    expect(screen.queryByTestId('screen-degraded')).toBeNull()
    const whole = terminalScreen(SESSION_MAIN, { columns: 80, rows: 8 })
    act(() => {
      controls.terminalViews[0]?.show({
        ...whole,
        degraded: true,
        replaced: 3,
        lines: whole.lines.map((line, index) => (index === 1 ? { ...line, truncated: true } : line))
      })
    })
    expect(screen.getByTestId('substituted-count').textContent).toBe('3 left blank')
    expect(screen.getByTestId('rows-truncated').textContent).toBe('Rows cut short')
    expect(screen.getByTestId('screen-degraded').textContent).toBe('Shortened by the session')

    // A piece the phone draws as blank cells is counted with the ones native code left blank.
    const first = whole.lines[0]?.pieces[0]
    if (first === undefined) throw new Error('the scripted screen has a piece')
    act(() => {
      controls.terminalViews[0]?.show({
        ...whole,
        replaced: 3,
        lines: whole.lines.map((line, index) =>
          index === 6 ? { ...line, pieces: [{ ...first, column: 0, cells: 2, text: '\u{4e2d}' }] } : line
        )
      })
    })
    expect(screen.getByTestId('substituted-count').textContent).toBe('4 left blank')
  })

  it('keeps the last frame while it waits, busy at once and saying so only after a moment', async () => {
    const { port, controls } = fakeHost()
    await onTerminal(port)
    await waitFor(() => {
      expect(screen.getAllByTestId('mobile-terminal-line')).toHaveLength(8)
    })
    act(() => {
      controls.terminalViews[0]?.wait()
    })
    expect(screen.getByTestId('mobile-terminal')).toHaveAttribute('aria-busy', 'true')
    expect(screen.queryByTestId('terminal-position')?.textContent ?? '').not.toBe(WAITING)
    await waitFor(
      () => {
        expect(screen.getByTestId('terminal-position').textContent).toBe(WAITING)
      },
      { timeout: SLOW_MS * 20 }
    )
    expect(screen.getAllByTestId('mobile-terminal-line')[0]?.textContent).toBe(
      '$ cargo test -p kr-client\n'
    )
    act(() => {
      controls.terminalViews[0]?.show()
    })
    expect(screen.queryByTestId('terminal-position')).toBeNull()
    expect(screen.getByTestId('mobile-terminal')).toHaveAttribute('aria-busy', 'false')
  })

  it('attaches once the host connection comes back and the session is open, and not before', async () => {
    const { port, controls } = fakeHost()
    controls.setConnected(false)
    await onTerminal(port, { terminalShows: false, byRoute: true })
    // The host could not open the session, so there is no view to refuse: nothing is attached.
    expect(controls.terminalViews).toHaveLength(0)
    act(() => {
      controls.setConnected(true)
    })
    await waitFor(() => {
      expect(controls.terminalViews).toHaveLength(1)
    })
    await waitFor(() => {
      expect(screen.getAllByTestId('mobile-terminal-line')).toHaveLength(8)
    })
  })

  it('opens again when the host connection comes back after the view was refused', async () => {
    const { port, controls } = fakeHost()
    await onTerminal(port)
    await waitFor(() => {
      expect(screen.getAllByTestId('mobile-terminal-line')).toHaveLength(8)
    })
    act(() => {
      controls.terminalViews[0]?.end('This session could not be reached: the host went away.')
    })
    expect(await screen.findByText(/This session could not be reached/)).toBeInTheDocument()
    act(() => {
      // The connection was lost and comes back: an unchanged state is no coming back.
      controls.setConnected(false)
      controls.setConnected(true)
    })
    await waitFor(() => {
      expect(controls.terminalViews).toHaveLength(2)
    })
    await waitFor(() => {
      expect(screen.getAllByTestId('mobile-terminal-line')).toHaveLength(8)
    })
    expect(screen.queryByText(/This session could not be reached/)).toBeNull()
  })

  it('reports the grid a pinch leaves it with', async () => {
    // jsdom lays nothing out, so the few measurements the view takes are given here: a surface
    // 336 pixels wide and 420 high, 8 pixels of padding around the grid, and cells of 8 by 16
    // pixels at the unscaled size, which grow with the zoom as the font does. The pane around the
    // surface measures nothing: the grid is what the surface shows.
    const ownStyle = window.getComputedStyle.bind(window)
    const zoomOf = (element: Element) =>
      Number(
        element.closest<HTMLElement>('[data-testid="mobile-terminal"]')?.style.getPropertyValue('--zoom') ||
          1
      )
    // Every other element measures nothing, as jsdom's own answer is.
    const rects = vi.spyOn(Element.prototype, 'getBoundingClientRect').mockImplementation(function (
      this: Element
    ) {
      const text = this.textContent ?? ''
      if (this.getAttribute('aria-hidden') !== 'true' || !/^M+$/.test(text)) return new DOMRect()
      const zoom = zoomOf(this)
      return DOMRect.fromRect({ x: 0, y: 0, width: text.length * 8 * zoom, height: 16 * zoom })
    })
    const widths = vi.spyOn(Element.prototype, 'clientWidth', 'get').mockImplementation(function (
      this: Element
    ) {
      return this.getAttribute('data-testid') === 'mobile-terminal' ? 336 : 0
    })
    const heights = vi.spyOn(Element.prototype, 'clientHeight', 'get').mockImplementation(function (
      this: Element
    ) {
      return this.getAttribute('data-testid') === 'mobile-terminal' ? 420 : 0
    })
    const styles = vi.spyOn(window, 'getComputedStyle').mockImplementation((element, pseudo) =>
      element.classList.contains('m-terminal-grid')
        ? ({
            paddingLeft: '8px',
            paddingRight: '8px',
            paddingTop: '8px',
            paddingBottom: '8px'
          } as CSSStyleDeclaration)
        : ownStyle(element, pseudo)
    )
    try {
      const { port, controls } = fakeHost()
      await onTerminal(port)
      await waitFor(() => {
        expect(screen.getAllByTestId('mobile-terminal-line').length).toBeGreaterThan(0)
      })
      // 320 pixels across and 404 down, in cells of 8 by 16.
      expect(controls.terminalViews[0]?.grids.at(-1)).toEqual({ columns: 40, rows: 25 })

      const surface = screen.getByTestId('mobile-terminal')
      const finger = (type: string, pointerId: number, clientX: number) => {
        act(() => {
          surface.dispatchEvent(
            new PointerEvent(type, { bubbles: true, pointerId, pointerType: 'touch', clientX, clientY: 100 })
          )
        })
      }
      // Two fingers 100 pixels apart move to 160: a pinch outwards to 1.6 times, which leaves the
      // text at the step nearest that.
      finger('pointerdown', 1, 100)
      finger('pointerdown', 2, 200)
      finger('pointermove', 2, 260)
      finger('pointerup', 2, 260)
      finger('pointerup', 1, 100)
      expect(await screen.findByText('Zoom 150%')).toBeInTheDocument()
      // Cells of 12 by 24 now: 26 across and 16 down.
      await waitFor(() => {
        expect(controls.terminalViews[0]?.grids.at(-1)).toEqual({ columns: 26, rows: 16 })
      })
      expect(controls.terminalViews).toHaveLength(1)
    } finally {
      rects.mockRestore()
      widths.mockRestore()
      heights.mockRestore()
      styles.mockRestore()
    }
  })

  // The grid the host is told is the one the surface measures, and a surface that changes size is
  // watched, whatever drew the surface: a terminal that is the first pane, one that comes back after
  // its opening was replaced, one that the person asks for from the conversation. The surface is 336
  // by 420 pixels at first, in cells of 8 by 16 with 8 pixels of padding: 40 columns and 25 rows; and
  // 260 high after it shrinks, as a keyboard or a banner shrinks it: 15 rows.
  it('tells the host the grid of a terminal that is the first pane, and tells it again as the surface changes', async () => {
    const surface = { width: 336, height: 420 }
    const restoreLayout = measuredSurface(surface)
    const restoreObserver = watchSurfaces()
    try {
      const { port, controls } = fakeHost()
      render(
        <AppProvider port={port}>
          <OnFirstPane sessionId={SESSION_MAIN} />
        </AppProvider>
      )
      const drawn = await screen.findByTestId('mobile-terminal', {}, { timeout: 8000 })
      expect(document.querySelector('[data-pane]')).toHaveAttribute('data-pane', 'terminal')
      await waitFor(() => {
        expect(controls.terminalViews).toHaveLength(1)
      })
      // The grid the surface measures, not the one a view opens at when it measures nothing (80 by 24).
      expect(controls.terminalViews[0]?.grids.at(-1)).toEqual({ columns: 40, rows: 25 })
      expect(SurfaceWatch.watching(drawn).length).toBeGreaterThan(0)

      surface.height = 260
      act(() => {
        SurfaceWatch.say(drawn)
      })
      await waitFor(() => {
        expect(controls.terminalViews[0]?.grids.at(-1)).toEqual({ columns: 40, rows: 15 })
      })
    } finally {
      restoreObserver()
      restoreLayout()
    }
  })

  // A change of text size changes the grid's cells and not the surface: the grid is told again and the cursor
  // is placed in the new cell. The surface stays 336 by 420; the cells go from 8 by 16 to 12 by 24, which is
  // 26 columns and 16 rows with 8 pixels of padding.
  it('tells the host the grid again, and draws the cursor in the new cell, when the text changes size under a surface that stays', async () => {
    const surface = { width: 336, height: 420 }
    const cell = { width: 8, height: 16 }
    const restoreLayout = measuredSurface(surface, cell)
    const restoreObserver = watchSurfaces()
    try {
      const { port, controls } = fakeHost()
      render(
        <AppProvider port={port}>
          <OnFirstPane sessionId={SESSION_MAIN} />
        </AppProvider>
      )
      const drawn = await screen.findByTestId('mobile-terminal', {}, { timeout: 8000 })
      await waitFor(() => {
        expect(controls.terminalViews).toHaveLength(1)
      })
      act(() => {
        controls.terminalViews[0]?.show({ cursor: { column: 3, line: 1, visible: true, style: 1 } })
      })
      const cursor = await screen.findByTestId('terminal-cursor')
      expect(controls.terminalViews[0]?.grids.at(-1)).toEqual({ columns: 40, rows: 25 })
      expect(cursor.style.left).toBe('calc(var(--gap-2) + 24px)')
      expect(cursor.style.top).toBe('calc(var(--terminal-pad-block) + 16px)')
      expect(cursor.style.width).toBe('8px')
      expect(cursor.style.height).toBe('16px')

      // The probe is what the text's size changes: the observers that watch it are the ones that answer.
      const probe = drawn.querySelector('.m-terminal-grid')?.firstElementChild
      if (!probe) throw new Error('the grid has no probe')
      expect(SurfaceWatch.watching(probe).length).toBeGreaterThan(0)
      cell.width = 12
      cell.height = 24
      act(() => {
        SurfaceWatch.say(probe)
      })
      await waitFor(() => {
        expect(controls.terminalViews[0]?.grids.at(-1)).toEqual({ columns: 26, rows: 16 })
      })
      await waitFor(() => {
        expect(screen.getByTestId('terminal-cursor').style.left).toBe('calc(var(--gap-2) + 36px)')
      })
      const moved = screen.getByTestId('terminal-cursor')
      expect(moved.style.top).toBe('calc(var(--terminal-pad-block) + 24px)')
      expect(moved.style.width).toBe('12px')
      expect(moved.style.height).toBe('24px')
    } finally {
      restoreObserver()
      restoreLayout()
    }
  })

  it('watches a terminal again, and tells the host its grid again, when its surface comes back after an opening was replaced', async () => {
    const person = userEvent.setup()
    const surface = { width: 336, height: 420 }
    const restoreLayout = measuredSurface(surface)
    const restoreObserver = watchSurfaces()
    try {
      const { port, controls } = fakeHost()
      render(
        <AppProvider port={port}>
          <OnFirstPane sessionId={SESSION_MAIN} />
        </AppProvider>
      )
      const first = await screen.findByTestId('mobile-terminal', {}, { timeout: 8000 })
      await waitFor(() => {
        expect(controls.terminalViews).toHaveLength(1)
      })
      expect(SurfaceWatch.watching(first).length).toBeGreaterThan(0)

      const more = screen.getByRole('button', { name: 'More keys and options' })
      await person.click(more)
      expect(more).toHaveAttribute('aria-expanded', 'true')
      expect(screen.getByTestId('tray-output')).toBeVisible()

      // The host refuses the opening: the surface goes, the pane stays, and nothing watches the surface that went.
      act(() => {
        controls.standings.say(SESSION_MAIN, {
          state: 'refused',
          code: 'PERMISSION_DENIED',
          message: 'This device holds no share of that session.'
        })
      })
      await waitFor(() => {
        expect(screen.queryByTestId('mobile-terminal')).toBeNull()
      })
      expect(document.querySelector('[data-pane]')).toHaveAttribute('data-pane', 'terminal')
      expect(SurfaceWatch.watching(first)).toHaveLength(0)
      expect(more).not.toBeInTheDocument()
      expect(screen.queryByTestId('tray-output')).toBeNull()

      // A new opening: the surface is drawn again, at another size, and the host is told that grid.
      surface.height = 340
      const banner = await screen.findByTestId('standing-banner')
      await person.click(within(banner).getByRole('button', { name: 'Try again' }))
      const second = await screen.findByTestId('mobile-terminal', {}, { timeout: 8000 })
      expect(second).not.toBe(first)
      await waitFor(() => {
        expect(controls.terminalViews).toHaveLength(2)
      })
      expect(controls.terminalViews[1]?.grids.at(-1)).toEqual({ columns: 40, rows: 20 })
      expect(SurfaceWatch.watching(second).length).toBeGreaterThan(0)

      const replacement = screen.getByRole('button', { name: 'More keys and options' })
      expect(replacement).not.toBe(more)
      expect(replacement).toHaveAttribute('aria-expanded', 'false')
      expect(screen.queryByTestId('tray-output')).toBeNull()
      await person.click(replacement)
      expect(screen.getByTestId('tray-output')).toBeVisible()

      surface.height = 260
      act(() => {
        SurfaceWatch.say(second)
      })
      await waitFor(() => {
        expect(controls.terminalViews[1]?.grids.at(-1)).toEqual({ columns: 40, rows: 15 })
      })
      expect(replacement).toHaveAttribute('aria-expanded', 'true')
      expect(screen.getByTestId('tray-output')).toBeVisible()
    } finally {
      restoreObserver()
      restoreLayout()
    }
  })

  it('tells the host the grid, and watches the surface, of a terminal that the person asks for from the conversation', async () => {
    const person = userEvent.setup()
    const surface = { width: 336, height: 420 }
    const restoreLayout = measuredSurface(surface)
    const restoreObserver = watchSurfaces()
    try {
      const { port, controls } = fakeHost()
      render(
        <AppProvider port={port}>
          <OnSession sessionId={SESSION_MAIN} />
        </AppProvider>
      )
      await person.click(await screen.findByRole('tab', { name: 'Terminal' }, { timeout: 8000 }))
      const drawn = await screen.findByTestId('mobile-terminal', {}, { timeout: 8000 })
      await waitFor(() => {
        expect(controls.terminalViews).toHaveLength(1)
      })
      expect(controls.terminalViews[0]?.grids.at(-1)).toEqual({ columns: 40, rows: 25 })
      expect(SurfaceWatch.watching(drawn).length).toBeGreaterThan(0)

      surface.height = 260
      act(() => {
        SurfaceWatch.say(drawn)
      })
      await waitFor(() => {
        expect(controls.terminalViews[0]?.grids.at(-1)).toEqual({ columns: 40, rows: 15 })
      })
    } finally {
      restoreObserver()
      restoreLayout()
    }
  })

  /**
   * Gives the phone's view the measurements jsdom does not take: cells of `cell`, 8 by 16 pixels
   * unless told, read at each measure, and a surface 336 pixels wide and 420 high. Returns what
   * puts them back.
   */
  function measured(cell: { width: number; height: number } = { width: 8, height: 16 }): () => void {
    const rects = vi.spyOn(Element.prototype, 'getBoundingClientRect').mockImplementation(function (
      this: Element
    ) {
      const text = this.textContent ?? ''
      if (this.getAttribute('aria-hidden') !== 'true' || !/^M+$/.test(text)) return new DOMRect()
      return DOMRect.fromRect({ x: 0, y: 0, width: text.length * cell.width, height: cell.height })
    })
    const widths = vi.spyOn(Element.prototype, 'clientWidth', 'get').mockImplementation(function (
      this: Element
    ) {
      return this.getAttribute('data-testid') === 'mobile-terminal' ? 336 : 0
    })
    const heights = vi.spyOn(Element.prototype, 'clientHeight', 'get').mockImplementation(function (
      this: Element
    ) {
      return this.getAttribute('data-testid') === 'mobile-terminal' ? 420 : 0
    })
    return () => {
      rects.mockRestore()
      widths.mockRestore()
      heights.mockRestore()
    }
  }

  /**
   * Gives the phone's view what a browser measures: cells of 8 by 16 pixels, a surface 336 by 420
   * pixels at the page's corner, and inside it the grid with 8 pixels of padding, moved by its own
   * transform and its drag layer's, as a browser reports a transformed box. Returns what puts them
   * back.
   */
  function laidOutPhone(): () => void {
    const ownStyle = window.getComputedStyle.bind(window)
    const rects = vi.spyOn(Element.prototype, 'getBoundingClientRect').mockImplementation(function (
      this: Element
    ) {
      const element = this as HTMLElement
      const text = element.textContent ?? ''
      if (element.getAttribute('aria-hidden') === 'true' && /^M+$/.test(text)) {
        return DOMRect.fromRect({ x: 0, y: 0, width: text.length * 8, height: 16 })
      }
      if (element.dataset.testid === 'mobile-terminal') {
        return DOMRect.fromRect({ x: 0, y: 0, width: 336, height: 420 })
      }
      if (element.classList.contains('m-terminal-grid')) {
        const own = translation(element)
        const layer = translation(element.parentElement)
        return DOMRect.fromRect({ x: own.x + layer.x, y: own.y + layer.y, width: 336, height: 420 })
      }
      return new DOMRect()
    })
    const widths = vi.spyOn(Element.prototype, 'clientWidth', 'get').mockImplementation(function (
      this: Element
    ) {
      return this.getAttribute('data-testid') === 'mobile-terminal' ? 336 : 0
    })
    const heights = vi.spyOn(Element.prototype, 'clientHeight', 'get').mockImplementation(function (
      this: Element
    ) {
      return this.getAttribute('data-testid') === 'mobile-terminal' ? 420 : 0
    })
    const styles = vi.spyOn(window, 'getComputedStyle').mockImplementation((element, pseudo) =>
      element.classList.contains('m-terminal-grid')
        ? ({
            paddingLeft: '8px',
            paddingRight: '8px',
            paddingTop: '8px',
            paddingBottom: '8px',
            borderLeftWidth: '0px',
            borderTopWidth: '0px',
            lineHeight: '16px',
            fontSize: '12px'
          } as CSSStyleDeclaration)
        : ownStyle(element, pseudo)
    )
    return () => {
      rects.mockRestore()
      widths.mockRestore()
      heights.mockRestore()
      styles.mockRestore()
    }
  }

  /** Takes control of the first view, as the person does, and has the session grant it. */
  async function takeControl(
    person: ReturnType<typeof userEvent.setup>,
    controls: ReturnType<typeof fakeHost>['controls']
  ): Promise<void> {
    await person.click(screen.getByRole('switch', { name: 'Take control', checked: false }))
    // A held take is granted here; one that is not has been, or is granted by itself.
    act(() => {
      controls.terminalViews[0]?.grantControl()
    })
    await waitFor(() => {
      expect(screen.getByRole('switch', { name: 'Take control', checked: true })).toBeInTheDocument()
      expect(controls.terminalViews[0]?.control.state).toBe('controlling')
    })
    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Escape' })).toBeEnabled()
    })
  }

  /** Every wheel turn, key, text and paste the first view took for the program, in order. */
  function programInputs(controls: ReturnType<typeof fakeHost>['controls']) {
    return (controls.terminalViews[0]?.inputs ?? []).filter(
      (input) => input.kind !== 'take' && input.kind !== 'release'
    )
  }

  /**
   * What the first view takes from now on, moves and inputs in one list in the order it took them:
   * `live` for a return to the live screen, `pan` for any other move, and an input by its kind.
   */
  function takenInOrder(controls: ReturnType<typeof fakeHost>['controls']): string[] {
    const view = controls.terminalViews[0]
    const taken: string[] = []
    if (view === undefined) return taken
    const moves = view.moves as TerminalMove[]
    const inputs = view.inputs as TerminalInput[]
    const takeMoves = moves.push.bind(moves)
    const takeInputs = inputs.push.bind(inputs)
    moves.push = (...made) => {
      taken.push(...made.map((move) => ('live' in move ? 'live' : 'pan')))
      return takeMoves(...made)
    }
    inputs.push = (...made) => {
      taken.push(...made.map((input) => input.kind))
      return takeInputs(...made)
    }
    return taken
  }

  /** A key's press or release under take 1, named as the page names it, with nothing held unless told. */
  function key(name: string, event: 'press' | 'release', over: Record<string, unknown> = {}) {
    return {
      kind: 'key',
      take: 1,
      event,
      key: name,
      base: [...name].length === 1 ? name : null,
      keypad: null,
      shift: false,
      alt: false,
      control: false,
      caps_lock: false,
      num_lock: false,
      ...over
    }
  }

  /** The program's keyboard, or null while the field is the draft's. */
  const programKeyboard = () => screen.queryByLabelText<HTMLTextAreaElement>('Type to the program')

  /** Lets the page run the task that follows an event: a composition's text is decided one task after its end. */
  const afterTask = () =>
    act(async () => {
      await new Promise<void>((resolve) => {
        setTimeout(resolve, 0)
      })
    })

  /** One event of an input method's composition, in the program's field. */
  function compose(field: HTMLTextAreaElement, type: 'compositionstart' | 'compositionend', data: string): void {
    act(() => {
      field.dispatchEvent(new CompositionEvent(type, { bubbles: true, data }))
    })
  }

  /** The text inputs the first view took for the program. */
  const textInputs = (controls: ReturnType<typeof fakeHost>['controls']) =>
    programInputs(controls).filter((input) => input.kind === 'text')

  /** One finger's `type` at `x`, `y`, or a mouse's when told. */
  function fingerEvent(type: string, pointerId: number, x: number, y: number, pointerType = 'touch'): PointerEvent {
    return new PointerEvent(type, { bubbles: true, cancelable: true, pointerId, pointerType, clientX: x, clientY: y })
  }

  /** One finger's `type` on the phone's terminal at `x`, `y`. */
  function finger(type: string, pointerId: number, x: number, y: number): void {
    act(() => {
      screen.getByTestId('mobile-terminal').dispatchEvent(fingerEvent(type, pointerId, x, y))
    })
  }

  /** How far `element` is drawn from its place, in pixels. */
  function translation(element: HTMLElement | null | undefined): { x: number; y: number } {
    const found = /translate\((-?[\d.]+)px, (-?[\d.]+)px\)/.exec(element?.style.transform ?? '')
    return found === null ? { x: 0, y: 0 } : { x: Number(found[1]), y: Number(found[2]) }
  }

  /** How far the phone's grid is drawn from its place, in pixels: the moves waiting and the drag's part. */
  function gridShift(): { x: number; y: number } {
    const grid = screen.getByTestId('mobile-terminal').querySelector<HTMLElement>('.m-terminal-grid')
    const waiting = translation(grid)
    const dragged = translation(grid?.parentElement)
    const x = waiting.x + dragged.x
    const y = waiting.y + dragged.y
    return { x: x === 0 ? 0 : x, y: y === 0 ? 0 : y }
  }

  it('moves the window with a one-finger drag in view mode, and taking control brings it back', async () => {
    const restore = measured()
    try {
      const { port, controls } = fakeHost()
      controls.holdTerminalMoves()
      const person = await onTerminal(port)
      await waitFor(() => {
        expect(screen.getAllByTestId('mobile-terminal-line').length).toBeGreaterThan(0)
      })
      expect(
        screen.getByText('View: drag to move around the session, pinch to make the text larger or smaller.')
      ).toBeInTheDocument()
      // Down a row and a half: the window goes up a row, and the screen follows the finger.
      finger('pointerdown', 1, 100, 100)
      finger('pointermove', 1, 100, 124)
      expect(controls.terminalViews[0]?.moves).toEqual([{ number: 1, across: 0, down: -1 }])
      expect(gridShift()).toEqual({ x: 0, y: 24 })
      // Lifted there: the half rounds to one more row, and the screen rests on whole rows.
      finger('pointerup', 1, 100, 124)
      expect(controls.terminalViews[0]?.moves).toEqual([
        { number: 1, across: 0, down: -1 },
        { number: 2, across: 0, down: -1 }
      ])
      expect(gridShift()).toEqual({ x: 0, y: 32 })
      expect(screen.getByTestId('mobile-terminal')).toHaveAttribute('aria-busy', 'true')
      // Taking control brings the window back to the live screen, behind the moves made.
      await person.click(screen.getByRole('switch', { name: 'Take control', checked: false }))
      expect(controls.terminalViews[0]?.moves.at(-1)).toEqual({ number: 3, live: true })
    } finally {
      restore()
    }
  })

  /** The phone's first drawn line, as the person reads it. */
  const firstLine = () => screen.queryAllByTestId('mobile-terminal-line')[0]?.textContent?.trim() ?? ''

  /** A phone whose terminal was scrolled up a row, left for the conversation and returned to, its new view held. */
  async function returnedToAPlace(controls: ReturnType<typeof fakeHost>['controls'], person: ReturnType<typeof userEvent.setup>) {
    await waitFor(() => {
      expect(screen.getAllByTestId('mobile-terminal-line').length).toBeGreaterThan(0)
    })
    finger('pointerdown', 1, 100, 100)
    finger('pointermove', 1, 100, 116)
    finger('pointerup', 1, 100, 116)
    await waitFor(() => {
      expect(firstLine()).toBe('$ echo earlier 12')
    })
    controls.holdTerminalViews()
    await person.click(screen.getByRole('tab', { name: 'Chat' }))
    await person.click(await screen.findByRole('tab', { name: 'Terminal' }))
    await waitFor(() => {
      expect(controls.terminalViews).toHaveLength(2)
    })
    act(() => {
      controls.terminalViews[1]?.attach()
    })
  }

  it('opens its terminal at the place it was left at, and a drag made meanwhile goes from there', async () => {
    const restore = measured()
    try {
      const { port, controls } = fakeHost()
      const person = await onTerminal(port)
      await returnedToAPlace(controls, person)
      const view = controls.terminalViews[1]
      expect(view?.anchor).toMatchObject({ row: '11', column: 0 })
      // The kept frame stays while the restore waits, and a drag made then is queued behind it.
      expect(firstLine()).toBe('$ echo earlier 12')
      finger('pointerdown', 1, 100, 100)
      finger('pointermove', 1, 100, 116)
      finger('pointerup', 1, 100, 116)
      expect(view?.moves).toEqual([{ number: 1, across: 0, down: -1 }])
      act(() => {
        view?.show()
      })
      await waitFor(() => {
        expect(firstLine()).toBe('$ echo earlier 11')
      })
    } finally {
      restore()
    }
  })

  it('makes no drag that was made while the restore waited when the restore lands elsewhere', async () => {
    const restore = measured()
    try {
      const { port, controls } = fakeHost()
      const person = await onTerminal(port)
      await returnedToAPlace(controls, person)
      const view = controls.terminalViews[1]
      finger('pointerdown', 1, 100, 100)
      finger('pointermove', 1, 100, 116)
      finger('pointerup', 1, 100, 116)
      act(() => {
        view?.show(undefined, undefined, 'unavailable')
      })
      const more = screen.getByRole('button', { name: 'More keys and options' })
      expect(more).toHaveAttribute('aria-expanded', 'false')
      expect(screen.queryByTestId('terminal-place-note')).toBeNull()
      await person.click(more)
      expect(more).toHaveAttribute('aria-expanded', 'true')
      await waitFor(() => {
        expect(screen.getByTestId('terminal-place-note')).toHaveAttribute('data-kind', 'unavailable')
      })
      expect(screen.getByTestId('terminal-place-note')).toHaveTextContent('Your place could not be restored.')
      expect(firstLine()).toBe('$ cargo test -p kr-client')
      expect(gridShift()).toEqual({ x: 0, y: 0 })
    } finally {
      restore()
    }
  })

  it('draws no frame and makes no move after a return to the live screen was left unsettled', async () => {
    const restore = measured()
    try {
      const { port, controls } = fakeHost()
      const person = await onTerminal(port)
      await waitFor(() => {
        expect(screen.getAllByTestId('mobile-terminal-line').length).toBeGreaterThan(0)
      })
      finger('pointerdown', 1, 100, 100)
      finger('pointermove', 1, 100, 116)
      finger('pointerup', 1, 100, 116)
      await waitFor(() => {
        expect(firstLine()).toBe('$ echo earlier 12')
      })
      // The return is made and the pane left in one turn, before native code can settle it.
      act(() => {
        fireEvent.click(screen.getByRole('switch', { name: 'Take control', checked: false }))
        fireEvent.click(screen.getByRole('tab', { name: 'Chat' }))
      })
      controls.holdTerminalViews()
      await person.click(await screen.findByRole('tab', { name: 'Terminal' }))
      await waitFor(() => {
        expect(controls.terminalViews).toHaveLength(2)
      })
      act(() => {
        controls.terminalViews[1]?.attach()
      })
      expect(screen.queryAllByTestId('mobile-terminal-line')).toHaveLength(0)
      finger('pointerdown', 1, 100, 100)
      finger('pointermove', 1, 100, 132)
      finger('pointerup', 1, 100, 132)
      expect(controls.terminalViews[1]?.moves).toEqual([])
    } finally {
      restore()
    }
  })

  it('draws no old frame after a return to the live screen, an end and a return to the pane', async () => {
    const restore = measured()
    try {
      const { port, controls } = fakeHost()
      const person = await onTerminal(port)
      await waitFor(() => {
        expect(screen.getAllByTestId('mobile-terminal-line').length).toBeGreaterThan(0)
      })
      finger('pointerdown', 1, 100, 100)
      finger('pointermove', 1, 100, 116)
      finger('pointerup', 1, 100, 116)
      await waitFor(() => {
        expect(firstLine()).toBe('$ echo earlier 12')
      })
      // The view ends before native code settles the return, which the end leaves unsettled.
      act(() => {
        fireEvent.click(screen.getByRole('switch', { name: 'Take control', checked: false }))
        controls.terminalViews[0]?.end('The session closed.')
      })
      controls.holdTerminalViews()
      await person.click(screen.getByRole('tab', { name: 'Chat' }))
      await person.click(await screen.findByRole('tab', { name: 'Terminal' }))
      await waitFor(() => {
        expect(controls.terminalViews).toHaveLength(2)
      })
      act(() => {
        controls.terminalViews[1]?.attach()
      })
      expect(screen.queryAllByTestId('mobile-terminal-line')).toHaveLength(0)
      finger('pointerdown', 1, 100, 100)
      finger('pointermove', 1, 100, 132)
      finger('pointerup', 1, 100, 132)
      expect(controls.terminalViews[1]?.moves).toEqual([])
    } finally {
      restore()
    }
  })

  it('takes the drags made before a return to the live screen out of the room a later drag has', async () => {
    const restore = laidOutPhone()
    try {
      const { port, controls } = fakeHost()
      const person = await onTerminal(port)
      await returnedToAPlace(controls, person)
      const view = controls.terminalViews[1]
      // A drag that uses all the room to the right is queued behind the restore.
      finger('pointerdown', 1, 330, 100)
      finger('pointermove', 1, 170, 100)
      finger('pointermove', 1, 10, 100)
      finger('pointerup', 1, 10, 100)
      const queued = view?.moves.length ?? 0
      expect(queued).toBeGreaterThan(0)
      await person.click(screen.getByRole('switch', { name: 'Take control', checked: false }))
      await person.click(await screen.findByRole('switch', { name: 'Take control', checked: true }))
      // Control mode over a program that reads the mouse leaves the drag to the program: back in view
      // mode the window moves with it again.
      await screen.findByRole('switch', { name: 'Take control', checked: false })
      // The return took the restore's place, and the drag with it: a second drag of the same size
      // has all its room again, and is sent.
      finger('pointerdown', 2, 330, 100)
      finger('pointermove', 2, 170, 100)
      finger('pointermove', 2, 10, 100)
      finger('pointerup', 2, 10, 100)
      const last = view?.moves.at(-1)
      expect(last).toBeDefined()
      expect(last && 'across' in last ? last.across : 0).toBeGreaterThan(0)
    } finally {
      restore()
    }
  })

  it('begins a drag again from the finger when the row it sends draws a screen laid out in a new cell', async () => {
    const cell = { width: 8, height: 16 }
    const restore = measured(cell)
    try {
      const { port, controls } = fakeHost()
      controls.holdTerminalMoves()
      await onTerminal(port)
      await waitFor(() => {
        expect(screen.getAllByTestId('mobile-terminal-line').length).toBeGreaterThan(0)
      })
      finger('pointerdown', 1, 100, 100)
      // A screen laid out in a larger cell has come and is not yet drawn when the finger crosses a
      // row and a half. Sending the row draws it, and the drag begins again from the finger in the
      // larger cell, with no part of the smaller one left.
      act(() => {
        cell.width = 9
        cell.height = 18
        controls.terminalViews[0]?.show()
        screen.getByTestId('mobile-terminal').dispatchEvent(fingerEvent('pointermove', 1, 100, 124))
      })
      expect(gridShift()).toEqual({ x: 0, y: 18 })
      finger('pointerup', 1, 100, 124)
      expect(controls.terminalViews[0]?.moves).toEqual([{ number: 1, across: 0, down: -1 }])
    } finally {
      restore()
    }
  })

  it('ends a drag without sending its part when a second finger comes down, and pinches', async () => {
    const restore = measured()
    try {
      const { port, controls } = fakeHost()
      controls.holdTerminalMoves()
      await onTerminal(port)
      await waitFor(() => {
        expect(screen.getAllByTestId('mobile-terminal-line').length).toBeGreaterThan(0)
      })
      finger('pointerdown', 1, 100, 100)
      finger('pointermove', 1, 100, 108)
      expect(gridShift()).toEqual({ x: 0, y: 8 })
      finger('pointerdown', 2, 200, 100)
      expect(gridShift()).toEqual({ x: 0, y: 0 })
      finger('pointermove', 2, 260, 100)
      finger('pointerup', 2, 260, 100)
      finger('pointerup', 1, 100, 108)
      expect(await screen.findByText('Zoom 150%')).toBeInTheDocument()
      expect(controls.terminalViews[0]?.moves).toEqual([])
    } finally {
      restore()
    }
  })

  // KR-REQ-13.06, 13.17: gesture motion tracks the finger and can reverse during the movement. The
  // text scales with the fingers while they pinch, follows them back when they reverse, and the zoom
  // changes once, to the step nearest where they end; a pinch that comes back where it began changes
  // nothing.
  it('scales the text with the fingers while they pinch, and follows them back', async () => {
    const restore = measured()
    try {
      const { port } = fakeHost()
      await onTerminal(port)
      await waitFor(() => {
        expect(screen.getAllByTestId('mobile-terminal-line').length).toBeGreaterThan(0)
      })
      const layer = () =>
        screen.getByTestId('mobile-terminal').querySelector<HTMLElement>('.m-terminal-grid')?.parentElement
      const scaled = () => /scale\(([\d.]+)\)/.exec(layer()?.style.transform ?? '')?.[1] ?? '1'
      finger('pointerdown', 1, 100, 100)
      finger('pointerdown', 2, 200, 100)
      finger('pointermove', 2, 250, 100)
      expect(scaled()).toBe('1.5')
      // Towards each other: smaller, but never past the smallest step.
      finger('pointermove', 2, 150, 100)
      expect(scaled()).toBe('0.75')
      // Back where they began.
      finger('pointermove', 2, 200, 100)
      expect(scaled()).toBe('1')
      finger('pointerup', 2, 200, 100)
      finger('pointerup', 1, 100, 100)
      expect(layer()?.style.transform).toBe('')
      expect(screen.getByText('Zoom 100%')).toBeInTheDocument()
    } finally {
      restore()
    }
  })

  // The nearest step decides, however small the pinch: a pinch to 107% is nearer 112.5% than 100%,
  // and one to 104% is nearer 100%, so it changes nothing.
  it('settles a small pinch on the step nearest where the fingers ended', async () => {
    const restore = measured()
    try {
      const { port } = fakeHost()
      await onTerminal(port)
      await waitFor(() => {
        expect(screen.getAllByTestId('mobile-terminal-line').length).toBeGreaterThan(0)
      })
      finger('pointerdown', 1, 100, 100)
      finger('pointerdown', 2, 200, 100)
      finger('pointermove', 2, 204, 100)
      finger('pointerup', 2, 204, 100)
      finger('pointerup', 1, 100, 100)
      expect(screen.getByText('Zoom 100%')).toBeInTheDocument()
      finger('pointerdown', 1, 100, 100)
      finger('pointerdown', 2, 200, 100)
      finger('pointermove', 2, 207, 100)
      finger('pointerup', 2, 207, 100)
      finger('pointerup', 1, 100, 100)
      expect(screen.getByText('Zoom 113%')).toBeInTheDocument()
    } finally {
      restore()
    }
  })

  // Nothing on the wire carries a pinch, so a pinch takes nothing from the program: it zooms in
  // control mode as it does in view mode.
  it('zooms with a pinch in control mode too', async () => {
    const restore = measured()
    try {
      const { port } = fakeHost()
      const person = await onTerminal(port)
      await waitFor(() => {
        expect(screen.getAllByTestId('mobile-terminal-line').length).toBeGreaterThan(0)
      })
      await person.click(screen.getByRole('switch', { name: 'Take control', checked: false }))
      await screen.findByRole('switch', { name: 'Take control', checked: true })
      finger('pointerdown', 1, 100, 100)
      finger('pointerdown', 2, 200, 100)
      finger('pointermove', 2, 160, 100)
      finger('pointerup', 2, 160, 100)
      finger('pointerup', 1, 100, 100)
      expect(screen.getByText('Zoom 75%')).toBeInTheDocument()
    } finally {
      restore()
    }
  })

  it('sends nothing for a drag whose view has changed under it: control taken, or the view ended', async () => {
    const restore = measured()
    try {
      const { port, controls } = fakeHost()
      controls.holdTerminalMoves()
      const person = await onTerminal(port)
      await waitFor(() => {
        expect(screen.getAllByTestId('mobile-terminal-line').length).toBeGreaterThan(0)
      })
      // A row and a half down; control is taken with the finger still down, and then it lifts.
      finger('pointerdown', 1, 100, 100)
      finger('pointermove', 1, 100, 124)
      await person.click(screen.getByRole('switch', { name: 'Take control', checked: false }))
      // The part not sent is gone, and the return is drawn over the row sent: the live screen.
      expect(gridShift()).toEqual({ x: 0, y: 0 })
      finger('pointerup', 1, 100, 124)
      expect(controls.terminalViews[0]?.moves).toEqual([
        { number: 1, across: 0, down: -1 },
        { number: 2, live: true }
      ])

      // The same with the view ending under the finger. The host's grant comes on a turn of its own, so
      // the switch is waited for in its on state, with a bound.
      await person.click(await screen.findByRole('switch', { name: 'Take control', checked: true }, { timeout: 3000 }))
      finger('pointerdown', 1, 100, 100)
      finger('pointermove', 1, 100, 108)
      act(() => {
        controls.terminalViews[0]?.end('This session has closed.')
      })
      finger('pointermove', 1, 100, 140)
      finger('pointerup', 1, 100, 140)
      expect(controls.terminalViews[0]?.moves).toHaveLength(2)
      expect(gridShift()).toEqual({ x: 0, y: 0 })
    } finally {
      restore()
    }
  })

  it('ignores a finger whose drag a change of view ended until it lifts, and never gives it to the program', async () => {
    const restore = measured()
    try {
      const { port, controls } = fakeHost()
      controls.holdTerminalMoves()
      const person = await onTerminal(port)
      await waitFor(() => {
        expect(screen.getAllByTestId('mobile-terminal-line').length).toBeGreaterThan(0)
      })
      finger('pointerdown', 1, 100, 100)
      finger('pointermove', 1, 100, 124)
      await person.click(screen.getByRole('switch', { name: 'Take control', checked: false }))
      finger('pointermove', 1, 100, 180)
      finger('pointerup', 1, 100, 180)
      expect(controls.terminalViews[0]?.moves).toEqual([
        { number: 1, across: 0, down: -1 },
        { number: 2, live: true }
      ])
      expect(programInputs(controls)).toEqual([])

      // Look around, drag half a row, and take control and look around again without the finger
      // moving: the drag is over, and what it had not sent is gone.
      // The switch reads on only once the host has granted the take, which comes a moment after the
      // press: each press waits for the switch to read as the case needs it.
      await person.click(await screen.findByRole('switch', { name: 'Take control', checked: true }))
      finger('pointerdown', 2, 100, 100)
      finger('pointermove', 2, 100, 108)
      expect(gridShift()).toEqual({ x: 0, y: 8 })
      await person.click(await screen.findByRole('switch', { name: 'Take control', checked: false }))
      await person.click(await screen.findByRole('switch', { name: 'Take control', checked: true }))
      expect(gridShift()).toEqual({ x: 0, y: 0 })
      finger('pointermove', 2, 100, 140)
      finger('pointerup', 2, 100, 140)
      expect(controls.terminalViews[0]?.moves).toEqual([
        { number: 1, across: 0, down: -1 },
        { number: 2, live: true },
        { number: 3, live: true }
      ])
      expect(programInputs(controls)).toEqual([])
    } finally {
      restore()
    }
  })

  it('offers labelled controls in view mode that move the window a page at a time', async () => {
    const { port, controls } = fakeHost()
    controls.holdTerminalMoves()
    const person = await onTerminal(port)
    await waitFor(() => {
      expect(screen.getAllByTestId('mobile-terminal-line').length).toBeGreaterThan(0)
    })
    const up = screen.getByRole('button', { name: 'Move the window up' })
    expect(screen.getByRole('button', { name: 'Move the window down' })).toBeDisabled()
    await person.click(up)
    expect(controls.terminalViews[0]?.moves).toEqual([{ number: 1, across: 0, down: -8 }])
    await person.click(screen.getByRole('switch', { name: 'Take control', checked: false }))
    expect(screen.queryByRole('button', { name: 'Move the window up' })).toBeNull()
  })

  it("takes a press in view mode from the browser, so it starts no selection or native drag, and leaves control mode's alone", async () => {
    const { port } = fakeHost()
    const person = await onTerminal(port)
    await waitFor(() => {
      expect(screen.getAllByTestId('mobile-terminal-line').length).toBeGreaterThan(0)
    })
    /** Whether the view kept the browser from its own way with `event`, sent over the terminal. */
    const kept = (event: Event, target: Element = screen.getByTestId('mobile-terminal')): boolean => {
      act(() => {
        target.dispatchEvent(event)
      })
      return event.defaultPrevented
    }
    const dragOfText = () => new Event('dragstart', { bubbles: true, cancelable: true })
    const line = () => screen.getAllByTestId('mobile-terminal-line')[0] ?? document.body
    // View mode, where a view opens: a press of a finger or a mouse, and a drag of text selected
    // before, are the view's.
    expect(kept(fingerEvent('pointerdown', 2, 100, 100, 'mouse'))).toBe(true)
    kept(fingerEvent('pointerup', 2, 100, 100, 'mouse'))
    expect(kept(fingerEvent('pointerdown', 3, 100, 100))).toBe(true)
    kept(fingerEvent('pointerup', 3, 100, 100))
    expect(kept(dragOfText(), line())).toBe(true)
    // Control mode: the press and a drag of selected text are the browser's, as before.
    await person.click(screen.getByRole('switch', { name: 'Take control', checked: false }))
    expect(kept(fingerEvent('pointerdown', 1, 100, 100, 'mouse'))).toBe(false)
    kept(fingerEvent('pointerup', 1, 100, 100, 'mouse'))
    expect(kept(dragOfText(), line())).toBe(false)
  })

  it("turns the program's wheel with a one-finger drag in control mode, a turn a row at the cell under the finger", async () => {
    const restore = laidOutPhone()
    try {
      const { port, controls } = fakeHost()
      const person = await onTerminal(port)
      await waitFor(() => {
        expect(screen.getAllByTestId('mobile-terminal-line').length).toBeGreaterThan(0)
      })
      await takeControl(person, controls)
      // The grid's content box starts 8 pixels in, in cells of 8 by 16: the finger goes down on
      // column 5 of row 6, crosses a row up, then another and a half, then back down past its start.
      finger('pointerdown', 1, 49, 105)
      finger('pointermove', 1, 49, 89)
      finger('pointermove', 1, 49, 65)
      finger('pointermove', 1, 49, 125)
      finger('pointerup', 1, 49, 125)
      // Each turn goes once the one before is answered.
      await waitFor(() => {
        expect(programInputs(controls)).toEqual([
          { kind: 'wheel', take: 1, column: 5, line: 5, turns: 1, shift: false, alt: false, control: false },
          { kind: 'wheel', take: 1, column: 5, line: 3, turns: 1, shift: false, alt: false, control: false },
          { kind: 'wheel', take: 1, column: 5, line: 7, turns: -3, shift: false, alt: false, control: false }
        ])
      })
      // Nothing of it was an arrow key, and nothing moved the window.
      expect(programInputs(controls).some((input) => input.kind === 'key')).toBe(false)
      expect(controls.terminalViews[0]?.moves).toEqual([{ number: 1, live: true }])
      expect(gridShift()).toEqual({ x: 0, y: 0 })

      // A tap sends nothing; nor do the rows a finger crosses outside the grid, and a cancelled
      // drag or a second finger ends the turning.
      finger('pointerdown', 2, 49, 105)
      finger('pointermove', 2, 49, 110)
      finger('pointerup', 2, 49, 110)
      finger('pointerdown', 3, 49, 105)
      finger('pointermove', 3, 49, 500)
      finger('pointercancel', 3, 49, 500)
      finger('pointerdown', 4, 49, 105)
      finger('pointerdown', 5, 200, 105)
      finger('pointermove', 4, 49, 40)
      finger('pointerup', 5, 200, 105)
      finger('pointerup', 4, 49, 40)
      await act(async () => {
        await new Promise((resolve) => {
          setTimeout(resolve, 0)
        })
      })
      expect(programInputs(controls)).toHaveLength(3)
    } finally {
      restore()
    }
  })

  it('sends nothing while the program asks for the wheel in a form this view cannot write, and says so', async () => {
    const restore = laidOutPhone()
    try {
      const { port, controls } = fakeHost()
      controls.terminalWheel('unwritable')
      const person = await onTerminal(port)
      await waitFor(() => {
        expect(screen.getAllByTestId('mobile-terminal-line').length).toBeGreaterThan(0)
      })
      await takeControl(person, controls)
      expect(
        screen.getByText(
          'Control: your keys go to the program, which asks for the wheel in a form this view cannot send. Turn control off to scroll.'
        )
      ).toBeInTheDocument()
      finger('pointerdown', 1, 49, 105)
      finger('pointermove', 1, 49, 40)
      finger('pointerup', 1, 49, 40)
      expect(programInputs(controls)).toEqual([])
      expect(controls.terminalViews[0]?.moves).toEqual([{ number: 1, live: true }])
    } finally {
      restore()
    }
  })

  it('moves the window with a one-finger drag in control mode while the program does not read the wheel, and touches no lease', async () => {
    const restore = laidOutPhone()
    try {
      const { port, controls } = fakeHost()
      controls.terminalWheel('unreported')
      controls.holdTerminalMoves()
      const person = await onTerminal(port)
      await waitFor(() => {
        expect(screen.getAllByTestId('mobile-terminal-line').length).toBeGreaterThan(0)
      })
      await takeControl(person, controls)
      // The tip that sent the person to turn control off is gone.
      expect(screen.queryByText(/not using the wheel/)).toBeNull()
      expect(screen.getAllByText('Control: your keys go to the program in this terminal.').length).toBeGreaterThan(0)
      // Two rows of finger down the screen: the window goes up into the history and the screen follows.
      finger('pointerdown', 1, 100, 100)
      finger('pointermove', 1, 100, 132)
      expect(controls.terminalViews[0]?.moves).toEqual([
        { number: 1, live: true },
        { number: 2, across: 0, down: -2 }
      ])
      expect(gridShift()).toEqual({ x: 0, y: 32 })
      finger('pointerup', 1, 100, 132)
      // The window's place is not who holds the input: one take, no release, control kept, nothing sent
      // to the program.
      expect(controls.terminalViews[0]?.inputs.map((input) => input.kind)).toEqual(['take'])
      expect(controls.terminalViews[0]?.control.state).toBe('controlling')
      expect(programInputs(controls)).toEqual([])
    } finally {
      restore()
    }
  })

  it('cancels only the matching touchend after a single terminal tap with control', async () => {
    const { port, controls } = fakeHost()
    const person = await onTerminal(port)
    await screen.findAllByTestId('mobile-terminal-line')
    const terminal = screen.getByTestId('mobile-terminal')
    const touch = (type: string, id: number, left: number[] = []) => {
      const changedTouches = [{ identifier: id }]
      const touches = left.map((identifier) => ({ identifier }))
      const event = Object.assign(new Event(type, { bubbles: true, cancelable: true }), { changedTouches, touches })
      fireEvent(terminal, event)
      return event.defaultPrevented
    }
    const start = () => {
      finger('pointerdown', 1, 100, 100)
      expect(touch('touchstart', 7, [7])).toBe(false)
    }
    const lift = () => { finger('pointerup', 1, 100, 100) }
    start()
    lift()
    expect(touch('touchend', 7)).toBe(false)
    await takeControl(person, controls)
    start()
    lift()
    expect(touch('touchend', 7)).toBe(true)
    expect(programKeyboard()).toHaveFocus()
    expect(touch('touchend', 7)).toBe(false)
    start()
    lift()
    expect(touch('touchend', 8)).toBe(false)
    start()
    finger('pointermove', 1, 140, 100)
    finger('pointerup', 1, 140, 100)
    expect(touch('touchend', 7)).toBe(false)
    start()
    finger('pointerdown', 2, 100, 200)
    touch('touchstart', 8, [7, 8])
    finger('pointerup', 2, 100, 200)
    expect(touch('touchend', 8, [7])).toBe(false)
    lift()
    expect(touch('touchend', 7)).toBe(false)
    start()
    finger('pointercancel', 1, 100, 100)
    expect(touch('touchcancel', 7)).toBe(false)
    expect(touch('touchend', 7)).toBe(false)
    fireEvent(terminal, fingerEvent('pointerdown', 1, 100, 100, 'mouse'))
    fireEvent(terminal, fingerEvent('pointerup', 1, 100, 100, 'mouse'))
    expect(touch('touchend', 7)).toBe(false)
    expect(programInputs(controls)).toEqual([])
  })

  it('moves no window while a touch in control mode is still a tap, and toggles the program keyboard once', async () => {
    const restore = laidOutPhone()
    try {
      const { port, controls } = fakeHost()
      controls.terminalWheel('unreported')
      const person = await onTerminal(port)
      await waitFor(() => {
        expect(screen.getAllByTestId('mobile-terminal-line').length).toBeGreaterThan(0)
      })
      await takeControl(person, controls)
      programKeyboard()?.blur()
      // A touch that slips nine pixels across: more than a cell of 8, less than the tap's reach of 10. It
      // slips to the left, which asks the window to go right, where it has room: a move made for it would show.
      finger('pointerdown', 1, 100, 100)
      finger('pointermove', 1, 91, 100)
      // No move is made while the touch is still a tap, before the pointer goes up or after.
      expect(controls.terminalViews[0]?.moves).toEqual([{ number: 1, live: true }])
      finger('pointerup', 1, 91, 100)
      expect(controls.terminalViews[0]?.moves).toEqual([{ number: 1, live: true }])
      expect(gridShift()).toEqual({ x: 0, y: 0 })
      expect(programKeyboard()).toHaveFocus()
      // Another finger carried past the reach is a drag, which moves the window by what it crossed.
      finger('pointerdown', 2, 330, 100)
      finger('pointermove', 2, 300, 100)
      finger('pointerup', 2, 300, 100)
      const last = controls.terminalViews[0]?.moves.at(-1)
      expect(last && 'across' in last ? last.across : 0).toBeGreaterThan(0)
      // A drag is no tap: the keyboard is left as it was.
      expect(programKeyboard()).toHaveFocus()
    } finally {
      restore()
    }
  })

  it('moves the window across but not up in control mode over a program that reports no mouse, with no rows above', async () => {
    const restore = laidOutPhone()
    try {
      // The same vertical drag is a move where the rows above are given: in control mode the gesture does begin.
      const given = fakeHost()
      given.controls.terminalWheel('unreported')
      const first = await onTerminal(given.port)
      await waitFor(() => {
        expect(screen.getAllByTestId('mobile-terminal-line').length).toBeGreaterThan(0)
      })
      await takeControl(first, given.controls)
      finger('pointerdown', 1, 100, 100)
      finger('pointermove', 1, 100, 164)
      finger('pointerup', 1, 100, 164)
      expect(given.controls.terminalViews[0]?.moves.at(-1)).toEqual({ number: 2, across: 0, down: -4 })
      cleanup()
      const { port, controls } = fakeHost()
      controls.terminalWheel('unreported')
      controls.terminalRowsAbove(false)
      const person = await onTerminal(port)
      await waitFor(() => {
        expect(screen.getAllByTestId('mobile-terminal-line').length).toBeGreaterThan(0)
      })
      await takeControl(person, controls)
      // The gesture begins: a drag to the left moves the window across, where room stands.
      finger('pointerdown', 1, 330, 100)
      finger('pointermove', 1, 300, 100)
      finger('pointerup', 1, 300, 100)
      const across = controls.terminalViews[0]?.moves.at(-1)
      expect(across && 'across' in across ? across.across : 0).toBeGreaterThan(0)
      const made = controls.terminalViews[0]?.moves.length
      // A drag down asks for room up, which this device does not have: nothing moves, and no Live stands.
      finger('pointerdown', 2, 100, 100)
      finger('pointermove', 2, 100, 164)
      finger('pointerup', 2, 100, 164)
      expect(controls.terminalViews[0]?.moves).toHaveLength(made ?? 0)
      expect(gridShift().y).toBe(0)
      expect(screen.queryByRole('button', { name: 'Back to the live screen' })).toBeNull()
      expect(programInputs(controls)).toEqual([])
    } finally {
      restore()
    }
  })

  it('turns no carried distance into input when the program changes what it reads during a gesture', async () => {
    const restore = laidOutPhone()
    try {
      const { port, controls } = fakeHost()
      const person = await onTerminal(port)
      await waitFor(() => {
        expect(screen.getAllByTestId('mobile-terminal-line').length).toBeGreaterThan(0)
      })
      await takeControl(person, controls)
      // Half a row toward the program, then the program writes a form this view cannot send and back:
      // the half row is dropped, and the rest of the finger's way counts from where it was.
      finger('pointerdown', 1, 49, 105)
      finger('pointermove', 1, 49, 97)
      act(() => {
        controls.terminalViews[0]?.readWheel('unwritable')
      })
      act(() => {
        controls.terminalViews[0]?.readWheel('reaches')
      })
      finger('pointermove', 1, 49, 89)
      finger('pointerup', 1, 49, 89)
      await act(async () => {
        await new Promise((resolve) => {
          setTimeout(resolve, 0)
        })
      })
      expect(programInputs(controls)).toEqual([])
      // The program stops reporting the mouse in the middle of a turning drag: the drag becomes no move
      // and no input, and what the finger does until it lifts is neither. Half a row is carried first.
      finger('pointerdown', 2, 49, 105)
      finger('pointermove', 2, 49, 97)
      act(() => {
        controls.terminalViews[0]?.readWheel('unreported')
      })
      finger('pointermove', 2, 49, 40)
      finger('pointerup', 2, 49, 40)
      expect(programInputs(controls)).toEqual([])
      expect(controls.terminalViews[0]?.moves).toEqual([{ number: 1, live: true }])
      // And the other way: a drag that moves the window ends where the program starts to read the wheel. Half a
      // row of the window's way is carried first.
      finger('pointerdown', 3, 100, 100)
      finger('pointermove', 3, 100, 108)
      act(() => {
        controls.terminalViews[0]?.readWheel('reaches')
      })
      finger('pointermove', 3, 100, 164)
      finger('pointerup', 3, 100, 164)
      expect(programInputs(controls)).toEqual([])
      expect(controls.terminalViews[0]?.moves).toEqual([{ number: 1, live: true }])
    } finally {
      restore()
    }
  })

  it('offers no Live once the view has ended, though the window was above the live screen', async () => {
    const restore = laidOutPhone()
    try {
      const { port, controls } = fakeHost()
      const person = await onTerminal(port)
      await waitFor(() => {
        expect(screen.getAllByTestId('mobile-terminal-line').length).toBeGreaterThan(0)
      })
      finger('pointerdown', 1, 100, 100)
      finger('pointermove', 1, 100, 132)
      finger('pointerup', 1, 100, 132)
      await waitFor(() => {
        expect(firstLine()).toBe('$ echo earlier 11')
      })
      expect(screen.getByRole('button', { name: 'Back to the live screen' })).toBeInTheDocument()
      act(() => {
        controls.terminalViews[0]?.end('The session ended.')
      })
      // In the tray and with the tray shut, no control stands for a move nothing can take. The end is let
      // through first, so a control that stands is read as standing, not waited out.
      await act(async () => {
        await new Promise((resolve) => {
          setTimeout(resolve, 0)
        })
      })
      expect(screen.queryByRole('button', { name: 'Back to the live screen' })).toBeNull()
      const more = screen.queryByRole('button', { name: 'More keys and options' })
      if (more !== null) await person.click(more)
      expect(screen.queryByRole('button', { name: 'Back to the live screen' })).toBeNull()
    } finally {
      restore()
    }
  })

  it('moves to the live screen before a key goes to the program from a window above it, and sends the key once', async () => {
    const restore = laidOutPhone()
    try {
      const { port, controls } = fakeHost()
      controls.terminalWheel('unreported')
      const person = await onTerminal(port)
      await waitFor(() => {
        expect(screen.getAllByTestId('mobile-terminal-line').length).toBeGreaterThan(0)
      })
      await takeControl(person, controls)
      finger('pointerdown', 1, 100, 100)
      finger('pointermove', 1, 100, 132)
      finger('pointerup', 1, 100, 132)
      await waitFor(() => {
        expect(firstLine()).toBe('$ echo earlier 11')
      })
      const taken = takenInOrder(controls)
      await person.click(screen.getByRole('button', { name: 'Escape' }))
      await waitFor(() => {
        expect(taken).toEqual(['live', 'key', 'key'])
      })
      expect(programInputs(controls)).toEqual([key('Escape', 'press'), key('Escape', 'release')])
      expect(controls.terminalViews[0]?.control.state).toBe('controlling')
    } finally {
      restore()
    }
  })

  it('shows Live while the window is above the live screen: beside the place words in the tray, on the screen while it is shut', async () => {
    const restore = laidOutPhone()
    try {
      const { port, controls } = fakeHost()
      const person = await onTerminal(port)
      await waitFor(() => {
        expect(screen.getAllByTestId('mobile-terminal-line').length).toBeGreaterThan(0)
      })
      expect(screen.queryByRole('button', { name: 'Back to the live screen' })).toBeNull()
      finger('pointerdown', 1, 100, 100)
      finger('pointermove', 1, 100, 132)
      finger('pointerup', 1, 100, 132)
      await waitFor(() => {
        expect(firstLine()).toBe('$ echo earlier 11')
      })
      // The tray is open: Live stands in it, in the paragraph of the place words.
      const words = screen.getByTestId('terminal-position')
      expect(words).toHaveTextContent('Showing the history, 2 rows above the live screen.')
      const inTray = screen.getByRole('button', { name: 'Back to the live screen' })
      expect(inTray).toHaveTextContent('Live')
      expect(words.parentElement).toContainElement(inTray)
      // The tray shut: Live stands on the screen, and only there.
      await person.click(screen.getByRole('button', { name: 'More keys and options' }))
      const onScreen = screen.getByRole('button', { name: 'Back to the live screen' })
      expect(screen.getByTestId('mobile-terminal')).toContainElement(onScreen)
      // One press is one move to the live screen: this view took no control and releases none.
      await person.click(onScreen)
      expect(controls.terminalViews[0]?.moves.at(-1)).toEqual({ number: 2, live: true })
      expect(controls.terminalViews[0]?.moves).toHaveLength(2)
      expect(controls.terminalViews[0]?.inputs).toEqual([])
      expect(controls.terminalViews[0]?.control.state).toBe('watching')
      await waitFor(() => {
        expect(screen.queryByRole('button', { name: 'Back to the live screen' })).toBeNull()
      })
    } finally {
      restore()
    }
  })

  it('offers no room up to a device that is not given the rows above: Up is off, a drag moves nothing, no Live', async () => {
    const restore = laidOutPhone()
    try {
      // The same drag is a move where the rows above are given: the gesture does begin.
      const given = fakeHost()
      await onTerminal(given.port)
      await waitFor(() => {
        expect(screen.getAllByTestId('mobile-terminal-line').length).toBeGreaterThan(0)
      })
      finger('pointerdown', 1, 100, 100)
      finger('pointermove', 1, 100, 164)
      finger('pointerup', 1, 100, 164)
      expect(given.controls.terminalViews[0]?.moves).toEqual([{ number: 1, across: 0, down: -4 }])
      cleanup()
      const { port, controls } = fakeHost()
      controls.terminalRowsAbove(false)
      await onTerminal(port)
      await waitFor(() => {
        expect(screen.getAllByTestId('mobile-terminal-line').length).toBeGreaterThan(0)
      })
      expect(screen.getByRole('button', { name: 'Move the window up' })).toBeDisabled()
      finger('pointerdown', 1, 100, 100)
      finger('pointermove', 1, 100, 164)
      finger('pointerup', 1, 100, 164)
      expect(controls.terminalViews[0]?.moves).toEqual([])
      expect(gridShift()).toEqual({ x: 0, y: 0 })
      expect(firstLine()).toBe('$ cargo test -p kr-client')
      expect(screen.queryByRole('button', { name: 'Back to the live screen' })).toBeNull()
    } finally {
      restore()
    }
  })

  it('keeps the terminal keys for control: disabled while the view watches, sent under the take while it controls', async () => {
    const { port, controls } = fakeHost()
    controls.holdTerminalControl()
    const person = await onTerminal(port)
    await waitFor(() => {
      expect(screen.getAllByTestId('mobile-terminal-line').length).toBeGreaterThan(0)
    })
    const escape = () => screen.getByRole('button', { name: 'Escape' })
    // Watching: the keys wait for control, and there is no program keyboard. A key pressed with the
    // focus on the terminal's own pane is the pane's, and nothing of it reaches the program.
    expect(escape()).toBeDisabled()
    const pane = screen.getByTestId('mobile-terminal').closest<HTMLElement>('.m-pane')
    expect(pane).not.toBeNull()
    pane?.focus()
    expect(document.activeElement).toBe(pane)
    await person.keyboard('{ArrowUp}')
    expect(programInputs(controls)).toEqual([])
    expect(programKeyboard()).toBeNull()
    // Taking: still nothing reaches the program.
    await person.click(screen.getByRole('switch', { name: 'Take control', checked: false }))
    // The switch's own description says it, and the tray's status says it for a screen reader: both stand in the page.
    expect(screen.getAllByText('Asking the session for control…').length).toBeGreaterThan(0)
    expect(escape()).toBeDisabled()
    expect(programKeyboard()).toBeNull()
    act(() => {
      controls.terminalViews[0]?.grantControl()
    })
    await waitFor(() => {
      expect(escape()).toBeEnabled()
    })
    // A tap on a key is its press and its release; a key typed in the field is named the same way.
    await person.click(escape())
    programKeyboard()?.focus()
    await person.keyboard('{ArrowUp}')
    await waitFor(() => {
      expect(programInputs(controls)).toEqual([
        key('Escape', 'press'),
        key('Escape', 'release'),
        key('ArrowUp', 'press'),
        key('ArrowUp', 'release')
      ])
    })
    expect(screen.getAllByText('Control: your keys and drags go to the program in this terminal.').length).toBeGreaterThan(0)
  })

  it('stands the program keyboard under the terminal while the view controls it, and takes it away when control ends', async () => {
    const { port, controls } = fakeHost()
    const person = await onTerminal(port)
    await waitFor(() => {
      expect(screen.getAllByTestId('mobile-terminal-line').length).toBeGreaterThan(0)
    })
    expect(programKeyboard()).toBeNull()
    await takeControl(person, controls)
    // The program's keyboard says what it is where a placeholder would; the composer's field is another field,
    // which keeps its place above the keys.
    const keyboard = programKeyboard()
    expect(keyboard).not.toBeNull()
    expect(keyboard).not.toBe(screen.queryByLabelText('Message this session'))
    expect(keyboard).toHaveAccessibleName('Type to the program')
    expect(keyboard).toHaveAttribute('autocapitalize', 'off')
    expect(keyboard).toHaveAttribute('autocorrect', 'off')
    expect(keyboard).toHaveAttribute('spellcheck', 'false')
    expect(keyboard).toHaveAccessibleDescription('Tab goes to the program; Control-Tab moves on.')
    // Text a software keyboard commits goes as text, and the field stays empty of it.
    act(() => {
      if (keyboard === null) return
      keyboard.value = '\u200bls'
      keyboard.dispatchEvent(new InputEvent('input', { bubbles: true, inputType: 'insertText', data: 'ls' }))
    })
    await waitFor(() => {
      expect(programInputs(controls)).toEqual([{ kind: 'text', take: 1, text: 'ls' }])
    })
    await person.click(screen.getByRole('switch', { name: 'Take control', checked: true }))
    expect(programKeyboard()).toBeNull()
  })

  it("sends the row's keys with what the row holds for them and the locks of the tap, and lets a modifier held for one key go", async () => {
    const { port, controls } = fakeHost()
    const person = await onTerminal(port)
    await waitFor(() => {
      expect(screen.getAllByTestId('mobile-terminal-line').length).toBeGreaterThan(0)
    })
    await takeControl(person, controls)
    const control = () => screen.getByRole('button', { name: /^Control,/ })
    await person.click(control())
    expect(control()).toHaveAccessibleName('Control, held for the next key')
    await person.click(screen.getByRole('button', { name: 'Tab' }))
    expect(control()).toHaveAccessibleName('Control, off')
    // A key typed on a keyboard in the field takes what the row holds for it, too.
    await person.click(control())
    programKeyboard()?.focus()
    await person.keyboard('c')
    expect(control()).toHaveAccessibleName('Control, off')
    // The lock state comes from the tap itself.
    fireEvent.click(screen.getByRole('button', { name: 'Vertical bar' }), { modifierCapsLock: true })
    await waitFor(() => {
      expect(programInputs(controls)).toEqual([
        key('Tab', 'press', { control: true }),
        key('Tab', 'release', { control: true }),
        key('c', 'press', { control: true }),
        key('c', 'release', { control: true }),
        key('|', 'press', { caps_lock: true }),
        key('|', 'release', { caps_lock: true })
      ])
    })
  })

  it('gives Tab in the program keyboard to the program, and moves on with Control-Tab', async () => {
    const { port, controls } = fakeHost()
    const person = await onTerminal(port)
    await waitFor(() => {
      expect(screen.getAllByTestId('mobile-terminal-line').length).toBeGreaterThan(0)
    })
    await takeControl(person, controls)
    const keyboard = programKeyboard()
    keyboard?.focus()
    await person.keyboard('{Tab}{Shift>}{Tab}{/Shift}')
    expect(keyboard).toHaveFocus()
    await waitFor(() => {
      expect(programInputs(controls)).toEqual([
        key('Tab', 'press'),
        key('Tab', 'release'),
        key('Tab', 'press', { shift: true }),
        key('Tab', 'release', { shift: true })
      ])
    })
    // Control-Shift-Tab moves back to the last of the controls before the field, sending nothing. The tray
    // stands open here, after the control that opens it, and its last control is the one that opens the
    // session's output, which stands after the keys.
    await person.keyboard('{Control>}{Shift>}{Tab}{/Shift}{/Control}')
    const trayKeys = within(screen.getByRole('group', { name: 'More terminal keys' })).getAllByRole('button')
    expect(trayKeys.length).toBeGreaterThan(0)
    expect(screen.getByTestId('tray-output')).toHaveFocus()
    expect(programInputs(controls)).toHaveLength(4)
  })

  it('says why a key did not reach the program beside its keyboard, until a key that goes', async () => {
    const { port, controls } = fakeHost()
    controls.holdTerminalViews()
    controls.holdTerminalMoves()
    // The refusal stands first in the status line while a software keyboard is up with the program's field in use,
    // and the page measures the keyboard from its cover of the screen (`--keyboard`). jsdom lays nothing out: a
    // window 800 pixels high and a session that ends 90 pixels above its bottom stand for the screen, and a cover of
    // 300 pixels for the keyboard.
    const window800 = Object.getOwnPropertyDescriptor(window, 'innerHeight')
    Object.defineProperty(window, 'innerHeight', { configurable: true, value: 800 })
    const rects = vi.spyOn(Element.prototype, 'getBoundingClientRect').mockImplementation(function (
      this: Element
    ) {
      if (this.classList.contains('m-shell')) return DOMRect.fromRect({ x: 0, y: 0, width: 390, height: 800 })
      return this.classList.contains('m-session')
        ? DOMRect.fromRect({ x: 0, y: 100, width: 390, height: 610 })
        : new DOMRect()
    })
    const root = document.documentElement
    try {
      const person = await onTerminal(port, { terminalShows: false })
      await waitFor(() => {
        expect(controls.terminalViews).toHaveLength(1)
      })
      act(() => {
        controls.terminalViews[0]?.attach()
      })
      await person.click(screen.getByRole('switch', { name: 'Take control', checked: false }))
      await waitFor(() => {
        expect(screen.getByRole('button', { name: 'Escape' })).toBeEnabled()
      })
      act(() => {
        root.style.setProperty('--keyboard', '300px')
      })
      await waitFor(() => {
        expect(document.querySelector('.m-session')).toHaveAttribute('data-keyboard')
      })
      const keyboard = programKeyboard()
      if (keyboard === null) throw new Error('no program keyboard')
      act(() => {
        keyboard.focus()
      })
      fireEvent.keyDown(keyboard, { key: 'q', code: 'KeyQ' })
      const refused = "That key did not reach the program: the view is waiting for the session's screen."
      act(() => {
        controls.terminalViews[0]?.show()
      })
      // In the status line, which stands above the keys and is a status for a screen reader.
      const thinLine = () => document.querySelector('.ms-thin')?.textContent ?? ''
      await waitFor(() => {
        expect(thinLine()).toContain(refused)
      })
      // Where each element that holds the words stands, from itself up, so that a second one is found by its place.
      const placesOf = () =>
        screen
          .queryAllByText(refused)
          .map((node) => {
            const chain: string[] = []
            for (let at: Element | null = node; at !== null && chain.length < 6; at = at.parentElement) {
              chain.push(`${at.tagName.toLowerCase()}${at.className === '' ? '' : `.${String(at.className).split(' ')[0]}`}`)
            }
            return chain.join(' < ')
          })
          .join(' | ')
      // The tray stands open after `onTerminal` and holds the same words whole, beside the line's: the page says them
      // once outside it.
      const outsideTray = screen.getAllByText(refused).filter((node) => node.closest('.ms-tray') === null)
      expect(outsideTray, `the words stand once outside the tray; they stand at: ${placesOf()}`).toHaveLength(1)
      // The release of the refused press is taken and writes nothing: the words stay.
      fireEvent.keyUp(keyboard, { key: 'q', code: 'KeyQ' })
      await act(async () => {
        await new Promise((resolve) => {
          setTimeout(resolve, 0)
        })
      })
      expect(thinLine()).toContain(refused)
      await person.click(screen.getByRole('button', { name: 'Escape' }))
      await waitFor(() => {
        expect(screen.queryByText(refused)).toBeNull()
      })
      expect(programInputs(controls)).toEqual([
        key('q', 'release'),
        key('Escape', 'press'),
        key('Escape', 'release')
      ])
    } finally {
      rects.mockRestore()
      root.style.removeProperty('--keyboard')
      if (window800 === undefined) Reflect.deleteProperty(window, 'innerHeight')
      else Object.defineProperty(window, 'innerHeight', window800)
    }
  })

  // A hardware keyboard types into the program's field with no software keyboard up (the page measures none), and the host's
  // statement of how the view is presented stands in the line. The refusal still comes first, is said by one live region,
  // and the tray holds the same words whole.
  describe('with the program’s field in use and no software keyboard', () => {
    /** The live regions of the page that hold `words`: what a screen reader says of them. */
    const liveRegionsHolding = (words: string): number =>
      Array.from(document.querySelectorAll('[role="status"], [role="alert"], [aria-live]:not([aria-live="off"])')).filter(
        (region) => (region.textContent ?? '').includes(words)
      ).length

    it('says why a key did not reach the program above the statement, once, and the tray holds the words', async () => {
      const { port, controls } = fakeHost()
      controls.presentTerminal('viewport', 'size_mismatch')
      controls.holdTerminalViews()
      controls.holdTerminalMoves()
      const person = await onTerminal(port, { terminalShows: false })
      await waitFor(() => {
        expect(controls.terminalViews).toHaveLength(1)
      })
      act(() => {
        controls.terminalViews[0]?.attach()
      })
      await person.click(screen.getByRole('switch', { name: 'Take control', checked: false }))
      await waitFor(() => {
        expect(screen.getByRole('button', { name: 'Escape' })).toBeEnabled()
      })
      expect(document.querySelector('.m-session')).not.toHaveAttribute('data-keyboard')
      await waitFor(() => {
        expect(document.querySelector('.ms-thin [data-testid="terminal-presentation"]')).not.toBeNull()
      })
      const keyboard = programKeyboard()
      if (keyboard === null) throw new Error('no program keyboard')
      act(() => {
        keyboard.focus()
      })
      fireEvent.keyDown(keyboard, { key: 'q', code: 'KeyQ' })
      const refused = "That key did not reach the program: the view is waiting for the session's screen."
      await waitFor(() => {
        expect(document.querySelector('.ms-thin')).toHaveAttribute('data-tier', 'unsent')
      })
      expect(document.querySelector('.ms-thin')).toHaveTextContent(refused)
      // Where each element that holds the words stands, from itself up, so that a second one is found by its place.
      const placesOf = () =>
        screen
          .queryAllByText(refused)
          .map((node) => {
            const chain: string[] = []
            for (let at: Element | null = node; at !== null && chain.length < 6; at = at.parentElement) {
              chain.push(`${at.tagName.toLowerCase()}${at.className === '' ? '' : `.${String(at.className).split(' ')[0]}`}`)
            }
            return chain.join(' < ')
          })
          .join(' | ')
      // The tray stands open after `onTerminal` and holds the same words whole, beside the line's: the page says them
      // once outside it, and the tray holds them once.
      expect(screen.getByRole('button', { name: 'More keys and options' })).toHaveAttribute('aria-expanded', 'true')
      const stands = screen.getAllByText(refused)
      const outsideTray = stands.filter((node) => node.closest('.ms-tray') === null)
      expect(outsideTray, `the words stand once outside the tray; they stand at: ${placesOf()}`).toHaveLength(1)
      expect(stands.filter((node) => node.closest('.ms-tray') !== null)).toHaveLength(1)
      expect(screen.getByTestId('terminal-unsent')).toHaveTextContent(refused)
      expect(liveRegionsHolding(refused), 'the words are in one live region, the line, and not in the tray').toBe(1)
    })

    it('says why a paste did not reach the program above the statement, once, and the tray holds the words', async () => {
      const { port, controls } = fakeHost()
      controls.presentTerminal('viewport', 'size_mismatch')
      const person = await onTerminal(port)
      await takeControl(person, controls)
      expect(document.querySelector('.m-session')).not.toHaveAttribute('data-keyboard')
      await waitFor(() => {
        expect(document.querySelector('.ms-thin [data-testid="terminal-presentation"]')).not.toBeNull()
      })
      const keyboard = programKeyboard()
      if (keyboard === null) throw new Error('no program keyboard')
      act(() => {
        keyboard.focus()
      })
      fireEvent.paste(keyboard, { clipboardData: { getData: () => 'x'.repeat(64 * 1024) } })
      const refused = 'That paste did not reach the program: it is longer than one input can carry.'
      await waitFor(() => {
        expect(document.querySelector('.ms-thin')).toHaveAttribute('data-tier', 'unsent')
      })
      expect(document.querySelector('.ms-thin')).toHaveTextContent(refused)
      // The tray stands open after `onTerminal`: it holds the same words, whole, beside the line's.
      expect(screen.getByTestId('terminal-unsent')).toHaveTextContent(refused)
      expect(liveRegionsHolding(refused), 'the words are in one live region, the line, and not in the tray').toBe(1)
    })
  })

  it('says why a row key did not reach the program with no focus in the field, above the statement, once, until a key that goes', async () => {
    const { port, controls } = fakeHost()
    controls.presentTerminal('viewport', 'size_mismatch')
    controls.holdTerminalViews()
    controls.holdTerminalMoves()
    const person = await onTerminal(port, { terminalShows: false })
    await waitFor(() => {
      expect(controls.terminalViews).toHaveLength(1)
    })
    act(() => {
      controls.terminalViews[0]?.attach()
    })
    await person.click(screen.getByRole('switch', { name: 'Take control', checked: false }))
    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Escape' })).toBeEnabled()
    })
    await waitFor(() => {
      expect(document.querySelector('.ms-thin')).toHaveAttribute('data-tier', 'presentation')
    })
    const field = programKeyboard()
    if (field === null) throw new Error('no program keyboard')
    expect(field, 'the program’s field has no focus').not.toHaveFocus()
    // A key of the row is refused while the view waits for the session's screen: its words stand in the line, above the statement.
    await person.click(screen.getByRole('button', { name: 'Escape' }))
    await waitFor(() => {
      expect(document.querySelector('.ms-thin')).toHaveAttribute('data-tier', 'unsent')
    })
    const refused = /That key did not reach the program[^.]*\./.exec(document.querySelector('.ms-thin')?.textContent ?? '')?.[0]
    if (refused === undefined) throw new Error('the line does not hold the refusal')
    expect(field, 'the program’s field still has no focus').not.toHaveFocus()
    const regionsHolding = (words: string): number =>
      Array.from(document.querySelectorAll('[role="status"], [role="alert"], [aria-live]:not([aria-live="off"])')).filter(
        (region) => (region.textContent ?? '').includes(words)
      ).length
    expect(regionsHolding(refused), 'the words are in one live region, the line').toBe(1)
    // The statement comes back after the next key that goes.
    act(() => {
      controls.terminalViews[0]?.show()
    })
    await person.click(screen.getByRole('button', { name: 'Escape' }))
    await waitFor(() => {
      expect(document.querySelector('.ms-thin')).toHaveAttribute('data-tier', 'presentation')
    })
    expect(screen.queryByText(refused)).toBeNull()
  })

  it('shows three compositions beside the status line and changes nothing in its live region', async () => {
    const { port, controls } = fakeHost()
    controls.presentTerminal('viewport', 'size_mismatch')
    const person = await onTerminal(port)
    await takeControl(person, controls)
    await waitFor(() => {
      expect(document.querySelector('.ms-thin [data-testid="terminal-presentation"]')).not.toBeNull()
    })
    const keyboard = programKeyboard()
    if (keyboard === null) throw new Error('no program keyboard')
    act(() => {
      keyboard.focus()
    })
    const line = document.querySelector<HTMLElement>('.ms-thin')
    if (line === null) throw new Error('no status line')
    const reading = () =>
      JSON.stringify({ words: line.textContent, tier: line.getAttribute('data-tier'), parts: line.children.length })
    const before = reading()
    const seen = watched(line)
    try {
      for (const words of ['mornin', 'good evenin', 'hello again']) {
        act(() => {
          fireEvent.compositionStart(keyboard, { data: '' })
          fireEvent.compositionUpdate(keyboard, { data: words })
        })
        const composing = await screen.findByTestId('terminal-composing')
        expect(composing).toHaveTextContent(words)
        expect(line.contains(composing), 'a composition stands outside the live line').toBe(false)
        expect(line.closest('.ms-thin-row')?.contains(composing), 'it stands in the row, beside the line').toBe(true)
        act(() => {
          fireEvent.compositionEnd(keyboard, { data: words })
        })
        await waitFor(() => {
          expect(screen.queryByTestId('terminal-composing')).toBeNull()
        })
      }
      expect(seen.records(), 'what the live line was changed by').toEqual([])
      expect(reading()).toBe(before)
    } finally {
      seen.stop()
    }
  })

  it('moves the focus to Attach again when the view ends with it in the program keyboard or on a terminal key', async () => {
    for (const where of ['keyboard', 'key'] as const) {
      const { port, controls } = fakeHost()
      const person = await onTerminal(port)
      await waitFor(() => {
        expect(screen.getAllByTestId('mobile-terminal-line').length).toBeGreaterThan(0)
      })
      await takeControl(person, controls)
      if (where === 'keyboard') programKeyboard()?.focus()
      else screen.getByRole('button', { name: 'Escape' }).focus()
      act(() => {
        controls.terminalViews[0]?.end('The session ended.')
      })
      await waitFor(() => {
        expect(screen.getByRole('button', { name: 'Attach again' })).toHaveFocus()
      })
      expect(screen.getByRole('switch', { name: 'Take control', checked: false })).toBeDisabled()
      cleanup()
    }
  })

  it('moves the focus from the mode button to Attach again when the view ends', async () => {
    const { port, controls } = fakeHost()
    const person = await onTerminal(port)
    await waitFor(() => {
      expect(screen.getAllByTestId('mobile-terminal-line').length).toBeGreaterThan(0)
    })
    await takeControl(person, controls)
    screen.getByRole('switch', { name: 'Take control', checked: true }).focus()
    act(() => {
      controls.terminalViews[0]?.end('The session ended.')
    })
    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Attach again' })).toHaveFocus()
    })
  })

  it('puts the focus on the mode button when Attach again is pressed from the keyboard, and leaves it where a pointer left it', async () => {
    for (const by of ['pointer', 'keyboard'] as const) {
      const { port, controls } = fakeHost()
      const person = await onTerminal(port)
      await waitFor(() => {
        expect(screen.getAllByTestId('mobile-terminal-line').length).toBeGreaterThan(0)
      })
      act(() => {
        controls.terminalViews[0]?.end('The session ended.')
      })
      const again = screen.getByRole('button', { name: 'Attach again' })
      if (by === 'keyboard') {
        again.focus()
        await person.keyboard('{Enter}')
      } else {
        await person.click(again)
      }
      await waitFor(() => {
        expect(controls.terminalViews).toHaveLength(2)
      })
      await waitFor(() => {
        expect(screen.getAllByTestId('mobile-terminal-line').length).toBeGreaterThan(0)
      })
      expect(screen.queryByTestId('attach-again'), by).toBeNull()
      if (by === 'keyboard') {
        expect(screen.getByRole('switch', { name: 'Take control', checked: false }), by).toHaveFocus()
      } else {
        expect(document.activeElement, by).toBe(document.body)
      }
      cleanup()
    }
  })

  it('puts the focus on the mode button when the view opens again by itself from Attach again, after a pointer press of it', async () => {
    const { port, controls } = fakeHost()
    const person = await onTerminal(port)
    await waitFor(() => {
      expect(screen.getAllByTestId('mobile-terminal-line').length).toBeGreaterThan(0)
    })
    act(() => {
      controls.terminalViews[0]?.end('The session ended.')
    })
    await person.click(screen.getByRole('button', { name: 'Attach again' }))
    await waitFor(() => {
      expect(controls.terminalViews).toHaveLength(2)
    })
    await waitFor(() => {
      expect(screen.getAllByTestId('mobile-terminal-line').length).toBeGreaterThan(0)
    })
    expect(screen.getByRole('switch', { name: 'Take control', checked: false })).not.toHaveFocus()
    act(() => {
      controls.terminalViews[1]?.end('The session ended again.')
    })
    screen.getByRole('button', { name: 'Attach again' }).focus()
    act(() => {
      // The connection was lost and comes back: an unchanged state is no coming back.
      controls.setConnected(false)
      controls.setConnected(true)
    })
    await waitFor(() => {
      expect(controls.terminalViews).toHaveLength(3)
    })
    await waitFor(() => {
      expect(screen.getAllByTestId('mobile-terminal-line').length).toBeGreaterThan(0)
    })
    await waitFor(() => {
      expect(screen.getByRole('switch', { name: 'Take control', checked: false })).toHaveFocus()
    })
  })

  it('pays the focus owed once the mode button can take it, unless the person put it on another control first', async () => {
    // While a software keyboard is up only the thin line and the view switch are hidden, and the
    // dock's control switch stays shown. The case needs the control switch out of sight, so the
    // stand-in hides all that the dock holds: while `hidden` holds, nothing in the dock is shown.
    let hidden = true
    Object.defineProperty(HTMLElement.prototype, 'checkVisibility', {
      configurable: true,
      value(this: HTMLElement) {
        return !(hidden && this.closest('.ms-dock') !== null)
      }
    })
    try {
      for (const elsewhere of [false, true]) {
        hidden = true
        const { port, controls } = fakeHost()
        const person = await onTerminal(port)
        await waitFor(() => {
          expect(screen.getAllByTestId('mobile-terminal-line').length).toBeGreaterThan(0)
        })
        await takeControl(person, controls)
        programKeyboard()?.focus()
        act(() => {
          controls.terminalViews[0]?.loseControl()
        })
        await waitFor(() => {
          expect(programKeyboard()).toBeNull()
        })
        expect(screen.getByRole('switch', { name: 'Take control', checked: false }), String(elsewhere)).not.toHaveFocus()
        if (elsewhere) {
          // Put on another control and let go again, with no commit between.
          const elsewhereControl = screen.getByRole('tab', { name: 'Chat' })
          elsewhereControl.focus()
          elsewhereControl.blur()
        }
        hidden = false
        // A new screen commits with no change of the focus, and finds the mode button shown.
        act(() => {
          controls.terminalViews[0]?.show()
        })
        await act(async () => {
          await new Promise((resolve) => {
            setTimeout(resolve, 0)
          })
        })
        if (elsewhere) {
          expect(screen.getByRole('switch', { name: 'Take control', checked: false }), 'settled').not.toHaveFocus()
        } else {
          expect(screen.getByRole('switch', { name: 'Take control', checked: false }), 'paid').toHaveFocus()
        }
        cleanup()
      }
    } finally {
      Reflect.deleteProperty(HTMLElement.prototype, 'checkVisibility')
    }
  })

  it('owes no focus to a view the person left: coming back to the terminal leaves the focus where it is', async () => {
    const { port, controls } = fakeHost()
    const person = await onTerminal(port)
    await waitFor(() => {
      expect(screen.getAllByTestId('mobile-terminal-line').length).toBeGreaterThan(0)
    })
    await takeControl(person, controls)
    programKeyboard()?.focus()
    // A tap on a phone moves no focus to the button it taps: the view closes under the field.
    fireEvent.click(screen.getByRole('tab', { name: 'Chat' }))
    await waitFor(() => {
      expect(programKeyboard()).toBeNull()
    })
    fireEvent.click(screen.getByRole('tab', { name: 'Terminal' }))
    await waitFor(() => {
      expect(screen.getByRole('switch', { name: 'Take control', checked: false })).toBeEnabled()
    })
    expect(screen.getByRole('switch', { name: 'Take control', checked: false })).not.toHaveFocus()
  })

  it('leaves the focus alone when control ends after the person put it on a control outside the composer and let it go', async () => {
    const { port, controls } = fakeHost()
    const person = await onTerminal(port)
    await waitFor(() => {
      expect(screen.getAllByTestId('mobile-terminal-line').length).toBeGreaterThan(0)
    })
    await takeControl(person, controls)
    programKeyboard()?.focus()
    const elsewhere = screen.getByRole('tab', { name: 'Chat' })
    elsewhere.focus()
    elsewhere.blur()
    expect(document.body).toHaveFocus()
    act(() => {
      controls.terminalViews[0]?.loseControl()
    })
    await waitFor(() => {
      expect(programKeyboard()).toBeNull()
    })
    await act(async () => {
      await new Promise((resolve) => {
        setTimeout(resolve, 0)
      })
    })
    expect(screen.getByRole('switch', { name: 'Take control', checked: false })).not.toHaveFocus()
    expect(document.body).toHaveFocus()
  })

  it('returns to view mode when control ends, says why, and moves focus from a key that can no longer be pressed', async () => {
    const { port, controls } = fakeHost()
    const person = await onTerminal(port)
    await waitFor(() => {
      expect(screen.getAllByTestId('mobile-terminal-line').length).toBeGreaterThan(0)
    })
    await takeControl(person, controls)
    const escape = screen.getByRole('button', { name: 'Escape' })
    escape.focus()
    expect(escape).toHaveFocus()
    act(() => {
      controls.terminalViews[0]?.loseControl()
    })
    // The switch's description and the status line both say why control ended.
    expect((await screen.findAllByText(LOST_CONTROL)).length).toBeGreaterThan(0)
    expect(escape).toBeDisabled()
    const mode = screen.getByRole('switch', { name: 'Take control', checked: false })
    expect(mode).toHaveFocus()
    expect(screen.getByRole('button', { name: 'Move the window up' })).toBeInTheDocument()
    // Asking again clears the words.
    await person.click(mode)
    await waitFor(() => {
      expect(screen.queryByText(LOST_CONTROL)).toBeNull()
    })
    // And from the program keyboard, which goes with control.
    await waitFor(() => {
      expect(programKeyboard()).not.toBeNull()
    })
    programKeyboard()?.focus()
    act(() => {
      controls.terminalViews[0]?.loseControl()
    })
    await waitFor(() => {
      expect(programKeyboard()).toBeNull()
    })
    await waitFor(() => {
      expect(screen.getByRole('switch', { name: 'Take control', checked: false })).toHaveFocus()
    })
  })

  it('asks the host for no take while the opening does not let the person control the session (KR-REQ-13.18)', async () => {
    const { port, controls } = fakeHost()
    // The session's own, as the store gives it: the same one at every render.
    const kept = { begin: () => ({ place: null, keep: () => undefined }) }
    const view = renderHook(
      ({ may }) => useTerminalView(port, SESSION_MAIN, () => ({ columns: 80, rows: 24 }), true, undefined, () => may, kept),
      { initialProps: { may: false } }
    )
    await waitFor(() => {
      expect(controls.terminalViews).toHaveLength(1)
    })
    await waitFor(() => {
      expect(view.result.current.frame).not.toBeNull()
    })
    const takes = () => controls.terminalViews[0]?.inputs.filter((input) => input.kind === 'take').length
    await act(async () => {
      view.result.current.takeControl()
    })
    expect(takes()).toBe(0)
    expect(view.result.current.controlTake()).toBeNull()
    // The same call, once the opening lets the person control the session, asks the host once.
    view.rerender({ may: true })
    await act(async () => {
      view.result.current.takeControl()
    })
    await waitFor(() => {
      expect(takes()).toBe(1)
    })
  })

  it('uses the Android keyboard state when no part of the session is covered', async () => {
    const { port } = fakeHost()
    await onTerminal(port)
    const root = document.documentElement
    const session = document.querySelector('.m-session')
    try {
      root.setAttribute('data-native-ime', '')
      await waitFor(() => { expect(session).toHaveAttribute('data-keyboard') })
      root.removeAttribute('data-native-ime')
      await waitFor(() => { expect(session).not.toHaveAttribute('data-keyboard') })
    } finally {
      root.removeAttribute('data-native-ime')
    }
  })

  it('lets the bar yield while a keyboard covers part of the session, and not for what lies under it', async () => {
    const { port } = fakeHost()
    // jsdom lays nothing out: a window 800 pixels high, and a session that ends 90 pixels above its
    // bottom, over the shell's padding and its tab bar.
    const window800 = Object.getOwnPropertyDescriptor(window, 'innerHeight')
    Object.defineProperty(window, 'innerHeight', { configurable: true, value: 800 })
    const rects = vi.spyOn(Element.prototype, 'getBoundingClientRect').mockImplementation(function (
      this: Element
    ) {
      if (this.classList.contains('m-shell')) return DOMRect.fromRect({ x: 0, y: 0, width: 390, height: 800 })
      return this.classList.contains('m-session')
        ? DOMRect.fromRect({ x: 0, y: 100, width: 390, height: 610 })
        : new DOMRect()
    })
    const root = document.documentElement
    try {
      await onTerminal(port)
      const session = document.querySelector<HTMLElement>('.m-session')
      expect(session?.style.getPropertyValue('--under-session')).toBe('90px')
      expect(session).not.toHaveAttribute('data-keyboard')
      // A keyboard that covers no more than what lies under the session covers none of it.
      act(() => {
        root.style.setProperty('--keyboard', '80px')
      })
      await act(async () => {
        await Promise.resolve()
      })
      expect(session).not.toHaveAttribute('data-keyboard')
      act(() => {
        root.style.setProperty('--keyboard', '300px')
      })
      await waitFor(() => {
        expect(session).toHaveAttribute('data-keyboard')
      })
      act(() => {
        root.style.removeProperty('--keyboard')
      })
      await waitFor(() => {
        expect(session).not.toHaveAttribute('data-keyboard')
      })
    } finally {
      rects.mockRestore()
      root.style.removeProperty('--keyboard')
      if (window800 === undefined) Reflect.deleteProperty(window, 'innerHeight')
      else Object.defineProperty(window, 'innerHeight', window800)
    }
  })

  it('sends a word composed while the tray opens and closes, once, where it ends in the field', async () => {
    const { port, controls } = fakeHost()
    const person = await onTerminal(port)
    await takeControl(person, controls)
    const field = programKeyboard()
    if (field === null) throw new Error('no program keyboard')
    act(() => {
      field.focus()
    })
    compose(field, 'compositionstart', '')
    // The tray takes no focus: the field and the input method keep the composition through both.
    const opener = screen.getByRole('button', { name: 'More keys and options' })
    await person.click(opener)
    await person.click(opener)
    expect(field).toHaveFocus()
    compose(field, 'compositionend', 'word')
    await afterTask()
    expect(textInputs(controls)).toEqual([{ kind: 'text', take: 1, text: 'word' }])
  })

  it('sends nothing for a composition that ends after the keyboard was lowered with the focus kept', async () => {
    const { port, controls } = fakeHost()
    // jsdom lays nothing out: a window 800 pixels high and a session that ends 90 pixels above its bottom
    // stand for the screen, and a cover of 300 pixels for the keyboard.
    const window800 = Object.getOwnPropertyDescriptor(window, 'innerHeight')
    Object.defineProperty(window, 'innerHeight', { configurable: true, value: 800 })
    const rects = vi.spyOn(Element.prototype, 'getBoundingClientRect').mockImplementation(function (
      this: Element
    ) {
      if (this.classList.contains('m-shell')) return DOMRect.fromRect({ x: 0, y: 0, width: 390, height: 800 })
      return this.classList.contains('m-session')
        ? DOMRect.fromRect({ x: 0, y: 100, width: 390, height: 610 })
        : new DOMRect()
    })
    const root = document.documentElement
    try {
      const person = await onTerminal(port)
      await takeControl(person, controls)
      const field = programKeyboard()
      if (field === null) throw new Error('no program keyboard')
      act(() => {
        root.style.setProperty('--keyboard', '300px')
      })
      await waitFor(() => {
        expect(document.querySelector('.m-session')).toHaveAttribute('data-keyboard')
      })
      act(() => {
        field.focus()
      })
      compose(field, 'compositionstart', '')
      // Android's Back lowers the keyboard, leaves the focus in the field and ends the composition.
      act(() => {
        root.style.removeProperty('--keyboard')
      })
      await waitFor(() => {
        expect(document.querySelector('.m-session')).not.toHaveAttribute('data-keyboard')
      })
      expect(field).toHaveFocus()
      compose(field, 'compositionend', 'lost')
      await afterTask()
      expect(textInputs(controls)).toEqual([])
      // The next composition is its own: it ends in the field and is sent.
      compose(field, 'compositionstart', '')
      compose(field, 'compositionend', 'kept')
      await afterTask()
      expect(textInputs(controls)).toEqual([{ kind: 'text', take: 1, text: 'kept' }])
    } finally {
      rects.mockRestore()
      root.style.removeProperty('--keyboard')
      if (window800 === undefined) Reflect.deleteProperty(window, 'innerHeight')
      else Object.defineProperty(window, 'innerHeight', window800)
    }
  })

  // Each way out that the screen makes, pressed so that it takes no focus (a click event with no press before it):
  // the composition open in the field is dropped, and the word that ends after it is not sent.
  for (const exit of [
    { name: 'the switch to the conversation', go: () => screen.getByRole('tab', { name: 'Chat' }) },
    { name: 'the kept output', go: () => screen.getByTestId('tray-output') }
  ]) {
    it(`sends nothing for a composition that ends after ${exit.name}`, async () => {
      const { port, controls } = fakeHost()
      const person = await onTerminal(port)
      await takeControl(person, controls)
      const field = programKeyboard()
      if (field === null) throw new Error('no program keyboard')
      act(() => {
        field.focus()
      })
      compose(field, 'compositionstart', '')
      fireEvent.click(exit.go())
      compose(field, 'compositionend', 'left')
      await afterTask()
      expect(textInputs(controls)).toEqual([])
    })
  }

  for (const recovery of ['release', 'hidden'] as const) {
    it('keeps unmarked Escape repeats out of the Android program and recovers on ' + recovery, async () => {
      const { port, controls } = fakeHost()
      const person = await onTerminal(port, { android: true })
      await takeControl(person, controls)
      const field = programKeyboard()
      if (field === null) throw new Error('no program keyboard')
      act(() => { field.focus() })
      const more = screen.getByRole('button', { name: 'More keys and options' })
      expect(more).toHaveAttribute('aria-expanded', 'true')
      const escape = { key: 'Escape', code: 'Escape', repeat: false }
      fireEvent.keyDown(field, escape)
      await waitFor(() => { expect(more).toHaveAttribute('aria-expanded', 'false') })
      expect(field).toHaveFocus()
      for (const repeat of [false, true, false]) {
        expect(fireEvent.keyDown(field, { ...escape, repeat })).toBe(false)
      }
      if (recovery === 'release') {
        expect(fireEvent.keyUp(document, escape)).toBe(false)
      } else {
        const visibility = vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('hidden')
        try {
          fireEvent(document, new Event('visibilitychange'))
        } finally {
          visibility.mockRestore()
        }
        fireEvent(document, new Event('visibilitychange'))
      }
      await afterTask()
      expect(programInputs(controls)).toEqual([])
      fireEvent.keyDown(field, escape)
      fireEvent.keyUp(field, escape)
      await afterTask()
      expect(programInputs(controls)).toMatchObject([
        { kind: 'key', key: 'Escape', event: 'press', take: 1 },
        { kind: 'key', key: 'Escape', event: 'release', take: 1 }
      ])
    })
  }

  it('keeps the repeats and the release of the Escape that closed the tray from the program', async () => {
    const { port, controls } = fakeHost()
    const person = await onTerminal(port)
    await takeControl(person, controls)
    const field = programKeyboard()
    if (field === null) throw new Error('no program keyboard')
    act(() => {
      field.focus()
    })
    const more = screen.getByRole('button', { name: 'More keys and options' })
    expect(more).toHaveAttribute('aria-expanded', 'true')
    // A held Escape: its press closes the tray, the key then repeats, and it is released.
    fireEvent.keyDown(field, { key: 'Escape', code: 'Escape' })
    await waitFor(() => {
      expect(more).toHaveAttribute('aria-expanded', 'false')
    })
    expect(field).toHaveFocus()
    fireEvent.keyDown(field, { key: 'Escape', code: 'Escape', repeat: true })
    fireEvent.keyDown(field, { key: 'Escape', code: 'Escape', repeat: true })
    fireEvent.keyDown(field, { key: 'Escape', code: 'Escape', repeat: true })
    fireEvent.keyUp(field, { key: 'Escape', code: 'Escape' })
    await afterTask()
    expect(programInputs(controls)).toEqual([])
    // The next press of Escape is the program's.
    fireEvent.keyDown(field, { key: 'Escape', code: 'Escape' })
    fireEvent.keyUp(field, { key: 'Escape', code: 'Escape' })
    await waitFor(() => {
      expect(programInputs(controls).map((input) => input.kind)).toContain('key')
    })
  })

  // The tray is opened by the control of the keys and by the host's statement above them. A press on either takes no
  // focus from the program's field: the focus stays, the software keyboard stays up, and the tray offers to hide it.
  for (const opener of [
    { name: 'the control of the keys', find: () => screen.getByRole('button', { name: 'More keys and options' }) },
    { name: 'the host’s statement', find: () => screen.getByTestId('terminal-presentation') }
  ]) {
    it(`keeps the program's focus and its keyboard where ${opener.name} opens the tray`, async () => {
      const { port, controls } = fakeHost()
      const window800 = Object.getOwnPropertyDescriptor(window, 'innerHeight')
      Object.defineProperty(window, 'innerHeight', { configurable: true, value: 800 })
      const rects = vi.spyOn(Element.prototype, 'getBoundingClientRect').mockImplementation(function (
        this: Element
      ) {
        if (this.classList.contains('m-shell')) return DOMRect.fromRect({ x: 0, y: 0, width: 390, height: 800 })
        return this.classList.contains('m-session')
          ? DOMRect.fromRect({ x: 0, y: 100, width: 390, height: 610 })
          : new DOMRect()
      })
      const root = document.documentElement
      try {
        const person = await onTerminal(port)
        await takeControl(person, controls)
        const more = screen.getByRole('button', { name: 'More keys and options' })
        // The tray stands open from `onTerminal`: shut it, so that the opener has the tray to open.
        await person.click(more)
        expect(more).toHaveAttribute('aria-expanded', 'false')
        act(() => {
          root.style.setProperty('--keyboard', '300px')
        })
        await waitFor(() => {
          expect(document.querySelector('.m-session')).toHaveAttribute('data-keyboard')
        })
        const field = programKeyboard()
        if (field === null) throw new Error('no program keyboard')
        act(() => {
          field.focus()
        })
        expect(field).toHaveFocus()
        await person.click(opener.find())
        await waitFor(() => {
          expect(more).toHaveAttribute('aria-expanded', 'true')
        })
        expect(field).toHaveFocus()
        expect(document.querySelector('.m-session')).toHaveAttribute('data-keyboard')
        expect(screen.getByRole('button', { name: 'Hide keyboard' })).toBeInTheDocument()
      } finally {
        rects.mockRestore()
        root.style.removeProperty('--keyboard')
        if (window800 === undefined) Reflect.deleteProperty(window, 'innerHeight')
        else Object.defineProperty(window, 'innerHeight', window800)
      }
    })
  }

  // The tray's first control while a keyboard is up. It is pressed here as a click with no press before it, so that the
  // press itself gives the control no focus to take from the field: the field leaves the focus only by the control's own act.
  it('lowers the keyboard from the tray: the field gives up the focus, the tray closes, the pane takes the focus and the program gets nothing', async () => {
    const { port, controls } = fakeHost()
    const window800 = Object.getOwnPropertyDescriptor(window, 'innerHeight')
    Object.defineProperty(window, 'innerHeight', { configurable: true, value: 800 })
    const rects = vi.spyOn(Element.prototype, 'getBoundingClientRect').mockImplementation(function (this: Element) {
      if (this.classList.contains('m-shell')) return DOMRect.fromRect({ x: 0, y: 0, width: 390, height: 800 })
      return this.classList.contains('m-session')
        ? DOMRect.fromRect({ x: 0, y: 100, width: 390, height: 610 })
        : new DOMRect()
    })
    const root = document.documentElement
    try {
      const person = await onTerminal(port)
      await takeControl(person, controls)
      const more = screen.getByRole('button', { name: 'More keys and options' })
      expect(more).toHaveAttribute('aria-expanded', 'true')
      // No keyboard yet: the tray has no control to lower one.
      expect(screen.queryByRole('button', { name: 'Hide keyboard' })).toBeNull()
      act(() => {
        root.style.setProperty('--keyboard', '300px')
      })
      await waitFor(() => {
        expect(document.querySelector('.m-session')).toHaveAttribute('data-keyboard')
      })
      const field = programKeyboard()
      if (field === null) throw new Error('no program keyboard')
      act(() => {
        field.focus()
      })
      expect(field).toHaveFocus()
      const before = programInputs(controls).length
      const pane = screen.getByTestId('mobile-terminal').closest<HTMLElement>('.m-pane')
      if (pane === null) throw new Error('no pane')
      const focusPane = vi.spyOn(pane, 'focus')

      fireEvent.click(screen.getByRole('button', { name: 'Hide keyboard' }))
      await afterTask()
      // The field gives up the focus, so the keyboard goes.
      expect(field).not.toHaveFocus()
      expect(document.activeElement?.matches('textarea, input')).not.toBe(true)
      // The tray closes.
      expect(more).toHaveAttribute('aria-expanded', 'false')
      expect(screen.queryByRole('group', { name: 'More terminal keys' })).toBeNull()
      // The pane holds the focus, taken with no scroll, so a screen reader and a hardware keyboard keep a place.
      expect(focusPane).toHaveBeenCalledWith({ preventScroll: true })
      expect(document.activeElement).toBe(pane)
      // Nothing went to the program.
      expect(programInputs(controls)).toHaveLength(before)
    } finally {
      rects.mockRestore()
      root.style.removeProperty('--keyboard')
      if (window800 === undefined) Reflect.deleteProperty(window, 'innerHeight')
      else Object.defineProperty(window, 'innerHeight', window800)
    }
  })

  it('keeps its controls in keyboard order: the keys, the tray control, the switch and the program keyboard', async () => {
    const { port, controls } = fakeHost()
    const person = await onTerminal(port)
    await waitFor(() => {
      expect(screen.getAllByTestId('mobile-terminal-line')).toHaveLength(8)
    })
    // The tray is closed: its keys and the window's moves stand between the switch and the row when open.
    const tray = screen.getByRole('button', { name: 'More keys and options' })
    if (tray.getAttribute('aria-expanded') === 'true') await person.click(tray)
    expect(screen.getByRole('button', { name: 'More keys and options' })).toHaveAttribute('aria-expanded', 'false')
    /** The names of the controls Tab reaches from `start`, in order. */
    const tabbing = async (start: HTMLElement): Promise<string[]> => {
      start.focus()
      const reached: string[] = []
      for (let step = 0; step < 24; step += 1) {
        await person.tab()
        const focused = document.activeElement
        reached.push(
          focused?.tagName === 'TEXTAREA'
            ? 'the program keyboard'
            : focused?.getAttribute('role') === 'switch'
              ? 'the switch'
              : (focused?.getAttribute('aria-label') ?? focused?.textContent ?? '')
        )
      }
      return reached
    }
    const at = (reached: string[], name: string) => reached.indexOf(name)
    // Watching: the tray control, then the switch, which stands at the end of the row. The keys wait for control, out of the way.
    const watching = await tabbing(tray)
    expect(at(watching, 'the switch')).toBe(0)
    expect(at(watching, 'Escape')).toBe(-1)
    // Controlling: the keys, the tray control, the switch and the program's keyboard, which keeps
    // Tab for the program: the focus stays in it.
    await takeControl(person, controls)
    const controlling = await tabbing(screen.getByRole('button', { name: 'Escape' }))
    expect(at(controlling, 'More keys and options')).toBeGreaterThan(-1)
    expect(at(controlling, 'the switch')).toBeGreaterThan(at(controlling, 'More keys and options'))
    expect(at(controlling, 'the program keyboard')).toBeGreaterThan(at(controlling, 'the switch'))
    expect(controlling.slice(at(controlling, 'the program keyboard'))).toEqual(
      controlling.slice(at(controlling, 'the program keyboard')).map(() => 'the program keyboard')
    )
    // The composer's row above the keys has its Send, off while the draft is empty: the program's field is another control.
    expect(screen.getByRole('button', { name: 'Send' })).toBeDisabled()
  })

  it('ends with the host words and attaches again when asked', async () => {
    const { port, controls } = fakeHost()
    const person = await onTerminal(port)
    await waitFor(() => {
      expect(screen.getAllByTestId('mobile-terminal-line')).toHaveLength(8)
    })
    act(() => {
      controls.terminalViews[0]?.end('This view was detached from the session.')
    })
    expect(screen.getByText('This view was detached from the session.')).toBeInTheDocument()
    // The last frame stays beneath the words.
    expect(screen.getAllByTestId('mobile-terminal-line')).toHaveLength(8)
    await person.click(screen.getByTestId('attach-again'))
    await waitFor(() => {
      expect(controls.terminalViews).toHaveLength(2)
    })
    await waitFor(() => {
      expect(screen.queryByText('This view was detached from the session.')).toBeNull()
    })
  })
})

describe("the phone's conversation draws each kind of entry as a row of its own, in words (KR-REQ-13.19)", () => {
  /** What each row of the conversation is and what it is called, in the order the phone shows them. */
  const rows = (): { row: string; label: string }[] =>
    [...document.querySelectorAll('[data-testid="mobile-conversation"] .m-node')].map((node) => ({
      row: node.getAttribute('data-row') ?? '',
      label:
        node.querySelector('.m-label, .m-quiet-label, .m-done')?.textContent ??
        node.querySelector('.visually-hidden')?.textContent?.trim() ??
        ''
    }))

  it('says a conversation started, a tool finished and a notice in words, never as identifiers', async () => {
    const { port } = fakeHost()
    render(
      <AppProvider port={port}>
        <OnSession sessionId={SESSION_MAIN} />
      </AppProvider>
    )
    await screen.findByText('Looking into why the reconnect test is flaky.')
    expect(rows()).toEqual([
      { row: 'quiet', label: 'Conversation started' },
      { row: 'message', label: 'Agent:' },
      { row: 'message', label: 'Agent:' },
      { row: 'tool', label: 'Tool finished' },
      { row: 'quiet', label: 'Notice' }
    ])
    const shown = screen.getByTestId('mobile-conversation').textContent ?? ''
    expect(shown).not.toMatch(/thread\.|tool\.|notification/)
  })

  it('names the end of a turn, a failed tool and a kind it does not know in words', async () => {
    const { port, controls } = fakeHost()
    controls.records.appendEntry(SESSION_MAIN, 'thread.continued', 'The turn was cancelled.')
    controls.records.appendEntry(SESSION_MAIN, 'thread.ended', 'Closed by the person.')
    controls.records.appendEntry(SESSION_MAIN, 'turn.ended', 'The turn is over.')
    controls.records.appendEntry(SESSION_MAIN, 'tool.failed', 'cargo test exited 101')
    controls.records.appendEntry(SESSION_MAIN, 'plan.revised', 'Two steps were added.')
    render(
      <AppProvider port={port}>
        <OnSession sessionId={SESSION_MAIN} />
      </AppProvider>
    )
    await screen.findByText('Two steps were added.')
    expect(rows().slice(-5)).toEqual([
      { row: 'quiet', label: 'Conversation continued' },
      { row: 'quiet', label: 'Conversation ended' },
      { row: 'done', label: 'Done' },
      { row: 'tool', label: 'Tool failed' },
      { row: 'quiet', label: 'Update' }
    ])
    // A failed tool is told apart by its words and its mark, not by its colour alone.
    expect(document.querySelector('[data-row="tool"][data-failed]')).not.toBeNull()
    // The identifier of the kind it does not know is data on the entry, not a word on the screen.
    expect(screen.getByTestId('mobile-conversation').textContent).not.toContain('plan.revised')
    expect(document.querySelector('[data-kind="plan.revised"]')).not.toBeNull()
  })
})

describe("the phone's session through the resize events of a turn of the phone (KR-REQ-13.19)", () => {
  /**
   * Makes the window `height` points high and tells the page, as a turn of the phone does. This environment lays
   * nothing out, so the composer keeps the one form that it measures here at both heights: its form never changes.
   * The browser cases of `e2e/phone-composer.spec.ts` cross the short form and the tall one.
   */
  function resizeTo(height: number): void {
    Object.defineProperty(window, 'innerHeight', { configurable: true, value: height })
    act(() => {
      window.dispatchEvent(new Event('resize'))
    })
  }

  it('keeps the field, its text and the focus on the field and on Send at each resize event', async () => {
    const person = userEvent.setup()
    const was = Object.getOwnPropertyDescriptor(window, 'innerHeight')
    try {
      const { port } = fakeHost()
      render(
        <AppProvider port={port}>
          <OnSession sessionId={SESSION_MAIN} />
        </AppProvider>
      )
      const field = await screen.findByLabelText('Message this session')
      await person.type(field, 'use the other file')
      expect(field).toHaveValue('use the other file')
      const send = screen.getByRole('button', { name: 'Send' })
      for (const [name, control] of [
        ['the field', field],
        ['Send', send]
      ] as const) {
        for (const height of [360, 844]) {
          control.focus()
          resizeTo(height)
          expect(screen.getByLabelText('Message this session'), `${name} at ${height}`).toBe(field)
          expect(field, `${name} at ${height}: the text`).toHaveValue('use the other file')
          expect(screen.getByRole('button', { name: 'Send' }), `${name} at ${height}: Send`).toBe(send)
          expect(control, `${name} at ${height}: the focus`).toHaveFocus()
        }
      }
    } finally {
      if (was === undefined) Reflect.deleteProperty(window, 'innerHeight')
      else Object.defineProperty(window, 'innerHeight', was)
    }
  })

  it('moves the page nowhere on a resize and a change of focus while no keyboard has been up', async () => {
    const person = userEvent.setup()
    const was = Object.getOwnPropertyDescriptor(window, 'innerHeight')
    const scrolled = vi.spyOn(window, 'scrollTo').mockImplementation(() => undefined)
    try {
      const { port } = fakeHost()
      render(
        <AppProvider port={port}>
          <div className="m-shell">
            <div className="m-main" data-testid="main-area">
              <OnSession sessionId={SESSION_MAIN} />
            </div>
          </div>
        </AppProvider>
      )
      const main = screen.getByTestId('main-area')
      // jsdom keeps no scroll position of its own: a plain value, which a put-back would write over.
      Object.defineProperty(main, 'scrollTop', { configurable: true, writable: true, value: 120 })
      const field = await screen.findByLabelText('Message this session')
      await person.type(field, 'x')
      resizeTo(360)
      screen.getByRole('button', { name: 'Send' }).focus()
      field.focus()
      resizeTo(844)
      field.blur()
      expect(main.scrollTop).toBe(120)
      expect(scrolled).not.toHaveBeenCalled()
    } finally {
      scrolled.mockRestore()
      if (was === undefined) Reflect.deleteProperty(window, 'innerHeight')
      else Object.defineProperty(window, 'innerHeight', was)
    }
  })
})
