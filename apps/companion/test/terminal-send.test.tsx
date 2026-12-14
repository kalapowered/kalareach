/**
 * What the terminal view sends to the program while its window stands above the live screen, and
 * when it offers the way back.
 *
 * Every act that sends the program something first brings the window back, and is sent once native
 * code has answered that move: the view's hook is checked on its own, against a scripted host whose
 * answers to moves the test holds, so the order of the calls and of their answers is what is read.
 */

import { describe, expect, it } from 'vitest'
import { act, renderHook, waitFor } from '@testing-library/react'

import { fakeHost } from '../src/host/fake'
import { failureCode, type HostPort, type ProgramInput, type TerminalMove } from '../src/host/port'
import { useTerminalView } from '../src/terminal/view'

const SESSION_MAIN = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

/** The session's own place, as the store gives it: the same one at every render. */
const kept = { begin: () => ({ place: null, keep: () => undefined }) }

/** A move native code refused, as the page's port rejects with it. */
const REFUSED = { code: 'INVALID_ARGUMENT', message: 'That move was refused.', retry: 'never' }

/**
 * The failure of an act whose window did not come back to the live screen: a code and words of the
 * page's own, whatever failure the move itself gave.
 */
const NOT_BACK = { code: 'LIVE_RETURN_FAILED', message: 'Not sent: the terminal could not go back to the live screen.' }

/**
 * Wraps a port so the page's calls on its views are written down in the order it made them and the
 * answers of its moves wait for the test, once `gate.holding` is set. A held move reaches the
 * scripted host only as the test answers it, and 'answered' is written once the host's call has
 * settled, which is all the page can see of it. While `gate.keepsAbove` is set the host is given a
 * move of no cells in the place of a return, so it settles the return and leaves the window above.
 */
function gated(port: HostPort) {
  const order: string[] = []
  const held: { readonly move: TerminalMove; readonly answer: () => void; readonly refuse: (failure: unknown) => void }[] =
    []
  const gate = { holding: false, keepsAbove: false }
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
              answer: () => {
                const given = gate.keepsAbove && 'live' in move ? { number: move.number, across: 0, down: 0 } : move
                void view
                  .move(given)
                  // The host draws and settles the move a moment after its call answers.
                  .then(() => (gate.keepsAbove ? new Promise<void>((done) => setTimeout(done, 20)) : undefined))
                  .then(() => {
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
        },
        input: (input) => {
          order.push(input.kind)
          return view.input(input)
        },
        launch: (press) => {
          order.push('launch')
          return view.launch(press)
        }
      }
    }
  }
  return { port: wrapped, order, held, gate }
}

/** Opens the hook on the first view, takes control, and moves the window three rows up the history. */
async function aboveTheLiveScreen() {
  const { port, controls } = fakeHost()
  const calls = gated(port)
  const access = { input: true, pending: 0 }
  const view = renderHook(() =>
    useTerminalView(calls.port, SESSION_MAIN, () => ({ columns: 80, rows: 24 }), true, undefined,
      (shortcut) => access.input || shortcut === access.pending, kept)
  )
  await waitFor(() => {
    expect(view.result.current.frame).not.toBeNull()
  })
  await act(async () => {
    view.result.current.takeControl()
  })
  await waitFor(() => {
    expect(view.result.current.controlTake()).not.toBeNull()
  })
  act(() => {
    view.result.current.pan({ across: 0, down: -3 })
  })
  await waitFor(() => {
    expect(view.result.current.frame?.window.above).toBe(3)
  })
  calls.order.length = 0
  calls.gate.holding = true
  return { view, controls, access, ...calls }
}

/**
 * Answers the held move at `index`, waits until its answer has been written down, and lets what the
 * answer set off run. A move that was never made fails here, in the case's own words.
 */
async function answerHeld(
  calls: { readonly order: readonly string[]; readonly held: readonly { readonly answer: () => void }[] },
  index: number
): Promise<void> {
  expect(calls.held.length).toBeGreaterThan(index)
  await act(async () => {
    calls.held[index]?.answer()
  })
  await waitFor(() => {
    expect(calls.order.filter((each) => each === 'answered')).toHaveLength(index + 1)
  })
  await act(async () => undefined)
}

const TEXT: ProgramInput = { kind: 'text', text: 'ls' }
const PASTE: ProgramInput = { kind: 'paste', text: 'echo one' }
const WHEEL: ProgramInput = { kind: 'wheel', column: 3, line: 2, turns: 1, shift: false, alt: false, control: false }

/** A key press as the program's keyboard makes it. */
const KEY: ProgramInput = {
  kind: 'key',
  event: 'press',
  key: 'Escape',
  base: null,
  keypad: null,
  shift: false,
  alt: false,
  control: false,
  caps_lock: false,
  num_lock: false
}

/** A launch as a chip presses it: the host decides what it makes of it. */
const PRESS = { command: 'claude', expected_prompt_generation: 1, expected_buffer_revision: 1 } as never

it.each(['abandon', 'take', 'release'])('cancels a queued shortcut before dispatch on %s', async (action) => {
  const { port, controls } = fakeHost()
  let answer!: () => void
  const gate = new Promise<void>((resolve) => { answer = resolve })
  const cancelled: number[] = []
  const wrapped: HostPort = {
    ...port,
    openTerminalView: async (...args) => {
      const view = await port.openTerminalView(...args)
      return {
        ...view,
        input: async (input) => {
          if (input.kind === 'release') await gate
          await view.input(input)
        },
        cancelShortcut: (through) => {
          cancelled.push(through)
          return view.cancelShortcut(through)
        }
      }
    }
  }
  const view = renderHook(() =>
    useTerminalView(wrapped, SESSION_MAIN, () => ({ columns: 80, rows: 24 }), true, undefined, () => true, kept)
  )
  await waitFor(() => { expect(view.result.current.frame).not.toBeNull() })
  act(() => { view.result.current.takeControl() })
  await waitFor(() => { expect(view.result.current.controlTake()).toBe(1) })
  act(() => {
    view.result.current.lookAround()
    view.result.current.takeControl({ shortcut: 17, expected_foreground: 0, expected_contact: '00000000-0000-4000-8000-000000000001' })
    view.result.current.cancelShortcut({ only: 16 })
    view.result.current.cancelShortcut({ beforeForeground: 0 })
    expect(cancelled).toEqual([])
    if (action === 'abandon') view.result.current.cancelShortcut({ only: 17 })
    else if (action === 'take') view.result.current.takeControl()
    else view.result.current.lookAround()
  })
  const host = controls.terminalViews[0]
  expect(cancelled).toEqual([17])
  expect(view.result.current.control?.state).toBe(action === 'take' ? 'taking' : 'watching')
  expect(host.inputs).toEqual([{ kind: 'take', number: 1 }])
  await act(async () => { answer() })
  if (action === 'abandon') act(() => { view.result.current.takeControl() })
  const final = action === 'release' ? 'release' : 'take'
  await waitFor(() => {
    expect(host.inputs).toEqual([{ kind: 'take', number: 1 }, { kind: 'release', number: 2 }, { kind: final, number: 4 }])
    expect(view.result.current.controlTake()).toBe(final === 'take' ? 4 : null)
  })
  view.unmount()
})

describe('what is sent to the program from a window above the live screen', () => {
  for (const [name, input] of [
    ['text', TEXT],
    ['a paste', PASTE],
    ['a key', KEY],
    ['a wheel turn the program gets', WHEEL]
  ] as const) {
    it(`sends ${name} only after the move to the live screen has answered`, async () => {
      const { view, controls, order, held } = await aboveTheLiveScreen()
      let sent: Promise<void> | undefined
      act(() => {
        sent = view.result.current.toProgram(input)
      })
      // The return is made, unanswered: nothing has gone to the program.
      expect(order).toEqual(['move'])
      expect(held.map((each) => each.move)).toEqual([expect.objectContaining({ live: true })])
      expect(controls.terminalViews[0]?.inputs.filter((each) => each.kind === input.kind)).toEqual([])
      await act(async () => {
        held[0]?.answer()
        await sent
      })
      expect(order).toEqual(['move', 'answered', input.kind])
      expect(controls.terminalViews[0]?.inputs.filter((each) => each.kind === input.kind)).toHaveLength(1)
    })
  }

  it('sends what is made while the return waits behind it, in the order it was made, with one return', async () => {
    const { view, order, held } = await aboveTheLiveScreen()
    let first: Promise<void> | undefined
    let second: Promise<void> | undefined
    act(() => {
      first = view.result.current.toProgram(TEXT)
      second = view.result.current.toProgram(PASTE)
    })
    expect(order).toEqual(['move'])
    expect(held).toHaveLength(1)
    await act(async () => {
      held[0]?.answer()
      await Promise.all([first, second])
    })
    expect(order).toEqual(['move', 'answered', 'text', 'paste'])
  })

  it('sends nothing where the move to the live screen fails, says why, and asks again at the next act', async () => {
    const { view, controls, order, held } = await aboveTheLiveScreen()
    let sent: Promise<void> | undefined
    act(() => {
      sent = view.result.current.toProgram(TEXT)
    })
    await act(async () => {
      held[0]?.refuse(REFUSED)
      // The failure is the page's own, whatever the move failed with: the program was sent nothing.
      await expect(sent).rejects.toMatchObject(NOT_BACK)
    })
    expect(order).toEqual(['move', 'refused'])
    expect(controls.terminalViews[0]?.inputs.filter((each) => each.kind === 'text')).toEqual([])
    // The words of an input that failed, as any failed input gets them.
    await waitFor(() => {
      expect(view.result.current.unsent).toBe(NOT_BACK.message)
    })
    // The refused move moved nothing: the window is still above, and the next act returns it again.
    expect(view.result.current.frame?.window.above).toBe(3)
    act(() => {
      void view.result.current.toProgram(PASTE).catch(() => undefined)
    })
    expect(held).toHaveLength(2)
    expect(order.at(-1)).toBe('move')
  })

  it('sends nothing where control is lost while the window comes back', async () => {
    const { view, controls, order, held } = await aboveTheLiveScreen()
    let sent: Promise<void> | undefined
    act(() => {
      sent = view.result.current.toProgram(TEXT)
    })
    act(() => {
      controls.terminalViews[0]?.loseControl()
    })
    await waitFor(() => {
      expect(view.result.current.controlTake()).toBeNull()
    })
    await act(async () => {
      held[0]?.answer()
      await sent
    })
    expect(order).toEqual(['move', 'answered'])
    expect(controls.terminalViews[0]?.inputs.filter((each) => each.kind === 'text')).toEqual([])
  })

  it.each(['text', 'paste', 'older shortcut', 'current shortcut'])(
    'limits a delayed permission exception to the exact pending press on return: %s',
    async (action) => {
      const { view, controls, access, order, held } = await aboveTheLiveScreen()
      let finished!: Promise<unknown>
      act(() => {
        const launch = view.result.current.launch
        if (!launch) throw new Error('Missing terminal')
        finished = action === 'text' || action === 'paste'
          ? view.result.current.toProgram(action === 'text' ? TEXT : PASTE)
          : launch.press({
              command: { arguments: ['claude'] }, expected_prompt_generation: '7', expected_buffer_revision: '12',
              expected_take: 1, shortcut: 17, expected_foreground: 0, expected_contact: '00000000-0000-4000-8000-000000000001'
            })
      })
      expect(order).toEqual(['move'])
      access.input = false
      access.pending = action === 'older shortcut' ? 18 : 17
      expect(view.result.current.controlTake()).toBeNull()
      await act(async () => {
        held[0].answer()
        if (action === 'older shortcut') await expect(finished).rejects.toMatchObject({ code: 'LEASE_LOST' })
        else await finished
      })
      const sent = action === 'current shortcut'
      expect(order).toEqual(sent ? ['move', 'answered', 'launch'] : ['move', 'answered'])
      expect(controls.launches).toHaveLength(sent ? 1 : 0)
      expect(controls.terminalViews[0].inputs).toEqual([{ kind: 'take', number: 1 }])
    }
  )

  it('presses a launch only after the move to the live screen has answered', async () => {
    const { view, order, held } = await aboveTheLiveScreen()
    const press = { command: 'claude', expected_prompt_generation: 1, expected_buffer_revision: 1 } as never
    let pressed: Promise<unknown> | undefined
    await waitFor(() => {
      expect(view.result.current.launch).not.toBeNull()
    })
    act(() => {
      pressed = view.result.current.launch?.press(press)
    })
    expect(order).toEqual(['move'])
    await act(async () => {
      held[0]?.answer()
      await pressed?.catch(() => undefined)
    })
    // The launch went once the answer was in, whatever the host then made of it: the host decides
    // whether the view holds the input that the launch types into.
    expect(order).toEqual(['move', 'answered', 'launch'])
  })

  it('sends at once, with no move, where the window is at the live screen', async () => {
    const { view, controls, order, held } = await aboveTheLiveScreen()
    // Back on the live screen first, answered and settled.
    act(() => {
      view.result.current.live()
    })
    await act(async () => {
      held[0]?.answer()
    })
    await waitFor(() => {
      expect(view.result.current.frame?.window.above).toBe(0)
    })
    order.length = 0
    act(() => {
      void view.result.current.toProgram(TEXT)
    })
    expect(order).toEqual(['text'])
    // An act the session's composer makes goes at once too, with no move of its own.
    let ran = false
    void view.result.current.atLive(() => {
      ran = true
      return Promise.resolve()
    })
    expect(ran).toBe(true)
    expect(held).toHaveLength(1)
    expect(controls.terminalViews[0]?.inputs.filter((each) => each.kind === 'text')).toHaveLength(1)
  })
})

describe('every return to the live screen is waited for, and nothing goes after one that failed', () => {
  it('sends text only after the Live move has answered', async () => {
    const { view, controls, order, held } = await aboveTheLiveScreen()
    act(() => {
      view.result.current.live()
    })
    expect(order).toEqual(['move'])
    let sent: Promise<void> | undefined
    act(() => {
      sent = view.result.current.toProgram(TEXT)
    })
    // The Live move is a return on its way, as any act's return is: the text waits for its answer.
    expect(order).toEqual(['move'])
    expect(held).toHaveLength(1)
    expect(controls.terminalViews[0]?.inputs.filter((each) => each.kind === 'text')).toEqual([])
    await act(async () => {
      held[0]?.answer()
      await sent
    })
    expect(order).toEqual(['move', 'answered', 'text'])
    expect(held).toHaveLength(1)
    expect(controls.terminalViews[0]?.inputs.filter((each) => each.kind === 'text')).toHaveLength(1)
  })

  it('sends no key where the move to the live screen is refused', async () => {
    const { view, controls, order, held } = await aboveTheLiveScreen()
    let sent: Promise<void> | undefined
    act(() => {
      sent = view.result.current.toProgram(KEY)
    })
    expect(order).toEqual(['move'])
    await act(async () => {
      held[0]?.refuse(REFUSED)
      await expect(sent).rejects.toMatchObject(NOT_BACK)
    })
    expect(order).toEqual(['move', 'refused'])
    expect(controls.terminalViews[0]?.inputs.filter((each) => each.kind === 'key')).toEqual([])
  })

  it('sends nothing where the Live move fails, and the failed move no longer waits', async () => {
    const { view, controls, order, held } = await aboveTheLiveScreen()
    act(() => {
      view.result.current.live()
    })
    expect(view.result.current.moving).toBe(true)
    let sent: Promise<void> | undefined
    act(() => {
      sent = view.result.current.toProgram(TEXT)
    })
    expect(order).toEqual(['move'])
    await act(async () => {
      held[0]?.refuse(REFUSED)
      await expect(sent).rejects.toMatchObject(NOT_BACK)
    })
    expect(order).toEqual(['move', 'refused'])
    expect(controls.terminalViews[0]?.inputs.filter((each) => each.kind === 'text')).toEqual([])
    // No move waits for a screen: the failed one is out of the waiting moves, as a refused return is.
    expect(view.result.current.moving).toBe(false)
    expect(view.result.current.frame?.window.above).toBe(3)
  })

  it('returns again where a drag put the window above before the key had its turn', async () => {
    const calls = await aboveTheLiveScreen()
    const { view, controls, order, held } = calls
    let sent: Promise<unknown> | undefined
    act(() => {
      sent = view.result.current.toProgram(TEXT).then(
        () => 'sent',
        (failure: unknown) => failure
      )
    })
    expect(order).toEqual(['move'])
    // A drag made while the return waits is a move of its own and keeps its response.
    act(() => {
      view.result.current.pan({ across: 0, down: -1 })
    })
    expect(order).toEqual(['move', 'move'])
    await answerHeld(calls, 0)
    // At its turn the key finds the window above again: it makes a second return and waits for it.
    expect(order).toEqual(['move', 'move', 'answered', 'move'])
    expect(controls.terminalViews[0]?.inputs.filter((each) => each.kind === 'text')).toEqual([])
    await answerHeld(calls, 1)
    await answerHeld(calls, 2)
    expect(await sent).toBe('sent')
    expect(order.at(-1)).toBe('text')
    expect(held).toHaveLength(3)
    expect(controls.terminalViews[0]?.inputs.filter((each) => each.kind === 'text')).toHaveLength(1)
  })

  it('sends nothing, and says so in its own words, where three returns do not leave the window at the live screen', async () => {
    const calls = await aboveTheLiveScreen()
    const { view, controls, order, held, gate } = calls
    gate.keepsAbove = true
    let sent: Promise<unknown> | undefined
    act(() => {
      sent = view.result.current.toProgram(TEXT).then(
        () => 'sent',
        (failure: unknown) => failure
      )
    })
    for (let returned = 0; returned < 3; returned += 1) {
      expect(held).toHaveLength(returned + 1)
      await answerHeld(calls, returned)
    }
    // The third return leaves the window above too: no fourth, and the text is not sent.
    expect(held).toHaveLength(3)
    expect(order).toEqual(['move', 'answered', 'move', 'answered', 'move', 'answered'])
    expect(failureCode(await sent)).toBe(NOT_BACK.code)
    expect(controls.terminalViews[0]?.inputs.filter((each) => each.kind === 'text')).toEqual([])
    await waitFor(() => {
      expect(view.result.current.unsent).toBe(NOT_BACK.message)
    })
  })

  it('presses no launch where control is lost while the window comes back', async () => {
    const { view, controls, order, held } = await aboveTheLiveScreen()
    await waitFor(() => {
      expect(view.result.current.launch).not.toBeNull()
    })
    let pressed: Promise<unknown> | undefined
    act(() => {
      pressed = view.result.current.launch?.press(PRESS).then(
        () => 'pressed',
        (failure: unknown) => failure
      )
    })
    expect(order).toEqual(['move'])
    act(() => {
      controls.terminalViews[0]?.loseControl()
    })
    await waitFor(() => {
      expect(view.result.current.controlTake()).toBeNull()
    })
    await act(async () => {
      held[0]?.answer()
      await pressed
    })
    expect(order).toEqual(['move', 'answered'])
    // The press ends as the host ends one the view cannot make: the view does not hold the terminal.
    expect(failureCode(await pressed)).toBe('LEASE_LOST')
  })

  it('presses no launch where the view is closed while the window comes back', async () => {
    const { view, order, held } = await aboveTheLiveScreen()
    await waitFor(() => {
      expect(view.result.current.launch).not.toBeNull()
    })
    let pressed: Promise<unknown> | undefined
    act(() => {
      pressed = view.result.current.launch?.press(PRESS).then(
        () => 'pressed',
        (failure: unknown) => failure
      )
    })
    expect(order).toEqual(['move'])
    view.unmount()
    await act(async () => {
      held[0]?.answer()
      await pressed
    })
    expect(order).toEqual(['move', 'answered'])
    expect(failureCode(await pressed)).toBe('LEASE_LOST')
  })
})

describe('where the view can move', () => {
  it('can move while it is attached and shows a screen, and not once it has ended', async () => {
    const { port, controls } = fakeHost()
    const view = renderHook(() =>
      useTerminalView(port, SESSION_MAIN, () => ({ columns: 80, rows: 24 }), true, undefined, () => true, kept)
    )
    await waitFor(() => {
      expect(view.result.current.frame).not.toBeNull()
    })
    expect(view.result.current.movable).toBe(true)
    act(() => {
      controls.terminalViews[0]?.end('The session ended.')
    })
    await waitFor(() => {
      expect(view.result.current.state?.state).toBe('ended')
    })
    // The last screen is kept, and nothing can move it.
    expect(view.result.current.frame).not.toBeNull()
    expect(view.result.current.movable).toBe(false)
  })

  it('cannot move across a reconnect until the new view has answered', async () => {
    const { port, controls } = fakeHost()
    const view = renderHook(() =>
      useTerminalView(port, SESSION_MAIN, () => ({ columns: 80, rows: 24 }), true, undefined, () => true, kept)
    )
    await waitFor(() => {
      expect(view.result.current.frame).not.toBeNull()
    })
    controls.holdTerminalViews()
    act(() => {
      controls.terminalViews[0]?.end('The connection went.')
    })
    await waitFor(() => {
      expect(view.result.current.movable).toBe(false)
    })
    act(() => {
      view.result.current.again()
    })
    await waitFor(() => {
      expect(controls.terminalViews).toHaveLength(2)
    })
    // The new view has published nothing: the screen drawn before stays, and it cannot be moved.
    expect(view.result.current.frame).not.toBeNull()
    expect(view.result.current.state).toBeNull()
    expect(view.result.current.movable).toBe(false)
    act(() => {
      controls.terminalViews[1]?.show()
    })
    await waitFor(() => {
      expect(view.result.current.movable).toBe(true)
    })
  })
})
