/**
 * The phone's approval sheet draws the look that the reviewed table gives a request, and no other.
 * For the bundled Codex package at its method the sheet draws one strong answer, the refusal beside it
 * as the last row, and every other answer quiet above that row, in the data's order. Every other
 * request keeps every answer alike. A press moves no answer, and the focus never opens on one that
 * allows. The package's digest and method are read from the table, so a package upgrade moves one file.
 */

import { act, cleanup, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, describe, expect, it } from 'vitest'

import { bytesToBase64Url } from '@kalareach/protocol'
import type { AgentApprovalInspectResult, OfferedDecision, PendingResource } from '@kalareach/protocol'

import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import type { HostPort } from '../../src/host/port'
import table from '../../src/mobile/approval-emphasis/answers.json'
import { MobileApp } from '../../src/mobile/MobileApp'
import { ApprovalRequests } from '../../src/views/Approvals'

afterEach(() => {
  cleanup()
})

const SESSION_MAIN = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const SECOND = 'second-request'
const SECOND_WORDS = 'pnpm lint'
/** The card of the approval in the inbox. */
const APPROVAL_CARD = /Review\. Waiting for you\. An approval is waiting for you\./
/** The answer that the scripted host itself knows: it takes this one for whatever the phone sent. */
const TAKEN_BY_THE_HOST = 'approved'

type Decoding = AgentApprovalInspectResult['decoding']

interface Entry {
  digest: string
  name: string
  version: string
  methods: Record<string, Record<string, string>>
}

const entries = table.packages as unknown as readonly Entry[]

function entryOf(name: string, version: string): Entry {
  const found = entries.find((entry) => entry.name === name && entry.version === version)
  if (found === undefined) throw new Error(`the table has no entry for ${name} ${version}`)
  return found
}

const CODEX = entryOf('codex', '0.4.0')
const GEMINI = entryOf('gemini-cli', '0.5.0')
const METHOD = Object.keys(CODEX.methods).at(0) ?? ''
/** The four answers that the Codex package offers, as the phone gets them. */
const DECISIONS: readonly OfferedDecision[] = [
  { option_id: 'accept', label: 'Allow once' },
  { option_id: 'accept-for-session', label: 'Allow for this session' },
  { option_id: 'decline', label: 'Decline' },
  { option_id: 'decline-and-stop', label: 'Decline and stop' }
]
const IDS = DECISIONS.map((each) => each.option_id)
/** What each answer reads while the table names the request: the others quiet, the pair last. */
const PAIR_IDS = ['accept-for-session', 'decline-and-stop', 'decline', 'accept']
const PAIR_MARKS = ['quiet', 'quiet', 'refuse', 'strong']
const ALIKE = ['neutral', 'neutral', 'neutral', 'neutral']

/** The bytes of what the agent sent, as the wire writes them. */
function sourceOf(text: string): string {
  return bytesToBase64Url(new TextEncoder().encode(text))
}

/** What the scripted host's request is made to be. */
interface Scene {
  readonly digest?: string
  readonly method?: string
  readonly decisions?: readonly OfferedDecision[]
  /** The bytes of what the agent sent, as the wire writes them. */
  readonly source?: string
  /** The request cannot be answered here. */
  readonly unanswerable?: boolean
  /** The heading: the decoder's summary of the request. */
  readonly summary?: string
}

function sceneOf(decoding: Decoding, scene: Scene, summary: string | null): Decoding {
  return {
    ...decoding,
    package_digest: scene.digest ?? CODEX.digest,
    method: scene.method ?? METHOD,
    source_bytes: scene.source ?? decoding.source_bytes,
    projection: {
      ...decoding.projection,
      summary: summary ?? scene.summary ?? decoding.projection.summary,
      decisions: [...(scene.decisions ?? DECISIONS)]
    }
  }
}

/** A paired device's host whose approvals are what `scene` says; answers can be held back or refused. */
function host(scene: Scene = {}) {
  const { port, controls } = fakeHost()
  controls.reachAsPairedDevice()
  if (scene.unanswerable === true) {
    controls.records.setCapability(SESSION_MAIN, 'agent.approval', 'temporarily_unavailable', 'It is restarting.')
  }
  const state = { second: false, refuse: false, failRead: false, failInspect: false }
  const sent: string[] = []
  const sentFor: string[] = []
  let gate: Promise<void> | null = null
  let open: () => void = () => undefined
  let template: PendingResource | null = null
  const listed = port.sessionAgents.bind(port)
  const inspect = port.approvalInspect.bind(port)
  const respond = port.approvalRespond.bind(port)
  let firstRead: AgentApprovalInspectResult | null = null

  const wrapped: HostPort = {
    ...port,
    sessionAgents: async (sessionId, opening) => {
      if (state.failRead) throw new Error('The host cannot be reached.')
      const found = await listed(sessionId, opening)
      template ??= found.resources.find((each) => each.kind === 'approval' && each.state === 'pending') ?? null
      if (template === null || !state.second) return found
      const newer: PendingResource = {
        ...template,
        resource_id: SECOND,
        recorded_at: String(Number(template.recorded_at) + 1000)
      }
      return { ...found, resources: [...found.resources, newer] }
    },
    approvalInspect: async (params) => {
      if (params.resource_id === SECOND) {
        if (firstRead === null) throw new Error('the first request was never read')
        return { ...firstRead, decoding: sceneOf(firstRead.decoding, scene, SECOND_WORDS) }
      }
      if (state.failInspect) throw new Error('The host could not read the request.')
      const found = await inspect(params)
      firstRead ??= found
      return { ...found, decoding: sceneOf(found.decoding, scene, null) }
    },
    approvalRespond: async (params) => {
      sent.push(params.option_id)
      sentFor.push(params.resource_id)
      if (gate !== null) await gate
      if (state.refuse) throw new Error('The host did not take the answer.')
      return respond({ ...params, option_id: TAKEN_BY_THE_HOST })
    }
  }
  return {
    port: wrapped,
    controls,
    state,
    sent,
    sentFor,
    hold: () => {
      gate = new Promise<void>((resolve) => {
        open = resolve
      })
    },
    release: () => {
      open()
    }
  }
}

/** The answers in the sheet's foot, in the order they stand, and what each says of itself. */
function drawn() {
  const buttons = Array.from(
    screen
      .getByTestId('needs-you-foot')
      .querySelectorAll<HTMLButtonElement>('.approval-decisions [data-option], .approval-pair [data-option]')
  )
  return {
    ids: buttons.map((each) => each.getAttribute('data-option')),
    marks: buttons.map((each) => each.getAttribute('data-emphasis')),
    indices: buttons.map((each) => (each.parentElement === null ? -1 : Array.from(each.parentElement.children).indexOf(each))),
    disabled: buttons.map((each) => each.disabled),
    primary: buttons.filter((each) => each.classList.contains('btn-primary')).map((each) => each.getAttribute('data-option'))
  }
}

/**
 * Opens the phone on its inbox and the sheet of the approval, and waits until its answers are drawn
 * and the device knows what it may do: they stand turned on, or the request says why it cannot be
 * answered here.
 */
async function openApproval(port: HostPort, unanswerable = false): Promise<HTMLElement> {
  render(
    <AppProvider port={port}>
      <MobileApp surface="ios" storage={null} />
    </AppProvider>
  )
  await userEvent.click(await screen.findByRole('button', { name: APPROVAL_CARD }))
  const approval = await screen.findByTestId('approval')
  await waitFor(() => {
    expect(drawn().ids.length).toBeGreaterThan(0)
    if (unanswerable) expect(screen.getByTestId('approval-unavailable')).toHaveTextContent('It is restarting')
    else expect(drawn().disabled).not.toContain(true)
  })
  // The answers take a press only after they have stood still.
  await stoodStill()
  return approval
}

/** Waits until the sheet's answers take a press. */
async function stoodStill(): Promise<void> {
  await waitFor(() => {
    expect(screen.getByTestId('needs-you-sheet')).toHaveAttribute('data-settled', 'true')
  })
}

/** Has every read that happens while the page is shown happen now. */
async function readNow(): Promise<void> {
  await act(async () => {
    document.dispatchEvent(new Event('visibilitychange'))
    await Promise.resolve()
  })
}

/** Whether the focus stands on one of the answers. */
function focusIsOnAnAnswer(): boolean {
  return (document.activeElement?.closest('[data-option]') ?? null) !== null
}

describe('the answers of an approval on the phone', () => {
  it('draws the one strong answer with its refusal as the last row and the two others quiet above, in the data order', async () => {
    await openApproval(host().port)
    const shown = drawn()
    expect(shown.ids, 'the others stand above in the data order, then the refusal, then the strong answer').toEqual(PAIR_IDS)
    expect(shown.marks).toEqual(PAIR_MARKS)
    expect(shown.indices, 'the two others are rows of the list, the refusal and the strong answer the last row').toEqual([0, 1, 0, 1])
    expect(shown.primary, 'the strong answer is the look\'s primary button, and no other answer is').toEqual(['accept'])
    expect(shown.disabled, 'the pair is turned on together with the others').toEqual([false, false, false, false])
    expect(
      screen.getByTestId('needs-you-foot').querySelector('.approval-decisions')?.getAttribute('data-look'),
      'the row is drawn as a pair'
    ).toBe('pair')
  })

  it('stands the sentence first in the block, then the quiet rows, then the pair, and the way to the session outside it', async () => {
    await openApproval(host().port)
    const foot = screen.getByTestId('needs-you-foot')
    const rows = within(foot).getByTestId('needs-you-foot-rows')
    const place = foot.querySelector('.nu-foot-pair')
    expect(place, 'the foot has a place for the pair').not.toBeNull()
    expect(rows.querySelector('.approval-pair'), 'the pair is not among the quiet rows').toBeNull()
    const sentence = within(foot).getByTestId('approval-authority')
    expect(
      sentence.compareDocumentPosition(rows) & Node.DOCUMENT_POSITION_FOLLOWING,
      'the sentence stands before the quiet rows'
    ).not.toBe(0)
    expect(sentence.id, 'the sentence can describe an answer').not.toBe('')
    for (const answer of Array.from(foot.querySelectorAll('[data-option]'))) {
      expect(answer.getAttribute('aria-describedby'), 'every answer is described by the sentence').toBe(sentence.id)
    }
    expect(
      Array.from(place?.querySelectorAll('[data-option]') ?? []).map((each) => each.getAttribute('data-option')),
      'the refusal, then the allowing answer'
    ).toEqual(['decline', 'accept'])
    expect(
      Array.from(rows.querySelectorAll('[data-option]')).map((each) => each.getAttribute('data-option')),
      'the other answers stand in the rows'
    ).toEqual(['accept-for-session', 'decline-and-stop'])
    expect(foot.querySelector('.nu-open'), 'the way to the session is not an answer: it is not in the block').toBeNull()
    expect(document.querySelector('.sheet .nu-open'), 'the way to the session goes by with the request').not.toBeNull()
    expect(
      rows.compareDocumentPosition(place as Node) & Node.DOCUMENT_POSITION_FOLLOWING,
      'the pair follows the rows'
    ).not.toBe(0)
    expect(within(place as HTMLElement).getByRole('group'), 'the pair is named by the request').toHaveAccessibleName(
      /\S/
    )
  })

  it('gives the strong look by the table and not by the place of the answer when the decisions are reordered', async () => {
    const reordered = [DECISIONS[3], DECISIONS[2], DECISIONS[1], DECISIONS[0]].filter(
      (each): each is OfferedDecision => each !== undefined
    )
    await openApproval(host({ decisions: reordered }).port)
    const shown = drawn()
    expect(shown.ids, 'the others in the order offered, then the refusal, then the strong answer').toEqual([
      'decline-and-stop',
      'accept-for-session',
      'decline',
      'accept'
    ])
    expect(shown.marks).toEqual(PAIR_MARKS)
  })

  it('keeps the strong look when the source and the heading hold a tab, a line feed and a carriage return', async () => {
    const white = '\t\n\r'
    await openApproval(host({ source: sourceOf(`{"command":"ls${white}build"}`), summary: `ls${white}build` }).port)
    expect(drawn().marks, 'white space is drawn as it is sent: the answers keep the table’s look').toEqual(PAIR_MARKS)
  })

  it.each(IDS)('sends exactly the identifier of the answer %s when it is pressed', async (id) => {
    const world = host()
    const approval = await openApproval(world.port)
    const button = screen.getByTestId('needs-you-foot').querySelector<HTMLButtonElement>(`[data-option="${id}"]`)
    expect(button, `the foot draws the answer ${id}`).not.toBeNull()
    if (button === null) return
    await userEvent.click(button)
    await waitFor(() => {
      expect(world.sent).toHaveLength(1)
    })
    expect(world.sent, 'the option sent is the pressed one, once').toEqual([id])
    expect(world.sentFor, 'for the request that is drawn').toEqual([approval.getAttribute('data-resource')])
  })

  const NEUTRAL: readonly { readonly name: string; readonly scene: Scene }[] = [
    {
      name: 'the same answers are offered at another digest',
      scene: { digest: 'B'.repeat(42) + 'A' }
    },
    {
      name: 'another package is asked, with an answer named accept',
      scene: { digest: GEMINI.digest }
    },
    {
      name: 'the source is cut',
      scene: { source: bytesToBase64Url(new TextEncoder().encode('x'.repeat(5000))) }
    },
    {
      name: 'the source cannot be read',
      scene: { source: '!!!' }
    },
    {
      name: 'the source holds a replaced character',
      scene: { source: bytesToBase64Url(new Uint8Array([0x61, 0xff, 0x62])) }
    },
    {
      name: 'the source holds a right-to-left override inside a command',
      scene: { source: sourceOf(`{"command":"ls ${String.fromCodePoint(0x202e)}gpj.txt"}`) }
    },
    {
      name: 'the source holds a zero-width space',
      scene: { source: sourceOf(`{"command":"rm${String.fromCodePoint(0x200b)} -rf build"}`) }
    },
    {
      name: 'the source holds a C1 control character',
      scene: { source: sourceOf(`{"command":"ls${String.fromCodePoint(0x85)}build"}`) }
    },
    {
      name: 'the source holds a delete control character',
      scene: { source: sourceOf(`{"command":"ls${String.fromCodePoint(0x7f)}build"}`) }
    },
    {
      name: 'the source holds a line separator',
      scene: { source: sourceOf(`{"command":"ls${String.fromCodePoint(0x2028)}build"}`) }
    },
    {
      name: 'the source holds a braille pattern blank',
      scene: { source: sourceOf(`{"command":"ls${String.fromCodePoint(0x2800)}build"}`) }
    },
    {
      name: 'the source holds a control character below the space',
      scene: { source: sourceOf(`{"command":"ls${String.fromCodePoint(0x01)}build"}`) }
    },
    {
      name: 'the source holds a variation selector after a letter',
      scene: { source: sourceOf(`{"command":"l${String.fromCodePoint(0xfe0f)}s build"}`) }
    },
    {
      name: 'the source holds a Hangul filler',
      scene: { source: sourceOf(`{"command":"ls${String.fromCodePoint(0x3164)}build"}`) }
    },
    {
      name: 'the heading holds a right-to-left override',
      scene: { summary: `ls ${String.fromCodePoint(0x202e)}gpj.txt` }
    },
    {
      name: 'the heading holds a line separator',
      scene: { summary: `ls${String.fromCodePoint(0x2028)}build` }
    }
  ]

  // The title is made with %s from the table's own words: a title made with $name is cut at forty
  // characters, and a case whose title is cut cannot be run by its name.
  it.each(NEUTRAL.map(({ name, scene }): [string, Scene] => [name, scene]))(
    'keeps every answer neutral, in the data order, when %s',
    async (_name, scene) => {
      await openApproval(host(scene).port)
      const shown = drawn()
      expect(shown.marks).toEqual(ALIKE)
      expect(shown.ids).toEqual(IDS)
      expect(shown.primary, 'no answer takes the strong look').toEqual([])
      expect(
        screen.getByTestId('needs-you-foot').querySelector('.approval-decisions')?.getAttribute('data-look')
      ).toBe('neutral')
      expect(screen.getByTestId('needs-you-foot').querySelector('.approval-pair'), 'no pair is drawn').toBeNull()
    }
  )

  it('turns off every answer of a request that cannot be answered here, each in its place and neutral', async () => {
    await openApproval(host({ unanswerable: true }).port, true)
    const shown = drawn()
    expect(shown.disabled).toEqual([true, true, true, true])
    expect(shown.ids, 'every answer keeps the place it has where the request can be answered').toEqual(PAIR_IDS)
    expect(shown.indices).toEqual([0, 1, 0, 1])
    expect(shown.marks, 'none takes the strong look').toEqual(ALIKE)
    expect(shown.primary).toEqual([])
  })

  it('moves no answer when the request becomes answerable or stops being so while the sheet is open, and the looks follow', async () => {
    const world = host({ unanswerable: true })
    await openApproval(world.port, true)
    const before = drawn()
    expect(before.ids).toEqual(PAIR_IDS)
    expect(before.marks).toEqual(ALIKE)

    // The capability comes back: the answers turn on and take the looks, and none moves.
    world.controls.records.setCapability(SESSION_MAIN, 'agent.approval', 'qualified_available')
    await readNow()
    await waitFor(() => {
      expect(drawn().disabled).toEqual([false, false, false, false])
    })
    const answerable = drawn()
    expect(answerable.ids, 'the order does not change when the request becomes answerable').toEqual(before.ids)
    expect(answerable.indices, 'each answer keeps its place among its siblings').toEqual(before.indices)
    expect(answerable.marks, 'the looks follow the capability').toEqual(PAIR_MARKS)

    // It goes away again: the answers turn off and read neutral, and none moves.
    world.controls.records.setCapability(SESSION_MAIN, 'agent.approval', 'temporarily_unavailable', 'It is restarting.')
    await readNow()
    await waitFor(() => {
      expect(drawn().disabled).toEqual([true, true, true, true])
    })
    const gone = drawn()
    expect(gone.ids).toEqual(before.ids)
    expect(gone.indices).toEqual(before.indices)
    expect(gone.marks).toEqual(ALIKE)
  })

  it('moves no answer at a press: the order and each place stay, every answer reads neutral while the lock holds, and the looks come back with it', async () => {
    const world = host()
    world.hold()
    world.state.refuse = true
    await openApproval(world.port)
    const before = drawn()
    expect(before.ids).toEqual(PAIR_IDS)
    expect(before.marks).toEqual(PAIR_MARKS)

    await userEvent.click(within(screen.getByTestId('needs-you-foot')).getByRole('button', { name: 'Allow once' }))
    await waitFor(() => {
      expect(world.sent).toEqual(['accept'])
    })
    await waitFor(() => {
      expect(drawn().marks).toEqual(ALIKE)
    })
    const locked = drawn()
    expect(locked.ids, 'the order does not change at a press').toEqual(before.ids)
    expect(locked.indices, 'each answer keeps its place among its siblings').toEqual(before.indices)
    expect(locked.disabled, 'the answers are turned off while the lock holds').toEqual([true, true, true, true])

    // The host does not take the answer, the lock opens and the looks come back.
    world.release()
    await waitFor(() => {
      expect(drawn().marks).toEqual(PAIR_MARKS)
    })
    const after = drawn()
    expect(after.ids).toEqual(before.ids)
    expect(after.indices).toEqual(before.indices)
    expect(after.disabled).toEqual([false, false, false, false])
  })

  it('opens the sheet with the focus on its first stop, the close control of the head, and on no answer', async () => {
    // Every focus that arrives in the document from before the open, through the opening effects and
    // one later read, is recorded (to a fixed bound), so that an answer that takes the focus for a
    // moment and gives it up again is seen too. Judged first as to the answers (plain assertions),
    // then as to the close control.
    const arrived: Element[] = []
    const record = (event: FocusEvent) => {
      if (event.target instanceof Element && arrived.length < 200) arrived.push(event.target)
    }
    const onAnAnswer = () => arrived.filter((each) => each.closest('[data-option]') !== null).length
    document.addEventListener('focusin', record)
    try {
      await openApproval(host().port)
      await readNow()
      expect(onAnAnswer(), 'no answer took the focus from the open to the read').toBe(0)
      expect(focusIsOnAnAnswer()).toBe(false)
      await waitFor(() => {
        expect(screen.getByRole('button', { name: 'Close item' })).toHaveFocus()
      })
      await readNow()
      expect(onAnAnswer(), 'no answer took the focus at any later moment').toBe(0)
    } finally {
      document.removeEventListener('focusin', record)
    }
  })

  it('moves to the next request with the focus on its heading and on no answer', async () => {
    const world = host()
    const approval = await openApproval(world.port)
    const opened = approval.getAttribute('data-resource')
    expect(opened).not.toBeNull()
    world.state.second = true
    await readNow()
    await waitFor(() => {
      expect(screen.getByTestId('needs-you-step')).toHaveTextContent(/^Request \d of 2$/)
    })
    await userEvent.click(within(screen.getByTestId('needs-you-foot')).getByRole('button', { name: 'Allow once' }))
    await screen.findByTestId('needs-you-ended')
    await userEvent.click(await screen.findByRole('button', { name: /^Next request/ }))
    await waitFor(() => {
      expect(screen.getByRole('heading', { name: SECOND_WORDS })).toHaveFocus()
    })
    expect(focusIsOnAnAnswer()).toBe(false)
    expect(drawn().marks, 'the next request is drawn as a pair too').toEqual(PAIR_MARKS)
  })

  it('keeps the request and its answers drawn while a read fails, and says so in the body', async () => {
    const world = host()
    await openApproval(world.port)
    const before = drawn()
    world.state.failRead = true
    await readNow()
    const banner = await screen.findByText('The requests waiting here were last read some time ago')
    expect(screen.getByTestId('needs-you-foot').contains(banner), 'the failure is said in the body').toBe(false)
    expect(drawn(), 'every answer stays where it is, with its look').toEqual(before)
    world.state.failRead = false
    await readNow()
    await waitFor(() => {
      expect(screen.queryByText('The requests waiting here were last read some time ago')).toBeNull()
    })
    expect(drawn()).toEqual(before)
  })

  it('keeps the answers drawn while the inspection of the request fails, and says so in the body', async () => {
    const world = host()
    await openApproval(world.port)
    const before = drawn()
    world.state.failInspect = true
    await readNow()
    const notice = await screen.findByTestId('approval-reread-failed')
    expect(screen.getByTestId('needs-you-foot').contains(notice), 'the failure is said in the body').toBe(false)
    expect(drawn(), 'every answer stays where it is, with its look').toEqual(before)
    world.state.failInspect = false
    await readNow()
    await waitFor(() => {
      expect(screen.queryByTestId('approval-reread-failed')).toBeNull()
    })
    expect(drawn()).toEqual(before)
  })
})

describe('the desktop page of approvals', () => {
  it('draws every answer as before, in the data order and with no look of its own', async () => {
    const { port } = host()
    render(
      <AppProvider port={port}>
        <ApprovalRequests sessionId={SESSION_MAIN} />
      </AppProvider>
    )
    const approval = await screen.findByTestId('approval')
    const decisions = Array.from(approval.querySelectorAll<HTMLElement>('.approval-decisions [data-option]'))
    expect(decisions.map((each) => each.getAttribute('data-option'))).toEqual(IDS)
    expect(
      decisions.map((each) => each.getAttribute('data-emphasis')),
      'no answer of the desktop page carries an emphasis attribute at all'
    ).toEqual(IDS.map(() => null))
    expect(approval.querySelector('.approval-decisions')?.getAttribute('data-look')).toBeNull()
    expect(approval.querySelector('.approval-pair'), 'the desktop draws no pair').toBeNull()
  })
})
