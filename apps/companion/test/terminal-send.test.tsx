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
import { failureMessage, type HostPort, type ProgramInput, type TerminalMove } from '../src/host/port'
import { useTerminalView } from '../src/terminal/view'

const SESSION_MAIN = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

/** The session's own place, as the store gives it: the same one at every render. */
const kept = { begin: () => ({ place: null, keep: () => undefined }) }

/** A move native code refused, as the page's port rejects with it. */
const REFUSED = { code: 'INVALID_ARGUMENT', message: 'That move was refused.', retry: 'never' }

/**
 * Wraps a port so the page's calls on its views are written down in the order it made them and the
 * answers of its moves wait for the test, once `gate.holding` is set. A held move reaches the
 * scripted host only as the test answers it.
 */
function gated(port: HostPort) {
  const order: string[] = []
  const held: { readonly move: TerminalMove; readonly answer: () => void; readonly refuse: (failure: unknown) => void }[] =
    []
  const gate = { holding: false }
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
                order.push('answered')
                view.move(move).then(resolve, reject)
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
  const view = renderHook(() =>
    useTerminalView(calls.port, SESSION_MAIN, () => ({ columns: 80, rows: 24 }), true, undefined, true, kept)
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
  return { view, controls, ...calls }
}

const TEXT: ProgramInput = { kind: 'text', text: 'ls' }
const PASTE: ProgramInput = { kind: 'paste', text: 'echo one' }
const WHEEL: ProgramInput = { kind: 'wheel', column: 3, line: 2, turns: 1, shift: false, alt: false, control: false }

describe('what is sent to the program from a window above the live screen', () => {
  for (const [name, input] of [
    ['text', TEXT],
    ['a paste', PASTE],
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
      await expect(sent).rejects.toBe(REFUSED)
    })
    expect(order).toEqual(['move', 'refused'])
    expect(controls.terminalViews[0]?.inputs.filter((each) => each.kind === 'text')).toEqual([])
    // The words of an input that failed, as any failed input gets them.
    await waitFor(() => {
      expect(view.result.current.unsent).toBe(failureMessage(REFUSED))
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
    expect(view.result.current.backToLive()).toBeNull()
    expect(held).toHaveLength(1)
    expect(controls.terminalViews[0]?.inputs.filter((each) => each.kind === 'text')).toHaveLength(1)
  })
})

describe('where the view can move', () => {
  it('can move while it is attached and shows a screen, and not once it has ended', async () => {
    const { port, controls } = fakeHost()
    const view = renderHook(() =>
      useTerminalView(port, SESSION_MAIN, () => ({ columns: 80, rows: 24 }), true, undefined, true, kept)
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
      useTerminalView(port, SESSION_MAIN, () => ({ columns: 80, rows: 24 }), true, undefined, true, kept)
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
