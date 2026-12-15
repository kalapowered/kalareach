/**
 * The composer's Send and its sheets, each on its own: which control takes a press, when the sheet
 * opens, and what holds while a pick is under way.
 */

import { useRef, useState, type ReactNode } from 'react'
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'

import { AttachControl } from '../../src/mobile/session/AttachControl'
import { LONG_PRESS_MS } from '../../src/mobile/session/long-press'
import { SendControl, createPressRecord, type SendAction } from '../../src/mobile/session/SendControl'
import { SETTLE_MS } from '../../src/mobile/session/settle'

afterEach(() => {
  vi.useRealTimers()
  cleanup()
})

// A page with no layout has every box at the origin, so the press stands on the control it is made on.
const POINTER = { pointerId: 1, isPrimary: true, pointerType: 'touch', clientX: 0, clientY: 0 } as const

function action(id: string, run: () => void): SendAction {
  return { id, testId: id, disabled: false, run }
}

interface Calls {
  readonly sent: string[]
  readonly stopped: string[]
  readonly steered: string[]
  readonly left: string[]
  /** What the control told the screen of a dropped press, in order: the control that was dropped, or 'none'. */
  readonly dropped: string[]
}

function Harness({
  empty,
  calls,
  typing = false,
  mark,
  off = false
}: {
  readonly empty: boolean
  readonly calls: Calls
  /** Whether the change being drawn was made by a letter that the person typed in the field. */
  readonly typing?: boolean
  /** The field's own mark across drawings, where a case reads what the control does with it. */
  readonly mark?: { current: boolean }
  /** Whether Send is disabled, as it is while a send waits. */
  readonly off?: boolean
}): ReactNode {
  const [pressed] = useState(createPressRecord)
  return (
    <SendControl
      sendId="send"
      describedBy={undefined}
      sendDisabled={off}
      onSend={() => {
        calls.sent.push('send')
      }}
      fieldEmpty={empty}
      steer={{ ...action('steer', () => calls.steered.push('steer')), turn: 'turn' }}
      queue={null}
      stop={{ ...action('stop', () => calls.stopped.push('stop')), turn: 'turn' }}
      target={44}
      leaveField={() => calls.left.push('left')}
      onPress={() => undefined}
      typedRef={mark ?? { current: typing }}
      pressed={pressed}
      onDropped={(role) => {
        calls.dropped.push(role ?? 'none')
      }}
      focusWhenGone={() => null}
    />
  )
}

function calls(): Calls {
  return { sent: [], stopped: [], steered: [], left: [], dropped: [] }
}

/** A tap on `control`, as a finger makes it: the press, the release and the click. */
function tap(control: HTMLElement): void {
  fireEvent.pointerDown(control, POINTER)
  fireEvent.pointerUp(control, POINTER)
  fireEvent.click(control, { detail: 1 })
}

describe('Send and Stop, which stand in one place', () => {
  it('takes no press for the settle time after Stop has taken the place, and one after it', () => {
    vi.useFakeTimers({ toFake: ['performance'] })
    const seen = calls()
    const view = render(<Harness empty={false} calls={seen} />)
    act(() => {
      vi.advanceTimersByTime(2000)
    })
    view.rerender(<Harness empty calls={seen} />)
    const stop = screen.getByRole('button', { name: 'Stop' })
    // The control is drawn ready at once: a press that began too early commits nothing.
    expect(stop).toBeEnabled()
    act(() => {
      vi.advanceTimersByTime(100)
    })
    tap(stop)
    expect(seen.stopped).toEqual([])
    expect(seen.sent).toEqual([])
    act(() => {
      vi.advanceTimersByTime(SETTLE_MS)
    })
    tap(stop)
    expect(seen.stopped).toEqual(['stop'])
  })

  it('takes no press for the settle time after its mount, and one at once when a letter that the person typed has been drawn', () => {
    vi.useFakeTimers({ toFake: ['performance'] })
    const seen = calls()
    const view = render(<Harness empty={false} calls={seen} />)
    // The control took the place at its mount: a press that begins now commits nothing.
    tap(screen.getByRole('button', { name: 'Send' }))
    expect(seen.sent).toEqual([])
    // A letter that the person typed on a Send that stands is their own act, and the settle time is over.
    view.rerender(<Harness empty={false} typing calls={seen} />)
    tap(screen.getByRole('button', { name: 'Send' }))
    expect(seen.sent).toEqual(['send'])
  })

  it('takes no press for the settle time after the mount of Stop, and one after it', () => {
    vi.useFakeTimers({ toFake: ['performance'] })
    const seen = calls()
    render(<Harness empty calls={seen} />)
    tap(screen.getByRole('button', { name: 'Stop' }))
    expect(seen.stopped).toEqual([])
    act(() => {
      vi.advanceTimersByTime(SETTLE_MS)
    })
    tap(screen.getByRole('button', { name: 'Stop' }))
    expect(seen.stopped).toEqual(['stop'])
  })

  it('takes a press at once when Send has taken the place for a letter that the person typed', () => {
    vi.useFakeTimers({ toFake: ['performance'] })
    const seen = calls()
    const view = render(<Harness empty calls={seen} />)
    act(() => {
      vi.advanceTimersByTime(2000)
    })
    view.rerender(<Harness empty={false} typing calls={seen} />)
    act(() => {
      vi.advanceTimersByTime(100)
    })
    tap(screen.getByRole('button', { name: 'Send' }))
    expect(seen.sent).toEqual(['send'])
    expect(seen.stopped).toEqual([])
  })

  it('takes no press for the settle time when Send has taken the place because a draft arrived from elsewhere', () => {
    vi.useFakeTimers({ toFake: ['performance'] })
    const seen = calls()
    const view = render(<Harness empty calls={seen} />)
    act(() => {
      vi.advanceTimersByTime(2000)
    })
    view.rerender(<Harness empty={false} calls={seen} />)
    act(() => {
      vi.advanceTimersByTime(100)
    })
    // A press meant for Stop must not send a text that the person did not write here, nor stop anything.
    tap(screen.getByRole('button', { name: 'Send' }))
    expect(seen.sent).toEqual([])
    expect(seen.stopped).toEqual([])
    act(() => {
      vi.advanceTimersByTime(SETTLE_MS)
    })
    tap(screen.getByRole('button', { name: 'Send' }))
    expect(seen.sent).toEqual(['send'])
  })

  it('keeps the settle time of a change after the mount through a letter that the person typed on the Send that stands', () => {
    vi.useFakeTimers({ toFake: ['performance'] })
    const seen = calls()
    const view = render(<Harness empty calls={seen} />)
    act(() => {
      vi.advanceTimersByTime(2000)
    })
    // The place goes to Send for a reason that is not a letter (the host's answer), and a letter follows.
    view.rerender(<Harness empty={false} calls={seen} />)
    view.rerender(<Harness empty={false} typing calls={seen} />)
    act(() => {
      vi.advanceTimersByTime(100)
    })
    tap(screen.getByRole('button', { name: 'Send' }))
    expect(seen.sent).toEqual([])
    act(() => {
      vi.advanceTimersByTime(SETTLE_MS)
    })
    tap(screen.getByRole('button', { name: 'Send' }))
    expect(seen.sent).toEqual(['send'])
  })

  it('clears the mark of a typed letter at the drawing that shows it, so a draft that arrives in the same task settles', () => {
    vi.useFakeTimers({ toFake: ['performance'] })
    const seen = calls()
    const mark = { current: false }
    const view = render(<Harness empty calls={seen} mark={mark} />)
    act(() => {
      vi.advanceTimersByTime(2000)
    })
    // The field's handler sets the mark; the drawing that shows the letter's change clears it.
    mark.current = true
    view.rerender(<Harness empty={false} calls={seen} mark={mark} />)
    expect(mark.current).toBe(false)
    // In the same task, with no timer run, the host answers (the field clears) and a draft arrives.
    view.rerender(<Harness empty calls={seen} mark={mark} />)
    view.rerender(<Harness empty={false} calls={seen} mark={mark} />)
    act(() => {
      vi.advanceTimersByTime(100)
    })
    tap(screen.getByRole('button', { name: 'Send' }))
    expect(seen.sent).toEqual([])
    expect(seen.stopped).toEqual([])
    act(() => {
      vi.advanceTimersByTime(SETTLE_MS)
    })
    tap(screen.getByRole('button', { name: 'Send' }))
    expect(seen.sent).toEqual(['send'])
  })

  it('keeps no record of a press on a Send that is disabled, so no press is said to be dropped when Stop takes its place', () => {
    vi.useFakeTimers({ toFake: ['performance'] })
    const seen = calls()
    const view = render(<Harness empty={false} off calls={seen} />)
    act(() => {
      vi.advanceTimersByTime(2000)
    })
    // The finger goes down on the disabled Send (an engine passes the pointer to it), the host's answer empties the
    // field and puts Stop under the finger, and the finger lifts on Stop (no click comes: the press began on
    // another element).
    fireEvent.pointerDown(screen.getByRole('button', { name: 'Send' }), POINTER)
    view.rerender(<Harness empty calls={seen} />)
    fireEvent.pointerUp(screen.getByRole('button', { name: 'Stop' }), POINTER)
    expect(seen.dropped.filter((role) => role !== 'none')).toEqual([])
    expect(seen.sent).toEqual([])
    expect(seen.stopped).toEqual([])
  })

  it('tells the screen of each press that it drops, the same kind of press more than once', () => {
    vi.useFakeTimers({ toFake: ['performance'] })
    const seen = calls()
    const view = render(<Harness empty={false} calls={seen} />)
    act(() => {
      vi.advanceTimersByTime(2000)
    })
    view.rerender(<Harness empty calls={seen} />)
    const stop = screen.getByRole('button', { name: 'Stop' })
    // Two taps inside the settle time of Stop: each is dropped, and the screen is told of each.
    tap(stop)
    tap(stop)
    expect(seen.dropped.filter((role) => role !== 'none')).toEqual(['stop', 'stop'])
    expect(seen.stopped).toEqual([])
  })

  it('commits nothing for a press that began on Send and ends on Stop', () => {
    vi.useFakeTimers({ toFake: ['performance'] })
    const seen = calls()
    const view = render(<Harness empty={false} calls={seen} />)
    act(() => {
      vi.advanceTimersByTime(2000)
    })
    const send = screen.getByRole('button', { name: 'Send' })
    fireEvent.pointerDown(send, POINTER)
    // The host answers: the field clears and Stop takes the place under the finger.
    view.rerender(<Harness empty calls={seen} />)
    act(() => {
      vi.advanceTimersByTime(SETTLE_MS + 100)
    })
    const stop = screen.getByRole('button', { name: 'Stop' })
    fireEvent.pointerUp(stop, POINTER)
    fireEvent.click(stop, { detail: 1 })
    expect(seen.stopped).toEqual([])
    expect(seen.sent).toEqual([])
  })

  it('commits nothing for a press that began on Stop and ends on Send', () => {
    vi.useFakeTimers({ toFake: ['performance'] })
    const seen = calls()
    const view = render(<Harness empty calls={seen} />)
    act(() => {
      vi.advanceTimersByTime(2000)
    })
    fireEvent.pointerDown(screen.getByRole('button', { name: 'Stop' }), POINTER)
    view.rerender(<Harness empty={false} calls={seen} />)
    act(() => {
      vi.advanceTimersByTime(SETTLE_MS + 100)
    })
    const send = screen.getByRole('button', { name: 'Send' })
    fireEvent.pointerUp(send, POINTER)
    fireEvent.click(send, { detail: 1 })
    expect(seen.stopped).toEqual([])
    expect(seen.sent).toEqual([])
  })

  it('commits nothing at the release of a press that began on Stop when a letter that the person typed has put Send in its place', () => {
    vi.useFakeTimers({ toFake: ['performance'] })
    const seen = calls()
    const view = render(<Harness empty calls={seen} />)
    act(() => {
      vi.advanceTimersByTime(2000)
    })
    fireEvent.pointerDown(screen.getByRole('button', { name: 'Stop' }), POINTER)
    // No settle waits for the person's own letter, so only the check at the release holds the press back.
    view.rerender(<Harness empty={false} typing calls={seen} />)
    const send = screen.getByRole('button', { name: 'Send' })
    fireEvent.pointerUp(send, POINTER)
    fireEvent.click(send, { detail: 1 })
    expect(seen.stopped).toEqual([])
    expect(seen.sent).toEqual([])
  })

  it('treats a click that no press came before as a press that begins when it comes', () => {
    vi.useFakeTimers({ toFake: ['performance'] })
    const seen = calls()
    const view = render(<Harness empty={false} calls={seen} />)
    act(() => {
      vi.advanceTimersByTime(2000)
    })
    view.rerender(<Harness empty calls={seen} />)
    const stop = screen.getByRole('button', { name: 'Stop' })
    fireEvent.click(stop)
    expect(seen.stopped).toEqual([])
    act(() => {
      vi.advanceTimersByTime(SETTLE_MS)
    })
    fireEvent.click(stop)
    expect(seen.stopped).toEqual(['stop'])
  })

  it('keeps the long press from sending across a change of the place', () => {
    vi.useFakeTimers({ toFake: ['performance', 'setTimeout', 'clearTimeout'] })
    const seen = calls()
    const view = render(<Harness empty={false} calls={seen} />)
    act(() => {
      vi.advanceTimersByTime(2000)
    })
    const send = screen.getByRole('button', { name: 'Send' })
    fireEvent.pointerDown(send, POINTER)
    act(() => {
      vi.advanceTimersByTime(LONG_PRESS_MS + 1)
    })
    view.rerender(<Harness empty calls={seen} />)
    act(() => {
      vi.advanceTimersByTime(SETTLE_MS + 100)
    })
    const stop = screen.getByRole('button', { name: 'Stop' })
    fireEvent.pointerUp(stop, POINTER)
    fireEvent.click(stop, { detail: 1 })
    expect(seen.stopped).toEqual([])
    expect(seen.sent).toEqual([])
  })
})

describe('the sheet of the ways to send', () => {
  it('opens at the release of a long press, not while the finger is down, and sends nothing', () => {
    vi.useFakeTimers({ toFake: ['performance', 'setTimeout', 'clearTimeout'] })
    const seen = calls()
    render(<Harness empty={false} calls={seen} />)
    const send = screen.getByRole('button', { name: 'Send' })
    fireEvent.pointerDown(send, POINTER)
    act(() => {
      vi.advanceTimersByTime(LONG_PRESS_MS + 1)
    })
    expect(screen.queryByRole('dialog')).toBeNull()
    expect(seen.left).toEqual([])
    fireEvent.pointerUp(send, POINTER)
    expect(seen.left).toEqual(['left'])
    expect(screen.getByRole('dialog', { name: 'More ways to send' })).toBeInTheDocument()
    fireEvent.click(send, { detail: 1 })
    expect(seen.sent).toEqual([])
  })

  it('has an item commit only on a press that began on that item', async () => {
    const seen = calls()
    render(<Harness empty={false} calls={seen} />)
    fireEvent.click(screen.getByRole('button', { name: 'More ways to send' }))
    expect(seen.left).toEqual(['left'])
    const steer = await screen.findByRole('button', { name: 'Steer' })
    // A click that follows a press that began elsewhere (before the sheet stood) is no commit of this item.
    fireEvent.click(steer, { detail: 1 })
    expect(seen.steered).toEqual([])
    tap(steer)
    expect(seen.steered).toEqual(['steer'])
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'More ways to send' })).toBeNull()
    })
  })
})

describe('the sheet of the attach choices', () => {
  function Attach({
    left,
    session = 'main',
    drawn = true
  }: {
    readonly left: string[]
    readonly session?: string
    readonly drawn?: boolean
  }): ReactNode {
    const line = useRef<HTMLParagraphElement | null>(null)
    return (
      <>
        <p ref={line} tabIndex={-1}>
          where the focus goes
        </p>
        <AttachControl
          session={session}
          drawn={drawn}
          disabled={false}
          target={44}
          leaveField={() => left.push('left')}
          onPress={() => undefined}
          focusWhenGone={() => line.current}
        >
          {(close, asked) => (
            <div role="group" aria-label="Add an attachment">
              <input type="file" data-testid="field" hidden />
              <span data-testid="asked">{asked}</span>
              <button type="button" onClick={close}>
                Pick done
              </button>
            </div>
          )}
        </AttachControl>
      </>
    )
  }

  it('opens only on a press of its control, takes the focus from the field and holds the file field in the page', () => {
    const left: string[] = []
    render(<Attach left={left} />)
    expect(screen.queryByTestId('field')).toBeNull()
    const toggle = screen.getByRole('button', { name: 'Attach a photo or file' })
    fireEvent.click(toggle)
    expect(left).toEqual(['left'])
    expect(screen.getByRole('dialog', { name: 'Attach a photo or file' })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Close' })).toHaveFocus()
    // A press inside the sheet that is no pick leaves it open, and its file field stays in the page.
    fireEvent.click(screen.getByTestId('field'))
    expect(screen.getByTestId('field')).toBeInTheDocument()
    expect(screen.getByRole('dialog', { name: 'Attach a photo or file' })).toHaveAttribute('data-open', 'true')
  })

  it('draws nothing where the screen offers no control and no sheet of its own is open', () => {
    render(<Attach left={[]} drawn={false} />)
    expect(screen.queryByRole('button', { name: 'Attach a photo or file' })).toBeNull()
  })

  it('stays drawn with its file field while its sheet is open where the screen stops offering it, and goes when the sheet is shut', async () => {
    const left: string[] = []
    const view = render(<Attach left={left} />)
    const toggle = screen.getByRole('button', { name: 'Attach a photo or file' })
    fireEvent.click(toggle)
    const field = screen.getByTestId('field')
    view.rerender(<Attach left={left} drawn={false} />)
    // The same control and the same file field stand, so a file that the picker returns has a place to arrive.
    expect(screen.getByRole('button', { name: 'Attach a photo or file' })).toBe(toggle)
    expect(toggle).toHaveAttribute('aria-expanded', 'true')
    expect(screen.getByTestId('field')).toBe(field)
    fireEvent.click(await screen.findByRole('button', { name: 'Pick done' }))
    await waitFor(() => {
      expect(screen.queryByRole('button', { name: 'Attach a photo or file' })).toBeNull()
    })
  })

  it('closes when the pick returns, and the focus goes to its control and not to the field', async () => {
    const left: string[] = []
    render(<Attach left={left} />)
    const toggle = screen.getByRole('button', { name: 'Attach a photo or file' })
    fireEvent.click(toggle)
    fireEvent.click(await screen.findByRole('button', { name: 'Pick done' }))
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull()
    })
    // The sheet gives the focus back as its close takes effect, which can come after its words are gone.
    await waitFor(() => {
      expect(toggle).toHaveFocus()
    })
  })

  it('is shut in the drawing that shows another session, and the focus does not go back to its control', async () => {
    const left: string[] = []
    const view = render(<Attach left={left} session="one" />)
    const toggle = screen.getByRole('button', { name: 'Attach a photo or file' })
    fireEvent.click(toggle)
    expect(toggle).toHaveAttribute('aria-expanded', 'true')

    view.rerender(<Attach left={left} session="two" />)
    // The same control stands, and it says at once that nothing is open.
    expect(screen.getByRole('button', { name: 'Attach a photo or file' })).toBe(toggle)
    expect(toggle).toHaveAttribute('aria-expanded', 'false')
    expect(screen.getByTestId('sheet')).toHaveAttribute('data-open', 'false')
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull()
    })
    // The sheet gives the focus back as its close takes effect, which can come after its words are gone.
    await waitFor(() => {
      expect(screen.getByText('where the focus goes')).toHaveFocus()
    })

    // It stays shut where the first session is shown again.
    view.rerender(<Attach left={left} session="one" />)
    expect(toggle).toHaveAttribute('aria-expanded', 'false')
    expect(screen.queryByRole('dialog')).toBeNull()
  })

  it('keeps the session that its sheet was opened for through a change of session, and takes the next opening', () => {
    const left: string[] = []
    const view = render(<Attach left={left} session="one" />)
    const toggle = screen.getByRole('button', { name: 'Attach a photo or file' })
    fireEvent.click(toggle)
    expect(screen.getByTestId('asked')).toHaveTextContent('one')
    view.rerender(<Attach left={left} session="two" />)
    expect(screen.getByTestId('asked')).toHaveTextContent('one')
    fireEvent.click(toggle)
    expect(screen.getByTestId('asked')).toHaveTextContent('two')
  })
})
