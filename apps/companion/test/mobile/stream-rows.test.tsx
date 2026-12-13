/**
 * What the rows of the phone's conversation cost and say.
 *
 * The rows are drawn from the host's log under the screen, which draws again for every key typed in the
 * composer. A row is drawn again only where something it shows changed, and its Markdown is read again
 * only where its text did.
 */

import type { AgentSnapshotEntry } from '@kalareach/protocol'
import { useEffect, type ReactNode } from 'react'
import { describe, expect, it, vi } from 'vitest'
import { act, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'

import { AppProvider, useApp } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { agentEntry } from '../../src/model/agent'
import type { ConversationItem } from '../../src/model/conversation'
import type { InputState } from '../../src/model/receipts'
import { useSessionStatus } from '../../src/mobile/model/session-status'
import { whereNow, type Where } from '../../src/mobile/model/where'
import type { Aim, OwnSend } from '../../src/mobile/model/stream'
import { Stream } from '../../src/mobile/session/Stream'
import { useStreamKeeper } from '../../src/mobile/session/stream-keeper'
import { useLifecycle } from '../../src/mobile/useLifecycle'
import { MobileSession } from '../../src/mobile/views/MobileSession'

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

/** How many times the Markdown renderer has been asked to read a text. */
const reads = vi.hoisted(() => ({ count: 0 }))

vi.mock('../../src/markdown/render', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../../src/markdown/render')>()
  return {
    ...actual,
    renderMarkdown: (...given: Parameters<typeof actual.renderMarkdown>) => {
      reads.count += 1
      return actual.renderMarkdown(...given)
    }
  }
})

/** The entries that the history holds: more than the window draws. */
const HISTORY = 450

/** The rows the window draws at most. */
const WINDOW = 400

type Answers = ReturnType<typeof useApp>['sessionAnswers']

function Screen({ where }: { readonly where?: Where }): ReactNode {
  const lifecycle = useLifecycle(null)
  const { application } = useSessionStatus(SESSION, true, null, where?.listedAt ?? null)
  return (
    <MobileSession
      sessionId={SESSION}
      grantId={null}
      surface="ios"
      lifecycle={lifecycle}
      connected={true}
      where={whereNow(where, application)}
      onBack={() => undefined}
    />
  )
}

/** Hands the window's answers of the host to the case, which supplies a draft reply. */
function Hand({ onAnswers }: { readonly onAnswers: (answers: Answers) => void }): ReactNode {
  const { sessionAnswers } = useApp()
  useEffect(() => {
    onAnswers(sessionAnswers)
  }, [sessionAnswers, onAnswers])
  return null
}

/** The entries of a log, one of each kind given. */
function entries(kinds: readonly string[]): ConversationItem[] {
  return kinds.map((kind, node) => {
    const body: AgentSnapshotEntry = {
      binding_revision: '1',
      kind,
      node: String(node),
      observed_at: '0',
      omitted_text_bytes: '0',
      text: `row ${String(node)}`,
      turn_id: null
    }
    return { source: 'entry', ...agentEntry('instance', body) }
  })
}

/** A log of `count` messages of the agent. */
function log(count: number): ConversationItem[] {
  return entries(Array.from({ length: count }, () => 'message'))
}

/** Makes every row that is cut at twelve lines read as cut, as a long message is: jsdom measures no layout. */
function cutRows(): () => void {
  const inner = vi.spyOn(HTMLElement.prototype, 'offsetHeight', 'get').mockImplementation(function (this: HTMLElement) {
    return this.parentElement?.classList.contains('m-clip') === true ? 1000 : 0
  })
  const room = vi.spyOn(Element.prototype, 'clientHeight', 'get').mockImplementation(function (this: Element) {
    return this.classList.contains('m-clip') ? 100 : 0
  })
  return () => {
    inner.mockRestore()
    room.mockRestore()
  }
}

/** The sends of this device, drawn under the rows of the host's log, which is none unless the case gives one. */
function Sends({
  items = [],
  sends,
  aim
}: {
  readonly items?: readonly ConversationItem[]
  readonly sends: readonly OwnSend[]
  readonly aim: Aim | null
}): ReactNode {
  const keeper = useStreamKeeper()
  return (
    <Stream
      items={items}
      sends={sends}
      aim={aim}
      earlierRun={false}
      caption={null}
      notes={[]}
      panel={null}
      foot={null}
      emptyWords={null}
      openLink={() => undefined}
      session="session-a"
      opening=""
      over={false}
      keeper={keeper}
    />
  )
}

function drawn(sends: readonly OwnSend[], aim: Aim | null): void {
  render(
    <AppProvider port={fakeHost().port}>
      <Sends sends={sends} aim={aim} />
    </AppProvider>
  )
}

/** Every phase of a send, by what the record says: the person's own choice to queue it is a phase of its own. */
const PHASES: readonly (readonly [phase: string, state: InputState, queued: boolean])[] = [
  ['pending', 'queued', false],
  ['held', 'sent', false],
  ['refused', 'refused', false],
  ['unknown', 'unknown', false],
  ['applied', 'applied', false],
  ['queued', 'applied', true]
]

describe('the words that a send says of itself, in every phase', () => {
  it.each(PHASES)('says "With files." for a send with files that is %s, and "Sent with files." for none', (_phase, state, queued) => {
    drawn([{ localId: 'a', text: '', state, error: null, createdAtMs: 1, shown: { after: null, files: true, queued } }], null)
    expect(screen.getByText('With files.')).toBeInTheDocument()
    expect(screen.queryByText('Sent with files.')).toBeNull()
  })

  it.each(PHASES)('says "With files." once under the words of a send that is %s', (_phase, state, queued) => {
    drawn([{ localId: 'a', text: 'read these', state, error: null, createdAtMs: 1, shown: { after: null, files: true, queued } }], null)
    expect(screen.getAllByText('With files.')).toHaveLength(1)
  })

  it.each(PHASES)('says "For an earlier conversation." for a send that is %s where the instance changed', (_phase, state, queued) => {
    drawn(
      [
        {
          localId: 'a',
          text: 'read these',
          state,
          error: null,
          createdAtMs: 1,
          shown: { after: null, files: false, queued },
          sentTo: { applicationInstanceId: 'old', agentBindingRevision: '1' }
        }
      ],
      { applicationInstanceId: 'new', agentBindingRevision: '1' }
    )
    expect(screen.getByText('For an earlier conversation.')).toBeInTheDocument()
    expect(screen.queryByText('Sent to an earlier conversation.')).toBeNull()
  })

  it.each(PHASES)('says nothing of an earlier conversation for a send that is %s where only the revision changed', (_phase, state, queued) => {
    drawn(
      [
        {
          localId: 'a',
          text: 'read these',
          state,
          error: null,
          createdAtMs: 1,
          shown: { after: null, files: false, queued },
          sentTo: { applicationInstanceId: 'same', agentBindingRevision: '1' }
        }
      ],
      { applicationInstanceId: 'same', agentBindingRevision: '2' }
    )
    expect(screen.queryByText(/earlier conversation/)).toBeNull()
  })

  it('says that a send the person queued went to the agent’s queue, and that no other did', () => {
    drawn(
      [
        { localId: 'a', text: 'one', state: 'applied', error: null, createdAtMs: 1, shown: { after: null, files: false, queued: true } },
        { localId: 'b', text: 'two', state: 'applied', error: null, createdAtMs: 1, shown: { after: null, files: false, queued: false } }
      ],
      null
    )
    expect(screen.getAllByText('Sent to the agent’s queue.')).toHaveLength(1)
    expect(screen.queryByText('Queued for the agent')).toBeNull()
  })
})

describe('the names of the controls of a cut row', () => {
  /** Opens the row in place, then the sheet of all its words, shuts the sheet by `label`, and says that no other control shuts it. */
  async function shutBy(more: HTMLElement, label: string): Promise<void> {
    const row = more.closest<HTMLElement>('.m-node, .m-own')
    expect(row, 'the row of the control').not.toBeNull()
    await userEvent.click(more)
    await userEvent.click(within(row ?? document.body).getByRole('button', { name: 'Show all' }))
    await screen.findByTestId('stream-sheet')
    expect(
      screen.getAllByRole('button', { name: /^Close / }).map((button) => button.getAttribute('aria-label')),
      'the controls that shut the sheet'
    ).toEqual([label])
    await userEvent.click(screen.getByRole('button', { name: label }))
    await waitFor(() => {
      expect(screen.queryByTestId('stream-sheet')).toBeNull()
    }, { timeout: 4000 })
  }

  it('names the speaker in each Show more, and shuts each kind of sheet by one fixed label', async () => {
    const restore = cutRows()
    try {
      const { port } = fakeHost()
      const mine: OwnSend = {
        localId: 'mine',
        text: 'my words',
        state: 'applied',
        error: null,
        createdAtMs: 1,
        shown: { after: null, files: false, queued: false }
      }
      render(
        <AppProvider port={port}>
          <Sends items={entries(['message', 'tool.finished', 'status.changed'])} sends={[mine]} aim={null} />
        </AppProvider>
      )
      // The tool's text is drawn when its row is opened.
      await userEvent.click(screen.getByRole('button', { name: /Tool finished/ }))
      const names = screen.getAllByRole('button', { name: /^Show more/ }).map((button) => button.getAttribute('aria-label'))
      expect(names).toEqual([
        'Show more of your message',
        'Show more of the agent’s message',
        'Show more of this output',
        'Show more of this output'
      ])
      expect(screen.queryAllByRole('button', { name: 'Show more' }), 'no control is named by the two words alone').toHaveLength(0)

      const [yours, agents, tool, quiet] = screen.getAllByRole('button', { name: /^Show more/ })
      for (const [control, label] of [
        [yours, 'Close this message'],
        [agents, 'Close this message'],
        [tool, 'Close this output'],
        [quiet, 'Close this output']
      ] as const) {
        expect(control, 'a control of a row').toBeDefined()
        await shutBy(control ?? document.body, label)
      }
    } finally {
      restore()
    }
  })
})

describe('the fade of the person’s own message', () => {
  it('does not run for an older send that Show earlier brings in, and runs for a send made now', async () => {
    const { port } = fakeHost()
    const items = log(100)
    const after = (at: number) => items[at]?.id ?? null
    const old: OwnSend = {
      localId: 'old',
      text: 'an old question',
      state: 'applied',
      error: null,
      createdAtMs: 1,
      shown: { after: after(5), files: false, queued: false }
    }
    const made: OwnSend = {
      localId: 'made',
      text: 'a new question',
      state: 'queued',
      error: null,
      createdAtMs: 1,
      shown: { after: after(99), files: false, queued: false }
    }
    const view = render(
      <AppProvider port={port}>
        <Sends items={items} sends={[old]} aim={null} />
      </AppProvider>
    )
    // The send follows a row that the window does not hold, and it is settled: it is not drawn.
    expect(screen.queryByText('an old question')).toBeNull()
    await userEvent.click(screen.getByRole('button', { name: 'Show earlier' }))
    const older = (await screen.findByText('an old question')).closest('.m-own-bubble')
    expect(older, 'the bubble of the older send').not.toBeNull()
    expect(older).not.toHaveAttribute('data-fresh')

    view.rerender(
      <AppProvider port={port}>
        <Sends items={items} sends={[old, made]} aim={null} />
      </AppProvider>
    )
    const now = (await screen.findByText('a new question')).closest('.m-own-bubble')
    expect(now).toHaveAttribute('data-fresh')
    expect(older).not.toHaveAttribute('data-fresh')
  })
})

describe('the line that says where the session is', () => {
  const listed = (): Where => ({ title: 'Work', application: 'Old program', listedAt: Date.now(), folder: 'project', computer: null })

  it('names the application that the host says is in front now, and not the one the list knew', async () => {
    const { port } = fakeHost()
    const read = await port.sessionRead({ session_id: SESSION })
    const waiting = { ...port, sessionRead: () => Promise.reject(new Error()) }
    let hand: Answers | null = null
    render(
      <AppProvider port={waiting}>
        <Screen where={listed()} />
        <Hand
          onAnswers={(answers) => {
            hand = answers
          }}
        />
      </AppProvider>
    )
    expect(await screen.findByText('Old program · project')).toBeInTheDocument()
    act(() => {
      hand?.begin(SESSION)?.({ ...read.session, state: 'live', application: 'New program' })
    })
    expect(await screen.findByText('New program · project')).toBeInTheDocument()
    expect(screen.queryByText('Old program · project')).toBeNull()
  })

  it('drops the application where the host says there is none in front', async () => {
    const { port } = fakeHost()
    const read = await port.sessionRead({ session_id: SESSION })
    const waiting = { ...port, sessionRead: () => Promise.reject(new Error()) }
    let hand: Answers | null = null
    render(
      <AppProvider port={waiting}>
        <Screen where={listed()} />
        <Hand
          onAnswers={(answers) => {
            hand = answers
          }}
        />
      </AppProvider>
    )
    expect(await screen.findByText('Old program · project')).toBeInTheDocument()
    act(() => {
      hand?.begin(SESSION)?.({ ...read.session, state: 'closed', application: null })
    })
    expect(await screen.findByText('project')).toBeInTheDocument()
  })
})

describe("the phone's conversation while the person types", () => {
  it('reads no Markdown and draws no row again for a key typed with the window full', async () => {
    const { port, controls } = fakeHost()
    for (let each = 1; each <= HISTORY; each += 1) {
      controls.records.appendEntry(SESSION, 'message', `## Step ${String(each)}\n\nThe **retry timer** waits on a *deadline*.`)
    }
    render(
      <AppProvider port={port}>
        <Screen />
      </AppProvider>
    )
    await screen.findByRole('heading', { name: `Step ${String(HISTORY)}` }, { timeout: 20_000 })
    // 'Show earlier' until the window draws all it can.
    for (let presses = 0; presses < 10; presses += 1) {
      const earlier = screen.queryByRole('button', { name: 'Show earlier' })
      if (earlier === null) break
      await userEvent.click(earlier)
    }
    expect(document.querySelectorAll('.m-stream .m-node'), 'the rows that the window draws').toHaveLength(WINDOW)

    const field = await screen.findByLabelText('Message this session')
    const before = reads.count
    await userEvent.type(field, 'a')
    expect(field).toHaveValue('a')
    expect(reads.count - before, 'texts read for one key typed').toBe(0)
  }, 120_000)
})
