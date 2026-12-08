/**
 * The answers of the sheet's foot take a press only after they have stood still, and the time starts
 * again at each cause that moves an answer or gives the person something new to read. Each case here
 * makes one cause through the real sheet (the phone's inbox, its card and the sheet it opens), holds
 * the clock in its hand, and presses an answer inside the time and again after it: the first sends
 * nothing, the second sends the pressed answer once.
 */

import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, describe, expect, it, vi } from 'vitest'

import type { AgentApprovalInspectResult, OfferedDecision, PendingResource, Receipt } from '@kalareach/protocol'

import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { QUESTION_SELECT } from '../../src/host/fake-questions'
import type { HostPort } from '../../src/host/port'
import table from '../../src/mobile/approval-emphasis/answers.json'
import { MobileApp } from '../../src/mobile/MobileApp'
import { ANSWERS_SETTLE_MS } from '../../src/mobile/needs-you/settle'

afterEach(() => {
  cleanup()
  vi.useRealTimers()
  document.documentElement.style.removeProperty('--keyboard')
})

const SECOND ='second-request'
const SECOND_WORDS = 'pnpm lint'
const APPROVAL_CARD = /Review\. Waiting for you\. An approval is waiting for you\./
const QUESTION_CARD = /Review\. Waiting for you\. A question is waiting for an answer\./
/** The answer that the scripted host itself knows: it takes this one for whatever the phone sent. */
const TAKEN_BY_THE_HOST = 'approved'
/** A digest that the reviewed table does not hold: the same answers are then all alike. */
const OTHER_DIGEST = 'B'.repeat(42) + 'A'

interface Entry {
  digest: string
  name: string
  version: string
  methods: Record<string, Record<string, string>>
}

function codexEntry(): Entry {
  const found = (table.packages as unknown as readonly Entry[]).find(
    (entry) => entry.name === 'codex' && entry.version === '0.4.0'
  )
  if (found === undefined) throw new Error('the table has no entry for codex')
  return found
}

const CODEX = codexEntry()
const METHOD = Object.keys(CODEX.methods).at(0) ?? ''
const DECISIONS: readonly OfferedDecision[] = [
  { option_id: 'accept', label: 'Allow once' },
  { option_id: 'accept-for-session', label: 'Allow for this session' },
  { option_id: 'decline', label: 'Decline' },
  { option_id: 'decline-and-stop', label: 'Decline and stop' }
]

/** The receipt of an answer that the host did not take. */
const REFUSED: Receipt = {
  accepted_deadline_ms: null,
  action_id: 'c4c4c4c4-0000-4000-8000-000000000001',
  actor_id: 'phone',
  error: null,
  method: 'agent.approval.respond',
  method_version: 1,
  payload_digest: '',
  reason: null,
  revision: '1',
  state: 'refused',
  updated_at_ms: '0'
}

/** A paired device's host: a second approval can arrive, the read can fail, and the digest can move. */
function host() {
  const { port, controls } = fakeHost()
  controls.reachAsPairedDevice()
  const state = {
    second: false,
    failRead: false,
    digest: null as string | null,
    // The host keeps an answer until the case lets it go (`release`), and then does not take it.
    hold: false,
    refuse: false,
    // The host answers with neither a receipt nor a result: what became of the answer is not known.
    unknown: false,
    // The reads give this label to the answer 'accept': its identifier, and every other answer, stay.
    relabel: null as string | null,
    release: null as (() => void) | null
  }
  const sent: string[] = []
  let template: PendingResource | null = null
  let firstRead: AgentApprovalInspectResult | null = null
  const listed = port.sessionAgents.bind(port)
  const inspect = port.approvalInspect.bind(port)
  const respond = port.approvalRespond.bind(port)
  const decodingOf = (decoding: AgentApprovalInspectResult['decoding'], summary: string | null) => ({
    ...decoding,
    package_digest: state.digest ?? CODEX.digest,
    method: METHOD,
    projection: {
      ...decoding.projection,
      summary: summary ?? decoding.projection.summary,
      decisions: DECISIONS.map((decision) =>
        state.relabel !== null && decision.option_id === 'accept' ? { ...decision, label: state.relabel } : decision
      )
    }
  })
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
        return { ...firstRead, decoding: decodingOf(firstRead.decoding, SECOND_WORDS) }
      }
      const found = await inspect(params)
      firstRead ??= found
      return { ...found, decoding: decodingOf(found.decoding, null) }
    },
    approvalRespond: async (params) => {
      sent.push(params.option_id)
      if (state.hold) {
        await new Promise<void>((resolve) => {
          state.release = resolve
        })
      }
      // The host refuses the answer: the request stays pending, to be answered again.
      if (state.refuse) return { receipt: REFUSED, value: null, action_id: REFUSED.action_id, answer_lost: false }
      if (state.unknown) return { receipt: null, value: null, action_id: null, answer_lost: false }
      return respond({ ...params, option_id: TAKEN_BY_THE_HOST })
    }
  }
  return { port: wrapped, controls, state, sent }
}

function start(port: HostPort): void {
  render(
    <AppProvider port={port}>
      <MobileApp surface="ios" storage={null} />
    </AppProvider>
  )
}

function inFoot() {
  return within(screen.getByTestId('needs-you-foot'))
}

/** Waits (on the real clock) until the sheet's answers take a press. */
async function stoodStill(): Promise<void> {
  await waitFor(() => {
    expect(screen.getByTestId('needs-you-sheet')).toHaveAttribute('data-settled', 'true')
  })
}

/** Waits until every answer of the foot is drawn and turned on. */
async function answersOn(): Promise<void> {
  await waitFor(() => {
    const buttons = Array.from(screen.getByTestId('needs-you-foot').querySelectorAll<HTMLButtonElement>('[data-option]'))
    expect(buttons.length).toBeGreaterThan(0)
    for (const each of buttons) expect(each).toBeEnabled()
  })
}

/** Has every read that happens while the page is shown happen now. */
async function readNow(): Promise<void> {
  await act(async () => {
    document.dispatchEvent(new Event('visibilitychange'))
    await Promise.resolve()
  })
}

/** Takes the clock in hand: the timers and `performance`, which `CommitButton` and the settle time read. */
function takeTheClock(): void {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'performance'] })
}

/**
 * Takes the clock in hand and lets the answers stand still on it. The sheet's own clock ran on the page's
 * time, so the moment from which a press counts is a reading of that time, and a press dated on the case's
 * clock before the clock has run on it again is refused whatever a cause does. A keyboard that comes starts
 * the clock on the case's time, and one whole time later it has run on it.
 */
async function standStillOnTheCaseClock(): Promise<void> {
  takeTheClock()
  act(() => {
    document.documentElement.style.setProperty('--keyboard', '200px')
  })
  await flush()
  pass(ANSWERS_SETTLE_MS)
}

/** Lets what a press or a read started run, with the clock in hand and no time passing. */
async function flush(): Promise<void> {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(0)
  })
}

/** Lets the page run, with no time passing, until `done` holds. */
async function until(done: () => boolean): Promise<void> {
  for (let turn = 0; turn < 60 && !done(); turn += 1) await flush()
  expect(done(), 'what the case waits for came').toBe(true)
}

function pass(milliseconds: number): void {
  act(() => {
    vi.advanceTimersByTime(milliseconds)
  })
}

/** Where a control stands on a phone, which the stand-in page lacks. */
const AT = { clientX: 195, clientY: 782 }

function place(control: HTMLElement): HTMLElement {
  vi.spyOn(control, 'getBoundingClientRect').mockReturnValue({
    left: 24,
    top: 760,
    right: 366,
    bottom: 804,
    width: 342,
    height: 44,
    x: 24,
    y: 760,
    toJSON: () => ({})
  })
  return control
}

/** A complete tap of a pointer on the control. */
function tap(control: HTMLElement): void {
  fireEvent.pointerDown(control, { ...AT, button: 0, pointerId: 1 })
  fireEvent.pointerUp(control, { ...AT, button: 0, pointerId: 1 })
  fireEvent.click(control, { ...AT, detail: 1 })
}

/** The answer of the foot with this name, placed. */
function answer(name: string): HTMLElement {
  return place(inFoot().getByRole('button', { name }))
}

async function openApproval(port: HostPort): Promise<void> {
  start(port)
  await userEvent.click(await screen.findByRole('button', { name: APPROVAL_CARD }))
  await screen.findByTestId('approval')
  await answersOn()
  await stoodStill()
}

describe('the answers of the sheet after each cause that moves them', () => {
  it('sends nothing for a press inside the time after a new request is under the sheet, and the pressed answer once after it', async () => {
    const world = host()
    await openApproval(world.port)
    world.state.second = true
    await readNow()
    await waitFor(() => {
      expect(screen.getByTestId('needs-you-step')).toHaveTextContent(/^Request \d of 2$/)
    })
    await userEvent.click(inFoot().getByRole('button', { name: 'Allow once' }))
    await screen.findByTestId('needs-you-ended')
    expect(world.sent).toEqual(['accept'])
    await standStillOnTheCaseClock()
    // Before the cause the answers take a press on the case's clock, so a refusal after it is the cause's.
    expect(screen.getByTestId('needs-you-sheet'), 'the answers stand still on the case clock and take a press').toHaveAttribute(
      'data-settled',
      'true'
    )
    act(() => {
      fireEvent.click(screen.getByRole('button', { name: /^Next request/ }))
    })
    await until(() => screen.queryByRole('heading', { name: SECOND_WORDS }) !== null)
    await until(() => inFoot().queryByRole('button', { name: 'Decline' })?.hasAttribute('disabled') === false)
    expect(
      screen.getByTestId('needs-you-sheet').getAttribute('data-settled'),
      'a new request under the sheet starts the time again'
    ).toBe('false')
    pass(ANSWERS_SETTLE_MS - 1)
    tap(answer('Decline'))
    await flush()
    expect(world.sent, 'a press that began 1 ms short of the time sends nothing').toEqual(['accept'])
    // The refused press started the clocks again: the next press comes one whole time after it.
    pass(ANSWERS_SETTLE_MS)
    tap(answer('Decline'))
    await flush()
    expect(world.sent, 'a press that began when the time had passed sends the pressed answer, once').toEqual([
      'accept',
      'decline'
    ])
  })

  it('sends nothing for a press inside the time after the answers come back with Try again, and the pressed answer once after it', async () => {
    const world = host()
    world.state.failRead = true
    start(world.port)
    await userEvent.click(await screen.findByRole('button', { name: APPROVAL_CARD }))
    await screen.findByText('The requests waiting here could not be read')
    // The clock of the sheet runs out with nothing to press; the host is reachable again.
    await stoodStill()
    world.state.failRead = false
    takeTheClock()
    act(() => {
      fireEvent.click(screen.getByRole('button', { name: 'Try again' }))
    })
    await until(() => {
      const buttons = Array.from(screen.getByTestId('needs-you-foot').querySelectorAll<HTMLButtonElement>('[data-option]'))
      return buttons.length > 0 && buttons.every((each) => !each.disabled)
    })
    pass(ANSWERS_SETTLE_MS - 1)
    tap(answer('Allow once'))
    await flush()
    expect(world.sent, 'a press that began 1 ms short of the time sends nothing').toEqual([])
    // The refused press started the clocks again: the next press comes one whole time after it.
    pass(ANSWERS_SETTLE_MS)
    tap(answer('Allow once'))
    await flush()
    expect(world.sent, 'a press that began when the time had passed sends the pressed answer, once').toEqual(['accept'])
  })

  it('sends nothing for a press inside the time after the same request takes a new shape, and the pressed answer once after it', async () => {
    const world = host()
    await openApproval(world.port)
    expect(screen.getByTestId('needs-you-foot').querySelector('.approval-pair'), 'the table names the request: a pair').not.toBeNull()
    await standStillOnTheCaseClock()
    // Before the cause the answers take a press on the case's clock, so a refusal after it is the cause's.
    expect(screen.getByTestId('needs-you-sheet'), 'the answers stand still on the case clock and take a press').toHaveAttribute(
      'data-settled',
      'true'
    )
    // The request's package moves while it waits: the same answers, no longer in the reviewed table, are all alike.
    world.state.digest = OTHER_DIGEST
    await act(async () => {
      document.dispatchEvent(new Event('visibilitychange'))
      await vi.advanceTimersByTimeAsync(0)
    })
    await until(() => screen.getByTestId('needs-you-foot').querySelector('.approval-pair') === null)
    expect(
      screen.getByTestId('needs-you-sheet').getAttribute('data-settled'),
      'a new shape of the same answers starts the time again'
    ).toBe('false')
    pass(ANSWERS_SETTLE_MS - 1)
    tap(answer('Allow once'))
    await flush()
    expect(world.sent, 'a press that began 1 ms short of the time sends nothing').toEqual([])
    // The refused press started the clocks again: the next press comes one whole time after it.
    pass(ANSWERS_SETTLE_MS)
    tap(answer('Allow once'))
    await flush()
    expect(world.sent, 'a press that began when the time had passed sends the pressed answer, once').toEqual(['accept'])
  })

  it('sends nothing for a press inside the time after the same answers come back under another label, and the pressed answer once after it', async () => {
    const world = host()
    await openApproval(world.port)
    await standStillOnTheCaseClock()
    // Before the cause the answers take a press on the case's clock, so a refusal after it is the cause's.
    expect(screen.getByTestId('needs-you-sheet'), 'the answers stand still on the case clock and take a press').toHaveAttribute(
      'data-settled',
      'true'
    )
    // A read gives the allowing answer another label under the same identifier: the answers keep every place.
    world.state.relabel = 'Allow this once'
    await act(async () => {
      document.dispatchEvent(new Event('visibilitychange'))
      await vi.advanceTimersByTimeAsync(0)
    })
    await until(() => inFoot().queryByRole('button', { name: 'Allow this once' }) !== null)
    expect(inFoot().queryByRole('button', { name: 'Allow once' }), 'the old label is gone').toBeNull()
    expect(
      screen.getByTestId('needs-you-sheet').getAttribute('data-settled'),
      'another label of the same answer starts the time again'
    ).toBe('false')
    pass(ANSWERS_SETTLE_MS - 1)
    tap(answer('Allow this once'))
    await flush()
    expect(world.sent, 'a press that began 1 ms short of the time sends nothing').toEqual([])
    // The refused press started the clocks again: the next press comes one whole time after it.
    pass(ANSWERS_SETTLE_MS)
    tap(answer('Allow this once'))
    await flush()
    expect(world.sent, 'a press that began when the time had passed sends the pressed answer, once').toEqual(['accept'])
  })

  it('sends nothing for a press inside the time after a lock on the request ends, the answers where they stood, and the pressed answer once after it', async () => {
    const world = host()
    await openApproval(world.port)
    takeTheClock()
    // The clock of the opening ran on the page's own time: a keyboard that comes starts it again on the case's.
    act(() => {
      document.documentElement.style.setProperty('--keyboard', '200px')
    })
    await flush()
    pass(ANSWERS_SETTLE_MS)
    expect(screen.getByTestId('needs-you-sheet'), 'the answers stand still on the case clock').toHaveAttribute('data-settled', 'true')
    // The host keeps the answer for a long while and then does not take it: the lock begins at the press and ends at the reply.
    world.state.hold = true
    world.state.refuse = true
    tap(answer('Decline'))
    await until(() => world.state.release !== null)
    expect(world.sent, 'the press that the settled answers take reaches the host').toEqual(['decline'])
    expect(inFoot().getByRole('button', { name: 'Decline' }), 'the lock holds the answers').toBeDisabled()
    pass(ANSWERS_SETTLE_MS * 2)
    world.state.hold = false
    act(() => {
      world.state.release?.()
    })
    await until(() => inFoot().queryByRole('button', { name: 'Decline' })?.hasAttribute('disabled') === false)
    pass(ANSWERS_SETTLE_MS - 1)
    tap(answer('Decline'))
    await flush()
    expect(world.sent, 'a press that began 1 ms short of the time after the lock ended sends nothing').toEqual(['decline'])
    // The refused press started the clocks again: the next press comes one whole time after it.
    world.state.refuse = false
    pass(ANSWERS_SETTLE_MS)
    tap(answer('Decline'))
    await flush()
    expect(world.sent, 'a press that began when the time had passed sends the pressed answer, once').toEqual([
      'decline',
      'decline'
    ])
  })

  it('sends nothing for a press inside the time after the sheet is opened again while it leaves, and the pressed answer once after it', async () => {
    const world = host()
    await openApproval(world.port)
    // The clock of the first opening has run out. The sheet is closed and, while it leaves, opened again.
    await userEvent.click(screen.getByRole('button', { name: 'Close item' }))
    const card = document.querySelector('[data-attention^="attention.pending_approval"]')
    if (card === null) throw new Error('the list draws no card for the approval')
    await userEvent.click(card)
    expect(screen.getByTestId('needs-you-sheet'), 'the clock does not carry over from the opening before').toHaveAttribute(
      'data-settled',
      'false'
    )
    tap(answer('Decline'))
    await act(async () => {
      await Promise.resolve()
    })
    expect(world.sent, 'a press at once after the reopen sends nothing').toEqual([])
    await stoodStill()
    tap(answer('Decline'))
    await waitFor(() => {
      expect(world.sent, 'a press after the time sends the pressed answer, once').toEqual(['decline'])
    })
  })

  it('sends nothing for Send answer inside the time after a keyboard comes, whatever the form, and the answer once after it', async () => {
    const { port, controls } = host()
    start(port)
    await userEvent.click(await screen.findByRole('button', { name: QUESTION_CARD }))
    const question = await screen.findByTestId('question')
    await userEvent.click(within(question).getByRole('radio', { name: 'main' }))
    const sheet = screen.getByTestId('needs-you-sheet')
    await stoodStill()
    takeTheClock()
    const form = sheet.getAttribute('data-fit')
    // The keyboard comes: the form does not change, so only the keyboard itself is the cause.
    act(() => {
      document.documentElement.style.setProperty('--keyboard', '200px')
    })
    await flush()
    expect(sheet.getAttribute('data-fit'), 'the keyboard does not change the form of the sheet').toBe(form)
    expect(sheet, 'the answer stands still no longer').toHaveAttribute('data-settled', 'false')
    pass(ANSWERS_SETTLE_MS - 1)
    // A click that no press led to counts as a press that begins when it comes: inside the time, nothing.
    fireEvent.click(place(inFoot().getByRole('button', { name: 'Send answer' })), { detail: 0 })
    tap(place(inFoot().getByRole('button', { name: 'Send answer' })))
    await flush()
    expect(controls.questions.sent, 'a press and an activation 1 ms short of the time send nothing').toHaveLength(0)
    // The refused press started the clocks again: the next press comes one whole time after it.
    pass(ANSWERS_SETTLE_MS)
    tap(place(inFoot().getByRole('button', { name: 'Send answer' })))
    await until(() => controls.questions.sent.length > 0)
    expect(controls.questions.sent, 'a press after the time sends the answer, once').toHaveLength(1)
    expect(controls.questions.sent[0]?.question_id).toBe(QUESTION_SELECT)
  })
})

/** What stands under a request whose answer the host cannot account for. */
const MAY_HAVE_ARRIVED =
  'Your answer may have reached the host. This request stays locked until the host confirms what happened.'
/** What stands under a request that the host did not take the answer to. */
const NOT_TAKEN = 'The host did not take your answer. You can answer again.'
/** What stands under a request whose answer is kept on the phone. */
const KEPT_HERE =
  'A copy of your answer is kept on this phone. The host has not confirmed it. Review it under Answers kept on this device.'

/** A keyboard comes and a press 1 ms short of the time is refused: its line stands, says so, and nothing is sent. */
async function refusedByAMove(control: () => HTMLElement): Promise<void> {
  takeTheClock()
  act(() => {
    document.documentElement.style.setProperty('--keyboard', '200px')
  })
  await flush()
  pass(ANSWERS_SETTLE_MS - 1)
  tap(control())
  await flush()
  expect(screen.getByTestId('needs-you-refused'), 'a press inside the time leaves its line').toHaveTextContent(
    /the sheet had just moved/
  )
  expect(screen.getByTestId('needs-you-live'), 'the status region says that line').toHaveTextContent(
    /the sheet had just moved/
  )
}

/** The sheet stays open and says what became of the answer: the lock's words stand, and the status region says them and not a line. */
function sayTheLockAlone(words: string): void {
  expect(screen.getByTestId('needs-you-locked'), 'the sheet says what became of the answer').toHaveTextContent(words)
  expect(screen.getByTestId('needs-you-live').textContent, 'the status region says the lock, not the line').toBe(words)
}

describe('the line of a refused press, after a press that commits and leaves the sheet open', () => {
  it('goes when the host cannot say what became of the answer', async () => {
    const world = host()
    await openApproval(world.port)
    await refusedByAMove(() => answer('Decline'))
    expect(world.sent, 'the refused press sent nothing').toEqual([])
    world.state.unknown = true
    pass(ANSWERS_SETTLE_MS)
    tap(answer('Decline'))
    await until(() => screen.queryByTestId('needs-you-locked')?.textContent === MAY_HAVE_ARRIVED)
    expect(world.sent, 'the press after the time sent the answer, once').toEqual(['decline'])
    expect(screen.queryByTestId('needs-you-refused'), 'no line of a refused press stands beside the answer that was sent').toBeNull()
    sayTheLockAlone(MAY_HAVE_ARRIVED)
  })

  it('goes when the host does not take the answer, and the request can be answered again', async () => {
    const world = host()
    await openApproval(world.port)
    await refusedByAMove(() => answer('Decline'))
    world.state.refuse = true
    pass(ANSWERS_SETTLE_MS)
    tap(answer('Decline'))
    await until(() => screen.queryByTestId('needs-you-locked')?.textContent === NOT_TAKEN)
    expect(world.sent, 'the press after the time sent the answer, once').toEqual(['decline'])
    expect(screen.queryByTestId('needs-you-refused'), 'no line of a refused press stands beside the answer that was sent').toBeNull()
    sayTheLockAlone(NOT_TAKEN)
    await until(() => inFoot().queryByRole('button', { name: 'Decline' })?.hasAttribute('disabled') === false)
    // The request is still waiting: the answer after the time that the end of the lock started sends it again.
    world.state.refuse = false
    pass(ANSWERS_SETTLE_MS)
    tap(answer('Decline'))
    await flush()
    expect(world.sent, 'the request can be answered again').toEqual(['decline', 'decline'])
  })

  it("goes when a question's answer is kept on the phone", async () => {
    const { port, controls } = host()
    start(port)
    await userEvent.click(await screen.findByRole('button', { name: QUESTION_CARD }))
    const question = await screen.findByTestId('question')
    await userEvent.click(within(question).getByRole('radio', { name: 'main' }))
    await stoodStill()
    const send = () => place(inFoot().getByRole('button', { name: 'Send answer' }))
    await refusedByAMove(send)
    expect(controls.questions.sent, 'the refused press sent nothing').toHaveLength(0)
    // The host cannot be reached: the answer is kept on the phone and the question stays locked.
    controls.questions.setReachable(false)
    pass(ANSWERS_SETTLE_MS)
    tap(send())
    await until(() => screen.queryByTestId('needs-you-locked')?.textContent === KEPT_HERE)
    expect(screen.queryByTestId('needs-you-refused'), 'no line of a refused press stands beside the answer that was sent').toBeNull()
    sayTheLockAlone(KEPT_HERE)
  })
})
