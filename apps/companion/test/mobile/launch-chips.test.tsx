/**
 * The row of agent controls in a session on the phone.
 *
 * It shows above the place where the person types, only while the prompt is ready, the host offers an
 * agent, no launch of the screen is in flight, the device holds the right a launch needs and the
 * screen lets the person type to the program. A press starts one agent, once.
 */

import type { ReactNode } from 'react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { act, cleanup, fireEvent, render, renderHook, screen, waitFor, within } from '@testing-library/react'
import type { ShellLaunchResult } from '@kalareach/protocol'

import recorded from '../../../../fixtures/shell-launch/answers.json'
import { AppProvider, useApp } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import type { LaunchPress, LaunchSurfaceReading } from '../../src/host/port'
import { chipsDrawing, chipsPlace } from '../../src/mobile/session/launch-chips'
import { LaunchChips, type TerminalRoom } from '../../src/mobile/session/LaunchChips'
import { paletteOf, type PaletteInput } from '../../src/mobile/session/palette-rules'
import { SETTLE_MS } from '../../src/mobile/session/settle'
import { newShortcut, useLaunchChips, type LaunchChipsInput, type LaunchLink } from '../../src/mobile/session/useLaunchChips'

/**
 * The clock that a press is dated on, in milliseconds. The row takes no press that begins within the settle time after
 * it is drawn where nothing of it stood: a case moves the clock on by `settle()` where it means to press the row, and
 * leaves it where it means to press at once.
 */
let clock = 0
const settle = (): void => {
  clock += SETTLE_MS + 1
}

beforeEach(() => {
  clock = 10_000
  vi.spyOn(performance, 'now').mockImplementation(() => clock)
})

afterEach(() => {
  cleanup()
  vi.restoreAllMocks()
})

/** A finger at the origin of a page with no layout, which stands on every control. */
const FINGER = { pointerId: 1, isPrimary: true, pointerType: 'touch', clientX: 0, clientY: 0 } as const

/** An event of `type` dated on the case's clock, as the press's begin is read from the event's own stamp. */
function dated(type: string, init: PointerEventInit = {}): Event {
  const event = type.startsWith('pointer')
    ? new PointerEvent(type, { bubbles: true, cancelable: true, ...FINGER, ...init })
    : new MouseEvent(type, { bubbles: true, cancelable: true, ...init })
  Object.defineProperty(event, 'timeStamp', { value: clock })
  return event
}

/** A finger that goes down on a control. */
function down(target: Element): void {
  fireEvent(target, dated('pointerdown'))
}

/** A finger that lifts from a control, and the click that the browser makes of the press. */
function up(target: Element): void {
  fireEvent(target, dated('pointerup'))
  fireEvent(target, dated('click', { detail: 1 }))
}

/** One press, down and up on a control, and the click that the browser makes of it. */
function tap(target: Element): void {
  down(target)
  up(target)
}

/** An activation with no pointer (an assistive tool's or a switch's), which begins and ends at the click. */
function activate(target: Element): void {
  fireEvent(target, dated('click', { detail: 0 }))
}

/** A reading the host recorded, with the agents it offers cut to `count` where one is given. */
function reading(name: keyof typeof recorded, count?: number): LaunchSurfaceReading {
  const surface = structuredClone(recorded[name]) as unknown as { offers: unknown[] }
  if (count !== undefined) surface.offers = surface.offers.slice(0, count)
  return { state: 'served', foreground: 0, contact: '00000000-0000-4000-8000-000000000001', surface } as unknown as LaunchSurfaceReading
}

const QUOTE = {
  expected_take: 1, shortcut: expect.any(Number) as number, expected_foreground: 0, expected_contact: '00000000-0000-4000-8000-000000000001'
}

const READY = (): LaunchSurfaceReading => reading('verified_held_here', 2)

/** The ready reading of a later prompt: another generation, and a buffer another revision on. */
function later(promptGeneration: string, bufferRevision: string): LaunchSurfaceReading {
  const next = READY() as unknown as {
    surface: { editor: { prompt_generation: string; buffer_revision: string } }
  }
  next.surface.editor.prompt_generation = promptGeneration
  next.surface.editor.buffer_revision = bufferRevision
  return next as unknown as LaunchSurfaceReading
}

/** The message in passing, as the application holds it. */
function Said(): ReactNode {
  const { toast } = useApp()
  return <p data-testid="said">{toast?.text ?? ''}</p>
}

const LAUNCHED: ShellLaunchResult = {
  fence_id: '00000000-0000-4000-8000-0000000000ff',
  prompt_generation: '1',
  buffer_revision: '2'
}

/** A link whose newest reading a case sets, and whose presses it settles itself. */
function scripted(): {
  readonly link: LaunchLink
  readonly now: { reading: LaunchSurfaceReading }
  readonly reads: { count: number }
  readonly pressed: LaunchPress[]
  readonly settle: () => void
  readonly refuse: (failure: unknown) => void
} {
  const now = { reading: READY() }
  const reads = { count: 0 }
  const pressed: LaunchPress[] = []
  let waiting: { readonly ok: () => void; readonly no: (failure: unknown) => void } | null = null
  return {
    link: {
      read: () => {
        reads.count += 1
        return Promise.resolve(now.reading)
      },
      press: (press: LaunchPress) => {
        pressed.push(press)
        return new Promise<ShellLaunchResult>((resolve, reject) => {
          waiting = {
            ok: () => {
              resolve(LAUNCHED)
            },
            no: reject
          }
        })
      }
    },
    now,
    reads,
    pressed,
    settle: () => {
      waiting?.ok()
    },
    refuse: (failure: unknown) => {
      waiting?.no(failure)
    }
  }
}

const HELD: LaunchChipsInput = {
  claim: newShortcut,
  launch: null,
  inputs: undefined,
  stamp: 0,
  controlState: 'controlling',
  controlNumber: 1,
  holdsRight: true,
  typing: true,
  terminal: true,
  connected: true,
  notFound: [],
  waiting: false
}

/** What a drawing of the row may change: its input, whether a keyboard stands over the page, and whether the session is low on room. */
type Drawn = Partial<LaunchChipsInput> & {
  readonly keyboardUp?: boolean
  readonly lowRoom?: boolean
  readonly terminalRoom?: () => TerminalRoom | null
}

/** The row with its state: the screen owns the state, and the row is given it. */
function RowOf({
  target,
  keyboardUp,
  lowRoom,
  terminalRoom,
  ...input
}: LaunchChipsInput & {
  readonly target: number
  readonly keyboardUp: boolean
  readonly lowRoom: boolean
  readonly terminalRoom: () => TerminalRoom | null
}): ReactNode {
  const chips = useLaunchChips(input)
  return (
    <LaunchChips
      chips={chips}
      controlNumber={input.controlNumber}
      typing={input.typing}
      target={target}
      keyboardUp={keyboardUp}
      lowRoom={lowRoom}
      terminalRoom={terminalRoom}
    />
  )
}

/** Draws the row with the host stand-in's port around it. */
function draw(link: LaunchLink, given: Drawn = {}): { redraw: (next?: Drawn) => void } {
  const host = fakeHost()
  const tree = (next: Drawn) => (
    <AppProvider port={host.port}>
      {/* The session screen: the row stands in it, and so does the terminal's own keyboard. */}
      <div className="m-session">
        {/* The session's pane, which the row's fit observes: its height changes where a notice comes above the body. */}
        <div className="m-pane ms-view" data-testid="pane" />
        <textarea data-program-keyboard="" aria-label="Type to the program" />
        <RowOf
          {...HELD}
          launch={link}
          target={44}
          keyboardUp={false}
          lowRoom={false}
          terminalRoom={() => null}
          {...given}
          {...next}
        />
      </div>
      <Said />
    </AppProvider>
  )
  const view = render(tree({}))
  return {
    redraw: (next = {}) => {
      view.rerender(tree(next))
    }
  }
}

const row = () => screen.queryByRole('group', { name: 'Terminal shortcuts' })

/** Waits for a start control, lets the settle time pass, and clicks it as an assistive tool does (no pointer). */
async function pressStart(name: string): Promise<void> {
  const control = await screen.findByRole('button', { name })
  settle()
  activate(control)
}

/** Waits until the surface has been read once and the answer has been taken. */
async function surfaceRead(host: { readonly reads: { readonly count: number } }): Promise<void> {
  await waitFor(() => {
    expect(host.reads.count).toBeGreaterThan(0)
  })
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 0))
  })
}

describe('the row of agent controls', () => {
  it('shows one control for each offered agent, in the host’s order, named Try and the label', async () => {
    const host = scripted()
    draw(host.link)
    const group = await screen.findByRole('group', { name: 'Terminal shortcuts' })
    const names = within(group)
      .getAllByRole('button')
      .map((button) => button.textContent)
    expect(names).toEqual(['Try Claude Code', 'Try Codex CLI'])
  })

  it('is not drawn where the prompt is not ready', async () => {
    const host = scripted()
    host.now.reading = reading('not_at_prompt', 2)
    draw(host.link)
    await surfaceRead(host)
    expect(row()).toBeNull()
  })

  it('is not drawn where the host offers no agent', async () => {
    const host = scripted()
    host.now.reading = reading('verified_held_here', 0)
    draw(host.link)
    await surfaceRead(host)
    expect(row()).toBeNull()
  })

  it('draws no control for an agent whose program the host did not find, and the others as they were', async () => {
    const host = scripted()
    draw(host.link, { notFound: ['kalareach/codex'] })
    const group = await screen.findByRole('group', { name: 'Terminal shortcuts' })
    expect(within(group).getAllByRole('button').map((button) => button.textContent)).toEqual(['Try Claude Code'])
  })

  it('gives each render the same drawing while the reading and what the look found stay the same', async () => {
    const host = scripted()
    const { port } = fakeHost()
    // Where the look hides an agent the offers left are a new list at each call: the row must not be given a new one.
    const input: LaunchChipsInput = { ...HELD, launch: host.link, notFound: ['kalareach/codex'] }
    const view = renderHook(useLaunchChips, {
      initialProps: input,
      wrapper: ({ children }: { readonly children: ReactNode }) => <AppProvider port={port}>{children}</AppProvider>
    })
    await waitFor(() => {
      expect(view.result.current.drawing.kind).toBe('row')
    })
    const drawn = view.result.current.drawing
    view.rerender({ ...input })
    expect(view.result.current.drawing).toBe(drawn)
  })

  it('draws no control while the visit’s look has not answered, and the others where it has', async () => {
    const host = scripted()
    const page = draw(host.link, { waiting: true })
    await surfaceRead(host)
    expect(row()).toBeNull()
    page.redraw({ waiting: false, notFound: ['kalareach/codex'] })
    const group = await screen.findByRole('group', { name: 'Terminal shortcuts' })
    expect(within(group).getAllByRole('button').map((button) => button.textContent)).toEqual(['Try Claude Code'])
  })

  it('is not drawn where the program of every offered agent was not found', async () => {
    const host = scripted()
    draw(host.link, { notFound: ['kalareach/claude-code', 'kalareach/codex'] })
    await surfaceRead(host)
    expect(row()).toBeNull()
  })

  it('stands in its place before control without the controls of the agents whose program was not found', async () => {
    const host = scripted()
    host.now.reading = reading('free_no_fence', 2)
    draw(host.link, { typing: false, controlState: 'viewing', notFound: ['kalareach/claude-code'] })
    const group = await screen.findByRole('group', { name: 'Terminal shortcuts' })
    expect(within(group).getAllByRole('button').map((button) => button.textContent)).toEqual(['Try Codex CLI'])
  })

  it('is not drawn where this device lacks the right a launch needs', async () => {
    const host = scripted()
    draw(host.link, { holdsRight: false })
    await surfaceRead(host)
    expect(row()).toBeNull()
  })

  it('is not drawn where the terminal view does not stand', async () => {
    const host = scripted()
    draw(host.link, { typing: false, terminal: false })
    await surfaceRead(host)
    expect(row()).toBeNull()
  })

  it('stands dimmed in its place before control, and a press on one of its controls sends nothing', async () => {
    const host = scripted()
    host.now.reading = reading('free_no_fence', 2)
    draw(host.link, { typing: false, controlState: 'viewing' })
    const group = await screen.findByRole('group', { name: 'Terminal shortcuts' })
    const controls = within(group).getAllByRole('button')
    expect(controls.map((button) => button.textContent)).toEqual(['Try Claude Code', 'Try Codex CLI'])
    for (const control of controls) {
      expect(control).toBeDisabled()
      // Each says what it waits for, in the words of the switch that gives the control.
      expect(control).toHaveAccessibleDescription('Take control')
      fireEvent.keyDown(control, { key: 'Enter' })
      fireEvent.keyUp(control, { key: 'Enter' })
      fireEvent.click(control)
    }
    expect(host.pressed).toEqual([])
  })

  it('refreshes on grant without forcing a second read when the take starts', async () => {
    const host = scripted()
    const view = draw(host.link, { typing: false, controlState: 'watching' })
    await surfaceRead(host)
    const before = host.reads.count
    view.redraw({ typing: false, controlState: 'taking' })
    await act(async () => undefined)
    expect(host.reads.count).toBe(before)
    view.redraw({ controlState: 'controlling' })
    await waitFor(() => { expect(host.reads.count).toBeGreaterThan(before) })
  })

  it('goes live where it stands when control is taken: the same row and controls, none added or moved', async () => {
    const host = scripted()
    host.now.reading = reading('free_no_fence', 2)
    const view = draw(host.link, { typing: false, controlState: 'viewing' })
    const group = await screen.findByRole('group', { name: 'Terminal shortcuts' })
    const frame = group.parentElement
    const before = within(group).getAllByRole('button')
    expect(frame?.hasAttribute('data-needs-control')).toBe(true)
    // The place has stood longer than the settle time when control is taken.
    settle()
    // The host says, at the take, that this link holds the input at a prompt that is ready.
    host.now.reading = READY()
    view.redraw({ typing: true, controlState: 'controlling' })
    await waitFor(() => {
      expect(before[0]).toBeEnabled()
    })
    expect(screen.getByRole('group', { name: 'Terminal shortcuts' })).toBe(group)
    expect(group.parentElement).toBe(frame)
    expect(frame?.hasAttribute('data-needs-control')).toBe(false)
    const after = within(group).getAllByRole('button')
    expect(after).toHaveLength(before.length)
    // The same elements: the take remounts none of them, so none moves.
    after.forEach((control, at) => {
      expect(control).toBe(before[at])
    })
    for (const control of before) {
      expect(control).toBeEnabled()
      expect(control.hasAttribute('aria-describedby')).toBe(false)
    }
    // A press that begins at once after the take: the control is the one that the person aimed at, and the place
    // stood longer than the settle time before the take.
    tap(before[1])
    expect(host.pressed).toHaveLength(1)
  })

  it('keeps its place through the take while the first reading after it is still the one before control', async () => {
    const host = scripted()
    host.now.reading = reading('free_no_fence', 2)
    const view = draw(host.link, { typing: false, controlState: 'viewing' })
    const group = await screen.findByRole('group', { name: 'Terminal shortcuts' })
    // Control is taken here, and the reading has not changed yet: the place stands, and does not go and come back.
    view.redraw({ typing: true, controlState: 'controlling' })
    expect(screen.getByRole('group', { name: 'Terminal shortcuts' })).toBe(group)
    for (const control of within(group).getAllByRole('button')) expect(control).toBeDisabled()
  })

  it('has no place where control cannot come: no right, no terminal view, or the input withheld', async () => {
    const host = scripted()
    host.now.reading = reading('free_no_fence', 2)
    const view = draw(host.link, { typing: false, holdsRight: false })
    await surfaceRead(host)
    expect(row()).toBeNull()
    view.redraw({ holdsRight: true, terminal: false })
    expect(row()).toBeNull()
    const withheld = reading('verified_held_elsewhere', 2) as unknown as { surface: { input: string } }
    withheld.surface.input = 'withheld'
    host.now.reading = withheld as unknown as LaunchSurfaceReading
    view.redraw({ holdsRight: true, terminal: true, stamp: 1 })
    await waitFor(() => {
      expect(row()).toBeNull()
    })
  })

  it('keeps its place, dimmed, through a takeover: the computer holds the input, this phone takes it, the row goes live where it stands', async () => {
    const host = scripted()
    host.now.reading = reading('verified_held_elsewhere', 2)
    const view = draw(host.link, { typing: false, controlState: 'viewing' })
    const group = await screen.findByRole('group', { name: 'Terminal shortcuts' })
    const controls = within(group).getAllByRole('button')
    for (const control of controls) expect(control).toBeDisabled()
    host.now.reading = READY()
    view.redraw({ typing: true, controlState: 'controlling' })
    await waitFor(() => {
      expect(controls[0]).toBeEnabled()
    })
    expect(screen.getByRole('group', { name: 'Terminal shortcuts' })).toBe(group)
  })

  it('keeps its place, dimmed, while the fence is exchanged after a take, and says no words of control then', async () => {
    const host = scripted()
    host.now.reading = reading('free_no_fence', 2)
    const view = draw(host.link, { typing: false, controlState: 'viewing' })
    const group = await screen.findByRole('group', { name: 'Terminal shortcuts' })
    const controls = within(group).getAllByRole('button')
    // The take is made, and the reader has proved no fence for this phone yet.
    const unproved = reading('free_no_fence', 2) as unknown as { surface: { input: string } }
    unproved.surface.input = 'held_here'
    host.now.reading = unproved as unknown as LaunchSurfaceReading
    view.redraw({ typing: true, controlState: 'controlling' })
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0))
    })
    expect(screen.getByRole('group', { name: 'Terminal shortcuts' })).toBe(group)
    for (const control of controls) {
      expect(control).toBeDisabled()
      // Control is held here, so the words of the switch that gives it would be false.
      expect(control.hasAttribute('aria-describedby')).toBe(false)
    }
    host.now.reading = READY()
    view.redraw({ typing: true, controlState: 'controlling', stamp: 1 })
    await waitFor(() => {
      expect(controls[0]).toBeEnabled()
    })
    expect(screen.getByRole('group', { name: 'Terminal shortcuts' })).toBe(group)
  })

  it('goes while a launch of the screen is in flight', async () => {
    const host = scripted()
    draw(host.link)
    await pressStart('Try Claude Code')
    await waitFor(() => {
      expect(row()).toBeNull()
    })
    expect(host.pressed).toHaveLength(1)
  })

  it('makes one launch with the pressed offer and the prompt of the newest reading', async () => {
    const host = scripted()
    draw(host.link)
    const codex = await screen.findByRole('button', { name: 'Try Codex CLI' })
    const claude = screen.getByRole('button', { name: 'Try Claude Code' })
    settle()
    // Two presses, on two controls, that reach the screen before a drawing has taken the row away: the launch that
    // is in flight takes the first, and the second does nothing. Both are in one act, so that no drawing comes between
    // them and the second control is still in the page for the second press.
    act(() => {
      activate(codex)
      activate(claude)
    })
    expect(host.pressed).toEqual([
      {
        command: { arguments: ['codex'] },
        ...QUOTE,
        expected_prompt_generation: '1',
        expected_buffer_revision: '1'
      }
    ])
  })

  it('quotes the prompt of the newest reading at the press, and not the first it read', async () => {
    const host = scripted()
    const view = draw(host.link)
    await screen.findByRole('group', { name: 'Terminal shortcuts' })
    const before = host.reads.count
    // The prompt has moved on since: a second generation, and the buffer another revision on.
    host.now.reading = later('2', '7')
    view.redraw({ stamp: 1 })
    await waitFor(() => {
      expect(host.reads.count).toBeGreaterThan(before)
    })
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0))
    })
    settle()
    activate(screen.getByRole('button', { name: 'Try Codex CLI' }))
    expect(host.pressed).toEqual([
      {
        command: { arguments: ['codex'] },
        ...QUOTE,
        expected_prompt_generation: '2',
        expected_buffer_revision: '7'
      }
    ])
  })

  it('goes after the launch and comes back when the prompt is ready again', async () => {
    const host = scripted()
    const view = draw(host.link)
    await pressStart('Try Claude Code')
    // The launch put an agent on the prompt: the next reading says it is not ready.
    host.now.reading = reading('not_at_prompt', 2)
    await act(async () => {
      host.settle()
      await Promise.resolve()
    })
    await act(async () => {
      await Promise.resolve()
    })
    expect(row()).toBeNull()
    // The agent ended: the prompt is ready, and a woken read says so.
    host.now.reading = READY()
    view.redraw({ stamp: 1 })
    expect(await screen.findByRole('group', { name: 'Terminal shortcuts' })).toBeTruthy()
  })

  it('says the host’s reason in a message in passing when it refuses a launch, with the row away', async () => {
    const host = scripted()
    draw(host.link)
    await pressStart('Try Claude Code')
    // The launch took the row, and the line the reason would stand under, with it.
    await waitFor(() => {
      expect(row()).toBeNull()
    })
    expect(screen.getByTestId('said').textContent).toBe('')
    await act(async () => {
      host.refuse({ code: 'DRAFT_CONFLICT', message: 'The prompt moved.' })
      await Promise.resolve()
    })
    await waitFor(() => {
      expect(screen.getByTestId('said').textContent).toBe(
        'The prompt changed before the launch was installed. Nothing was typed.'
      )
    })
  })

  it('says why the read of the agents failed, once, where no row stands to say it', async () => {
    const host = scripted()
    const failing: LaunchLink = {
      ...host.link,
      read: () =>
        Promise.reject({ code: 'UPSTREAM_UNAVAILABLE', message: 'The host did not answer.' })
    }
    draw(failing)
    await waitFor(() => {
      expect(screen.getByTestId('said').textContent).toBe('The host did not answer.')
    })
    expect(row()).toBeNull()
  })

  it('says nothing of a failed read where the person could not have started an agent anyway', async () => {
    const host = scripted()
    const failing: LaunchLink = {
      ...host.link,
      read: () => {
        host.reads.count += 1
        return Promise.reject({ code: 'UPSTREAM_UNAVAILABLE', message: 'The host did not answer.' })
      }
    }
    draw(failing, { holdsRight: false })
    await surfaceRead(host)
    expect(screen.getByTestId('said').textContent).toBe('')
  })

  it('gives the focus to the terminal’s keyboard when the pressed control goes with the row', async () => {
    const host = scripted()
    draw(host.link)
    const chip = await screen.findByRole('button', { name: 'Try Claude Code' })
    chip.focus()
    expect(document.activeElement).toBe(chip)
    settle()
    activate(chip)
    await waitFor(() => {
      expect(row()).toBeNull()
    })
    await waitFor(() => {
      expect(document.activeElement).toBe(screen.getByLabelText('Type to the program'))
    })
  })

  it('leaves the focus alone where the pressed control did not hold it', async () => {
    const host = scripted()
    draw(host.link)
    const chip = await screen.findByRole('button', { name: 'Try Claude Code' })
    expect(document.activeElement).toBe(document.body)
    settle()
    activate(chip)
    await waitFor(() => {
      expect(row()).toBeNull()
    })
    expect(document.activeElement).toBe(document.body)
  })

  it('is not drawn while a keyboard stands over the page, and is back when the keyboard goes', async () => {
    const host = scripted()
    const view = draw(host.link)
    await screen.findByRole('group', { name: 'Terminal shortcuts' })
    view.redraw({ keyboardUp: true })
    await waitFor(() => {
      expect(row()).toBeNull()
    })
    view.redraw({ keyboardUp: false })
    await screen.findByRole('group', { name: 'Terminal shortcuts' })
  })

  it('is not drawn where a keyboard stands when the row is first weighed', async () => {
    const host = scripted()
    draw(host.link, { keyboardUp: true })
    await surfaceRead(host)
    expect(row()).toBeNull()
  })

  it('is not drawn in the session’s low-room state, and is back when the room is', async () => {
    const host = scripted()
    const view = draw(host.link)
    await screen.findByRole('group', { name: 'Terminal shortcuts' })
    view.redraw({ lowRoom: true })
    await waitFor(() => {
      expect(row()).toBeNull()
    })
    view.redraw({ lowRoom: false })
    await screen.findByRole('group', { name: 'Terminal shortcuts' })
  })

  it('is not drawn where the session is in its low-room state when the row is first weighed', async () => {
    const host = scripted()
    draw(host.link, { lowRoom: true })
    await surfaceRead(host)
    expect(row()).toBeNull()
  })

  it('weighs its fit again where the pane changes size and the session’s and the row’s sizes do not', async () => {
    // The notices above the body change the pane's height with no change of the session's box or of the row's: only a
    // watch on the pane tells the row. The observer here records what it watches, and the case tells it.
    const watchers: { readonly targets: Set<Element>; readonly callback: () => void }[] = []
    vi.stubGlobal(
      'ResizeObserver',
      class {
        readonly targets = new Set<Element>()
        constructor(readonly callback: () => void) {
          watchers.push(this)
        }
        observe(target: Element): void {
          this.targets.add(target)
        }
        unobserve(target: Element): void {
          this.targets.delete(target)
        }
        disconnect(): void {
          this.targets.clear()
        }
      }
    )
    // A phone's window made short, where the row's fit weighs the terminal's room.
    vi.stubGlobal('matchMedia', () => ({
      matches: true,
      addEventListener: () => undefined,
      removeEventListener: () => undefined
    }))
    try {
      const host = scripted()
      const room = vi.fn((): TerminalRoom | null => null)
      draw(host.link, { terminalRoom: room })
      await screen.findByRole('button', { name: 'Try Claude Code' })
      const before = room.mock.calls.length
      expect(before, 'the fit was weighed when the row was drawn').toBeGreaterThan(0)
      // The pane's height changes; the sizes of the session and of the row are the same, so nothing that watches them
      // is told. What watches the pane is.
      const pane = screen.getByTestId('pane')
      act(() => {
        for (const watcher of watchers) {
          if (watcher.targets.has(pane)) watcher.callback()
        }
      })
      expect(room.mock.calls.length, 'the fit was weighed again').toBeGreaterThan(before)
    } finally {
      vi.unstubAllGlobals()
    }
  })

  it('has no place in the low-room state or with a keyboard up, before control and after it alike', async () => {
    const host = scripted()
    host.now.reading = reading('free_no_fence', 2)
    const view = draw(host.link, { typing: false, controlState: 'viewing', lowRoom: true })
    await surfaceRead(host)
    expect(row()).toBeNull()
    view.redraw({ lowRoom: false, keyboardUp: true })
    await waitFor(() => {
      expect(row()).toBeNull()
    })
    host.now.reading = READY()
    view.redraw({ typing: true, controlState: 'controlling', lowRoom: true, keyboardUp: false })
    await surfaceRead(host)
    expect(row()).toBeNull()
    // With the room back the row stands, live where control is held.
    view.redraw({ typing: true, controlState: 'controlling', lowRoom: false, keyboardUp: false })
    expect(await screen.findByRole('button', { name: 'Try Claude Code' })).toBeEnabled()
  })

  it('gives the focus to the terminal’s keyboard when a keyboard comes up while a control of the row has it', async () => {
    const host = scripted()
    const view = draw(host.link)
    const chip = await screen.findByRole('button', { name: 'Try Claude Code' })
    chip.focus()
    expect(document.activeElement).toBe(chip)
    view.redraw({ keyboardUp: true })
    await waitFor(() => {
      expect(row()).toBeNull()
    })
    await waitFor(() => {
      expect(document.activeElement).toBe(screen.getByLabelText('Type to the program'))
    })
  })
})

/** The ready reading with the first agent's command another one under the same plugin. */
function changedCommand(): LaunchSurfaceReading {
  const next = READY() as unknown as { surface: { offers: { command: { arguments: string[] } }[] } }
  next.surface.offers[0].command.arguments = ['claude', '--resume']
  return next as unknown as LaunchSurfaceReading
}

/** Wakes a new read of the surface, and waits until its answer has been taken. */
async function reread(host: { readonly reads: { readonly count: number } }, view: { redraw: (next?: Drawn) => void }, stamp: number): Promise<void> {
  const before = host.reads.count
  view.redraw({ stamp })
  await waitFor(() => {
    expect(host.reads.count).toBeGreaterThan(before)
  })
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 0))
  })
}

describe('a press on a control of the row', () => {
  const SHOWN = [
    { ...QUOTE, command: { arguments: ['claude'] }, expected_prompt_generation: '1', expected_buffer_revision: '1' }
  ]

  it('starts nothing where it begins within the settle time after the row is drawn, and says nothing', async () => {
    const host = scripted()
    draw(host.link)
    const control = await screen.findByRole('button', { name: 'Try Claude Code' })
    // A tap meant for what stood there a moment ago: the row has just come.
    tap(control)
    expect(host.pressed).toEqual([])
    expect(screen.getByTestId('said').textContent).toBe('')
  })

  it('starts one agent where the press begins after the settle time, with the command that was shown', async () => {
    const host = scripted()
    draw(host.link)
    const control = await screen.findByRole('button', { name: 'Try Claude Code' })
    settle()
    tap(control)
    expect(host.pressed).toEqual(SHOWN)
  })

  it('takes no press within the settle time after the row comes back, where a keyboard had taken it away', async () => {
    const host = scripted()
    const view = draw(host.link)
    await screen.findByRole('group', { name: 'Terminal shortcuts' })
    settle()
    view.redraw({ keyboardUp: true })
    await waitFor(() => {
      expect(row()).toBeNull()
    })
    view.redraw({ keyboardUp: false })
    const back = await screen.findByRole('button', { name: 'Try Claude Code' })
    tap(back)
    expect(host.pressed).toEqual([])
    settle()
    tap(back)
    expect(host.pressed).toEqual(SHOWN)
  })

  it('takes no press within the settle time after the agents drawn change, though the control it aims at stays', async () => {
    const host = scripted()
    const view = draw(host.link)
    await screen.findByRole('button', { name: 'Try Claude Code' })
    settle()
    // The look answers and takes Codex out: the control that stays is not where the finger aimed.
    view.redraw({ notFound: ['kalareach/codex'] })
    await waitFor(() => {
      expect(screen.queryByRole('button', { name: 'Try Codex CLI' })).toBeNull()
    })
    const stayed = screen.getByRole('button', { name: 'Try Claude Code' })
    tap(stayed)
    expect(host.pressed).toEqual([])
    settle()
    tap(stayed)
    expect(host.pressed).toEqual(SHOWN)
  })

  it('sets no settle time where a dimmed control turns live in its place: a start follows a take at once', async () => {
    const host = scripted()
    host.now.reading = reading('free_no_fence', 2)
    const view = draw(host.link, { typing: false, controlState: 'viewing' })
    const control = await screen.findByRole('button', { name: 'Try Claude Code' })
    expect(control).toBeDisabled()
    // The place has stood longer than the settle time when control is taken.
    settle()
    host.now.reading = READY()
    view.redraw({ typing: true, controlState: 'controlling' })
    await waitFor(() => {
      expect(control).toBeEnabled()
    })
    // The control went live in its place and set no deadline: the person aimed at it, and the place is old.
    tap(control)
    expect(host.pressed).toEqual(SHOWN)
  })

  it('takes no press within the settle time after the place comes, though its control turns live with no take', async () => {
    const host = scripted()
    // This phone holds the input and the reader has not proved the fence: the place comes dimmed, and its next reading is live.
    const unproved = reading('free_no_fence', 2) as unknown as { surface: { input: string } }
    unproved.surface.input = 'held_here'
    host.now.reading = unproved as unknown as LaunchSurfaceReading
    const view = draw(host.link)
    const control = await screen.findByRole('button', { name: 'Try Claude Code' })
    expect(control).toBeDisabled()
    host.now.reading = READY()
    await reread(host, view, 1)
    expect(control).toBeEnabled()
    // A tap meant for the terminal's last lines, a moment after the place came: nothing starts, and nothing is said.
    tap(control)
    expect(host.pressed).toEqual([])
    expect(screen.getByTestId('said').textContent).toBe('')
    // The deadline passes, and the same control starts one agent.
    settle()
    tap(control)
    expect(host.pressed).toEqual(SHOWN)
  })

  it('starts nothing where the control was live, dimmed and live again within one press', async () => {
    const host = scripted()
    const view = draw(host.link)
    const control = await screen.findByRole('button', { name: 'Try Claude Code' })
    settle()
    down(control)
    // The control is dimmed for a moment under the finger (control given back), and live again (taken).
    view.redraw({ typing: false })
    expect(control).toBeDisabled()
    view.redraw({ typing: true })
    expect(control).toBeEnabled()
    up(control)
    expect(host.pressed).toEqual([])
  })

  it('starts nothing where the control changed hands within one press', async () => {
    const host = scripted()
    const view = draw(host.link)
    const control = await screen.findByRole('button', { name: 'Try Claude Code' })
    settle()
    down(control)
    view.redraw({ controlState: 'viewing', controlNumber: 2 })
    view.redraw({ controlState: 'controlling', controlNumber: 3 })
    up(control)
    expect(host.pressed).toEqual([])
  })

  it('starts nothing where the control was asked for again within one press and ends in the same word', async () => {
    const host = scripted()
    const view = draw(host.link)
    const control = await screen.findByRole('button', { name: 'Try Claude Code' })
    settle()
    down(control)
    // Two requests (given back, taken again) that one render combines: the word is 'controlling' before and after,
    // and the control's number is another. A count of the words' changes sees none.
    view.redraw({ controlState: 'controlling', controlNumber: 3 })
    expect(control).toBeEnabled()
    up(control)
    expect(host.pressed).toEqual([])
  })

  it('starts nothing where the same agent has another command at the release than at the begin', async () => {
    const host = scripted()
    const view = draw(host.link)
    const control = await screen.findByRole('button', { name: 'Try Claude Code' })
    settle()
    down(control)
    host.now.reading = changedCommand()
    await reread(host, view, 1)
    up(control)
    expect(host.pressed).toEqual([])
  })

  // The prompt moves on in one of its two values at a time: each alone is another prompt.
  it('starts nothing where the prompt’s generation moved on within one press', async () => {
    const host = scripted()
    const view = draw(host.link)
    const control = await screen.findByRole('button', { name: 'Try Claude Code' })
    settle()
    down(control)
    host.now.reading = later('2', '1')
    await reread(host, view, 1)
    up(control)
    expect(host.pressed).toEqual([])
  })

  it('starts nothing where the prompt’s buffer revision moved on within one press', async () => {
    const host = scripted()
    const view = draw(host.link)
    const control = await screen.findByRole('button', { name: 'Try Claude Code' })
    settle()
    down(control)
    host.now.reading = later('1', '7')
    await reread(host, view, 1)
    up(control)
    expect(host.pressed).toEqual([])
  })

  it('starts nothing where the press began before the deadline and its handler runs after it', async () => {
    const host = scripted()
    draw(host.link)
    const control = await screen.findByRole('button', { name: 'Try Claude Code' })
    // The finger went down a moment after the row came: the event is stamped then, and the page was busy.
    const began = dated('pointerdown')
    // The deadline passes before the handler runs: a press is dated where it began, not where it is handled.
    settle()
    fireEvent(control, began)
    up(control)
    expect(host.pressed).toEqual([])
  })
})

describe('when the row is drawn', () => {
  const ready = (over: Partial<Parameters<typeof chipsDrawing>[0]> = {}) =>
    chipsDrawing({
      reading: READY(),
      holdsRight: true,
      typing: true,
      inFlight: false,
      notFound: [],
      ...over
    })

  it('says the agents to start and the prompt a press quotes', () => {
    const drawn = ready()
    expect(drawn.kind).toBe('row')
    if (drawn.kind !== 'row') return
    expect(drawn.offers.map((offer) => offer.label)).toEqual(['Claude Code', 'Codex CLI'])
    expect([drawn.promptGeneration, drawn.bufferRevision]).toEqual(['1', '1'])
  })

  it('leaves out the agents whose program the host did not find, and is absent where none is left', () => {
    const drawn = ready({ notFound: ['kalareach/codex'] })
    expect(drawn.kind).toBe('row')
    if (drawn.kind !== 'row') return
    expect(drawn.offers.map((offer) => offer.label)).toEqual(['Claude Code'])
    expect(ready({ notFound: ['kalareach/claude-code', 'kalareach/codex'] })).toEqual({ kind: 'absent', because: 'offers' })
    expect(ready({ notFound: ['kalareach/other'] }).kind).toBe('row')
  })

  it('draws the offers that the palette draws for the same look', () => {
    const input: PaletteInput = {
      settled: true,
      over: false,
      liveScreen: true,
      bound: false,
      served: 'absent',
      reading: READY(),
      unread: null,
      holdsRight: true,
      connected: true,
      unreadHost: null,
      terminalCommands: null,
      agentName: null,
      notFound: ['kalareach/claude-code']
    }
    const palette = paletteOf(input)
    const drawn = ready({ notFound: input.notFound })
    expect(palette.kind).toBe('starts')
    expect(drawn.kind).toBe('row')
    if (palette.kind !== 'starts' || drawn.kind !== 'row') return
    expect(drawn.offers.map((offer) => offer.plugin_id)).toEqual(['kalareach/codex'])
    expect(drawn.offers).toEqual(palette.offers)
  })

  it('names the first condition that is false', () => {
    expect(ready({ holdsRight: false })).toEqual({ kind: 'absent', because: 'right' })
    expect(ready({ typing: false })).toEqual({ kind: 'absent', because: 'typing' })
    expect(ready({ inFlight: true })).toEqual({ kind: 'absent', because: 'flight' })
    expect(ready({ reading: reading('not_at_prompt', 2) })).toEqual({
      kind: 'absent',
      because: 'prompt'
    })
    expect(ready({ reading: null })).toEqual({ kind: 'absent', because: 'prompt' })
    expect(ready({ reading: reading('verified_held_elsewhere', 2) })).toEqual({
      kind: 'absent',
      because: 'prompt'
    })
    expect(ready({ reading: reading('verified_held_here', 0) })).toEqual({
      kind: 'absent',
      because: 'offers'
    })
  })
})

describe('where the row keeps its place', () => {
  const kept = (over: Partial<Parameters<typeof chipsPlace>[0]> = {}) =>
    chipsPlace({
      reading: reading('free_no_fence', 2),
      holdsRight: true,
      inFlight: false,
      terminal: true,
      notFound: [],
      ...over
    })

  /** A recorded reading with its input changed: who holds the input is what a take, a takeover and a give-back change. */
  function withInput(name: keyof typeof recorded, input: string): LaunchSurfaceReading {
    const changed = reading(name, 2) as unknown as { surface: { input: string } }
    changed.surface.input = input
    return changed as unknown as LaunchSurfaceReading
  }

  it('keeps the agents of the row before control, where nobody holds the input and no fence stands', () => {
    expect(kept()?.map((offer) => offer.label)).toEqual(['Claude Code', 'Codex CLI'])
  })

  it('keeps the agents whose program the host found, and nothing where none is left', () => {
    expect(kept({ notFound: ['kalareach/claude-code'] })?.map((offer) => offer.label)).toEqual(['Codex CLI'])
    expect(kept({ notFound: ['kalareach/claude-code', 'kalareach/codex'] })).toBeNull()
  })

  it('keeps them where the prompt is verified and nobody holds the input, and where this device holds it', () => {
    expect(kept({ reading: withInput('verified_held_elsewhere', 'free') })?.map((offer) => offer.label)).toEqual([
      'Claude Code',
      'Codex CLI'
    ])
    expect(kept({ reading: READY() })?.map((offer) => offer.label)).toEqual(['Claude Code', 'Codex CLI'])
  })

  it('keeps them where the computer or another device holds the input and this phone may take it (a takeover)', () => {
    expect(kept({ reading: reading('verified_held_elsewhere', 2) })?.map((offer) => offer.label)).toEqual([
      'Claude Code',
      'Codex CLI'
    ])
  })

  it('keeps them where this phone holds the input and the reader has not proved the fence yet', () => {
    // The take is made and the row is on its way: the recorded answer for no fence, with the input held here.
    expect(kept({ reading: withInput('free_no_fence', 'held_here') })?.map((offer) => offer.label)).toEqual([
      'Claude Code',
      'Codex CLI'
    ])
  })

  /** A recorded reading for an editor that is not verified, with the input and the reason changed. */
  function unverified(input: string, reason: string): LaunchSurfaceReading {
    const changed = reading('free_no_fence', 2) as unknown as { surface: { input: string; editor: { reason: string } } }
    changed.surface.input = input
    changed.surface.editor.reason = reason
    return changed as unknown as LaunchSurfaceReading
  }

  // The computer's window or another device holds the input and its prompt is not verified: this phone may take the input,
  // and the take brings the fence, so the place stays for the reasons that a take cures.
  for (const reason of ['no_fence', 'reader_pending', 'changed_since_fence']) {
    it(`keeps them where the computer holds the input and the prompt is not verified: ${reason}`, () => {
      expect(kept({ reading: unverified('held_elsewhere', reason) })?.map((offer) => offer.label)).toEqual([
        'Claude Code',
        'Codex CLI'
      ])
    })
  }

  it('keeps nothing where the computer holds the input and text stands on the prompt, whose take brings no row', () => {
    expect(kept({ reading: unverified('held_elsewhere', 'buffer_not_empty') })).toBeNull()
    // Nor where it is this phone that holds the input.
    expect(kept({ reading: unverified('held_here', 'buffer_not_empty') })).toBeNull()
  })

  it('keeps nothing where the computer holds the input and the prompt is not verified for another reason, or the input is withheld', () => {
    expect(kept({ reading: unverified('held_elsewhere', 'not_at_prompt') })).toBeNull()
    expect(kept({ reading: unverified('held_elsewhere', 'launch_in_progress') })).toBeNull()
    expect(kept({ reading: unverified('withheld', 'no_fence') })).toBeNull()
  })

  it('keeps nothing where control cannot come to this phone, or the prompt is not one a row is drawn at', () => {
    expect(kept({ holdsRight: false })).toBeNull()
    expect(kept({ terminal: false })).toBeNull()
    expect(kept({ inFlight: true })).toBeNull()
    expect(kept({ reading: null })).toBeNull()
    expect(kept({ reading: { state: 'not_served' } })).toBeNull()
    expect(kept({ reading: withInput('verified_held_elsewhere', 'withheld') })).toBeNull()
    expect(kept({ reading: reading('changed_since_fence', 2) })).toBeNull()
    expect(kept({ reading: reading('not_at_prompt', 2) })).toBeNull()
    expect(kept({ reading: reading('stock_shell', 2) })).toBeNull()
    expect(kept({ reading: reading('free_no_fence', 0) })).toBeNull()
  })

  it('keeps what the row draws once control is held: the same agents in the same order', () => {
    const drawn = chipsDrawing({ reading: READY(), holdsRight: true, typing: true, inFlight: false, notFound: [] })
    expect(drawn.kind).toBe('row')
    if (drawn.kind !== 'row') return
    expect(kept({ reading: reading('free_no_fence', 2) })?.map((offer) => offer.plugin_id)).toEqual(
      drawn.offers.map((offer) => offer.plugin_id)
    )
  })
})
