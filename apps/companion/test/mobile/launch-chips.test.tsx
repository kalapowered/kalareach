/**
 * The row of agent controls in a session on the phone.
 *
 * It shows above the place where the person types, only while the prompt is ready, the host offers an
 * agent, no launch of the screen is in flight, the device holds the right a launch needs and the
 * screen lets the person type to the program. A press starts one agent, once.
 */

import type { ReactNode } from 'react'
import { afterEach, describe, expect, it } from 'vitest'
import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import type { ShellLaunchResult } from '@kalareach/protocol'

import recorded from '../../../../fixtures/shell-launch/answers.json'
import { AppProvider, useApp } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import type { LaunchPress, LaunchSurfaceReading } from '../../src/host/port'
import { chipsDrawing, chipsPlace } from '../../src/mobile/session/launch-chips'
import { LaunchChips } from '../../src/mobile/session/LaunchChips'
import type { LaunchChipsInput, LaunchLink } from '../../src/mobile/session/useLaunchChips'

afterEach(() => {
  cleanup()
})

/** A reading the host recorded, with the agents it offers cut to `count` where one is given. */
function reading(name: keyof typeof recorded, count?: number): LaunchSurfaceReading {
  const surface = structuredClone(recorded[name]) as unknown as { offers: unknown[] }
  if (count !== undefined) surface.offers = surface.offers.slice(0, count)
  return { state: 'served', surface } as unknown as LaunchSurfaceReading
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
  launch: null,
  inputs: undefined,
  stamp: 0,
  controlState: 'controlling',
  holdsRight: true,
  typing: true,
  terminal: true,
  connected: true
}

/** What a drawing of the row may change: its input, whether a keyboard stands over the page, and whether the session is low on room. */
type Drawn = Partial<LaunchChipsInput> & { readonly keyboardUp?: boolean; readonly lowRoom?: boolean }

/** Draws the row with the host stand-in's port around it. */
function draw(link: LaunchLink, given: Drawn = {}): { redraw: (next?: Drawn) => void } {
  const host = fakeHost()
  const tree = (next: Drawn) => (
    <AppProvider port={host.port}>
      {/* The session screen: the row stands in it, and so does the terminal's own keyboard. */}
      <div className="m-session">
        <textarea data-program-keyboard="" aria-label="Type to the program" />
        <LaunchChips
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

const row = () => screen.queryByRole('group', { name: 'Start an agent' })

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
  it('shows one control for each offered agent, in the host’s order, named Start and the label', async () => {
    const host = scripted()
    draw(host.link)
    const group = await screen.findByRole('group', { name: 'Start an agent' })
    const names = within(group)
      .getAllByRole('button')
      .map((button) => button.textContent)
    expect(names).toEqual(['Start Claude Code', 'Start Codex CLI'])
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
    const group = await screen.findByRole('group', { name: 'Start an agent' })
    const controls = within(group).getAllByRole('button')
    expect(controls.map((button) => button.textContent)).toEqual(['Start Claude Code', 'Start Codex CLI'])
    for (const control of controls) {
      expect(control).toBeDisabled()
      // Each says what it waits for, in the words of the switch that gives the control.
      expect(control.getAttribute('aria-description')).toBe('Take control')
      fireEvent.keyDown(control, { key: 'Enter' })
      fireEvent.keyUp(control, { key: 'Enter' })
      fireEvent.click(control)
    }
    expect(host.pressed).toEqual([])
  })

  it('goes live where it stands when control is taken: the same row and controls, none added or moved', async () => {
    const host = scripted()
    host.now.reading = reading('free_no_fence', 2)
    const view = draw(host.link, { typing: false, controlState: 'viewing' })
    const group = await screen.findByRole('group', { name: 'Start an agent' })
    const frame = group.parentElement
    const before = within(group).getAllByRole('button')
    expect(frame?.hasAttribute('data-needs-control')).toBe(true)
    // The host says, at the take, that this link holds the input at a prompt that is ready.
    host.now.reading = READY()
    view.redraw({ typing: true, controlState: 'controlling' })
    await waitFor(() => {
      expect(before[0]).toBeEnabled()
    })
    expect(screen.getByRole('group', { name: 'Start an agent' })).toBe(group)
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
      expect(control.hasAttribute('aria-description')).toBe(false)
    }
    fireEvent.click(before[1])
    expect(host.pressed).toHaveLength(1)
  })

  it('keeps its place through the take while the first reading after it is still the one before control', async () => {
    const host = scripted()
    host.now.reading = reading('free_no_fence', 2)
    const view = draw(host.link, { typing: false, controlState: 'viewing' })
    const group = await screen.findByRole('group', { name: 'Start an agent' })
    // Control is taken here, and the reading has not changed yet: the place stands, and does not go and come back.
    view.redraw({ typing: true, controlState: 'controlling' })
    expect(screen.getByRole('group', { name: 'Start an agent' })).toBe(group)
    for (const control of within(group).getAllByRole('button')) expect(control).toBeDisabled()
  })

  it('has no place where control cannot come: no right, no terminal view, or the input held elsewhere', async () => {
    const host = scripted()
    host.now.reading = reading('free_no_fence', 2)
    const view = draw(host.link, { typing: false, holdsRight: false })
    await surfaceRead(host)
    expect(row()).toBeNull()
    view.redraw({ holdsRight: true, terminal: false })
    expect(row()).toBeNull()
    host.now.reading = reading('verified_held_elsewhere', 2)
    view.redraw({ holdsRight: true, terminal: true, stamp: 1 })
    await waitFor(() => {
      expect(row()).toBeNull()
    })
  })

  it('goes while a launch of the screen is in flight', async () => {
    const host = scripted()
    draw(host.link)
    fireEvent.click(await screen.findByRole('button', { name: 'Start Claude Code' }))
    await waitFor(() => {
      expect(row()).toBeNull()
    })
    expect(host.pressed).toHaveLength(1)
  })

  it('makes one launch with the pressed offer and the prompt of the newest reading', async () => {
    const host = scripted()
    draw(host.link)
    const codex = await screen.findByRole('button', { name: 'Start Codex CLI' })
    // A second press before the first has settled does nothing.
    act(() => {
      codex.click()
      codex.click()
    })
    expect(host.pressed).toEqual([
      {
        command: { arguments: ['codex'] },
        expected_prompt_generation: '1',
        expected_buffer_revision: '1'
      }
    ])
  })

  it('quotes the prompt of the newest reading at the press, and not the first it read', async () => {
    const host = scripted()
    const view = draw(host.link)
    await screen.findByRole('group', { name: 'Start an agent' })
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
    fireEvent.click(screen.getByRole('button', { name: 'Start Codex CLI' }))
    expect(host.pressed).toEqual([
      {
        command: { arguments: ['codex'] },
        expected_prompt_generation: '2',
        expected_buffer_revision: '7'
      }
    ])
  })

  it('goes after the launch and comes back when the prompt is ready again', async () => {
    const host = scripted()
    const view = draw(host.link)
    fireEvent.click(await screen.findByRole('button', { name: 'Start Claude Code' }))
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
    expect(await screen.findByRole('group', { name: 'Start an agent' })).toBeTruthy()
  })

  it('says the host’s reason in a message in passing when it refuses a launch, with the row away', async () => {
    const host = scripted()
    draw(host.link)
    fireEvent.click(await screen.findByRole('button', { name: 'Start Claude Code' }))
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
    const chip = await screen.findByRole('button', { name: 'Start Claude Code' })
    chip.focus()
    expect(document.activeElement).toBe(chip)
    fireEvent.click(chip)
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
    const chip = await screen.findByRole('button', { name: 'Start Claude Code' })
    expect(document.activeElement).toBe(document.body)
    fireEvent.click(chip)
    await waitFor(() => {
      expect(row()).toBeNull()
    })
    expect(document.activeElement).toBe(document.body)
  })

  it('is not drawn while a keyboard stands over the page, and is back when the keyboard goes', async () => {
    const host = scripted()
    const view = draw(host.link)
    await screen.findByRole('group', { name: 'Start an agent' })
    view.redraw({ keyboardUp: true })
    await waitFor(() => {
      expect(row()).toBeNull()
    })
    view.redraw({ keyboardUp: false })
    await screen.findByRole('group', { name: 'Start an agent' })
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
    await screen.findByRole('group', { name: 'Start an agent' })
    view.redraw({ lowRoom: true })
    await waitFor(() => {
      expect(row()).toBeNull()
    })
    view.redraw({ lowRoom: false })
    await screen.findByRole('group', { name: 'Start an agent' })
  })

  it('is not drawn where the session is in its low-room state when the row is first weighed', async () => {
    const host = scripted()
    draw(host.link, { lowRoom: true })
    await surfaceRead(host)
    expect(row()).toBeNull()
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
    expect(await screen.findByRole('button', { name: 'Start Claude Code' })).toBeEnabled()
  })

  it('gives the focus to the terminal’s keyboard when a keyboard comes up while a control of the row has it', async () => {
    const host = scripted()
    const view = draw(host.link)
    const chip = await screen.findByRole('button', { name: 'Start Claude Code' })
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

describe('when the row is drawn', () => {
  const ready = (over: Partial<Parameters<typeof chipsDrawing>[0]> = {}) =>
    chipsDrawing({
      reading: READY(),
      holdsRight: true,
      typing: true,
      inFlight: false,
      ...over
    })

  it('says the agents to start and the prompt a press quotes', () => {
    const drawn = ready()
    expect(drawn.kind).toBe('row')
    if (drawn.kind !== 'row') return
    expect(drawn.offers.map((offer) => offer.label)).toEqual(['Claude Code', 'Codex CLI'])
    expect([drawn.promptGeneration, drawn.bufferRevision]).toEqual(['1', '1'])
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
      ...over
    })

  /** A verified prompt whose input nobody holds. */
  function verifiedFree(): LaunchSurfaceReading {
    const free = reading('verified_held_elsewhere', 2) as unknown as { surface: { input: string } }
    free.surface.input = 'free'
    return free as unknown as LaunchSurfaceReading
  }

  it('keeps the agents of the row before control, where nobody holds the input and no fence stands', () => {
    expect(kept()?.map((offer) => offer.label)).toEqual(['Claude Code', 'Codex CLI'])
  })

  it('keeps them where the prompt is verified and nobody holds the input, and where this device holds it', () => {
    expect(kept({ reading: verifiedFree() })?.map((offer) => offer.label)).toEqual(['Claude Code', 'Codex CLI'])
    expect(kept({ reading: READY() })?.map((offer) => offer.label)).toEqual(['Claude Code', 'Codex CLI'])
  })

  it('keeps nothing where control cannot bring the row', () => {
    expect(kept({ holdsRight: false })).toBeNull()
    expect(kept({ terminal: false })).toBeNull()
    expect(kept({ inFlight: true })).toBeNull()
    expect(kept({ reading: null })).toBeNull()
    expect(kept({ reading: { state: 'not_served' } })).toBeNull()
    expect(kept({ reading: reading('verified_held_elsewhere', 2) })).toBeNull()
    expect(kept({ reading: reading('not_at_prompt', 2) })).toBeNull()
    expect(kept({ reading: reading('stock_shell', 2) })).toBeNull()
    expect(kept({ reading: reading('free_no_fence', 0) })).toBeNull()
  })

  it('keeps what the row draws once control is held: the same agents in the same order', () => {
    const drawn = chipsDrawing({ reading: READY(), holdsRight: true, typing: true, inFlight: false })
    expect(drawn.kind).toBe('row')
    if (drawn.kind !== 'row') return
    expect(kept({ reading: reading('free_no_fence', 2) })?.map((offer) => offer.plugin_id)).toEqual(
      drawn.offers.map((offer) => offer.plugin_id)
    )
  })
})
