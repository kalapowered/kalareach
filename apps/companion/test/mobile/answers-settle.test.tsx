/**
 * The answers of the sheet's foot take a press only once they have stood still. The case holds the
 * clock in its hand (timers and `performance`, the clock that `CommitButton` hands its commit), so a
 * press can begin before the time has passed and another after it, and the answer sent is the pressed
 * one, once.
 */

import { act, cleanup, createEvent, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { useState, type ReactNode } from 'react'
import { afterEach, describe, expect, it, vi } from 'vitest'

import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import type { HostPort } from '../../src/host/port'
import { ANSWERS_SETTLE_MS, useSettling } from '../../src/mobile/needs-you/settle'
import { ApprovalRequests, type PinnedRequest } from '../../src/views/Approvals'

afterEach(() => {
  cleanup()
  vi.useRealTimers()
})

const SESSION_MAIN = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

/**
 * A parent that holds the first request that is listed and keeps a clock for its answers, whose list
 * of causes is the count of its own control, which starts the clock again.
 */
function Clocked({ children }: { readonly children: (pin: PinnedRequest) => ReactNode }): ReactNode {
  const [held, setHeld] = useState<string | null>(null)
  const [drawn, setDrawn] = useState(0)
  const clock = useSettling([drawn])
  const pin: PinnedRequest = {
    id: held,
    onListed: (ids) => {
      setHeld((now) => now ?? ids[0] ?? null)
    },
    locked: { has: () => false },
    lock: () => 1,
    unlock: () => undefined,
    refused: () => undefined,
    settled: () => undefined,
    followed: () => undefined,
    onAsker: () => undefined,
    foot: null,
    // The press test is the settle time alone here: the page has no layout to read.
    guard: { begin: (_control, began) => (clock.takes(began) ? {} : null), end: () => true },
    shown: () => undefined,
    fit: 'fits'
  }
  return (
    <div data-testid="clocked" data-settled={String(clock.settled)}>
      <button
        type="button"
        data-testid="draw-again"
        onClick={() => {
          setDrawn((count) => count + 1)
        }}
      >
        Draw again
      </button>
      {children(pin)}
    </div>
  )
}

/** Where the answers stand on a phone, which the stand-in page lacks. */
const AT = { clientX: 195, clientY: 782 }

function place(control: HTMLElement): void {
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
}

/** A complete tap of a pointer on the control. */
function tap(control: HTMLElement): void {
  fireEvent.pointerDown(control, { ...AT, button: 0, pointerId: 1 })
  fireEvent.pointerUp(control, { ...AT, button: 0, pointerId: 1 })
  fireEvent.click(control, { ...AT, detail: 1 })
}

/** What the answers draw: each one's identifier, look, words and whether it takes a press. */
function drawnNow(): string[] {
  return Array.from(document.querySelectorAll('[data-option]')).map(
    (each) =>
      `${each.getAttribute('data-option') ?? ''}|${each.getAttribute('data-emphasis') ?? ''}|${each.textContent}|${String(each.hasAttribute('disabled'))}`
  )
}

/** Lets what a press started run, with the clock in hand. */
async function flush(): Promise<void> {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(0)
  })
}

/** Draws the first request with every answer on, waits for the real clock to settle, takes the clock in hand and starts it again. */
async function drawnOnAClock(): Promise<{
  readonly sent: string[]
  readonly press: (name: string) => HTMLElement
}> {
  const { port, controls } = fakeHost()
  controls.reachAsPairedDevice()
  const sent: string[] = []
  const respond = port.approvalRespond.bind(port)
  const wrapped: HostPort = {
    ...port,
    approvalRespond: async (params) => {
      sent.push(params.option_id)
      return respond(params)
    }
  }
  render(
    <AppProvider port={wrapped}>
      <Clocked>{(pin) => <ApprovalRequests sessionId={SESSION_MAIN} pin={pin} />}</Clocked>
    </AppProvider>
  )
  const approval = await screen.findByTestId('approval')
  await waitFor(() => {
    for (const each of approval.querySelectorAll<HTMLButtonElement>('[data-option]')) expect(each).toBeEnabled()
  })
  // The real timer of the first clock has run out before the case takes the clock in hand.
  await waitFor(
    () => {
      expect(screen.getByTestId('clocked')).toHaveAttribute('data-settled', 'true')
    },
    { timeout: 3_000 }
  )
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'performance'] })
  act(() => {
    fireEvent.click(screen.getByTestId('draw-again'))
  })
  expect(screen.getByTestId('clocked')).toHaveAttribute('data-settled', 'false')
  return {
    sent,
    press: (name) => {
      const control = within(approval).getByRole('button', { name })
      place(control)
      return control
    }
  }
}

describe('the answers of an approval in the sheet', () => {
  it('sends nothing for a pointer press that begins inside the time, and the pressed answer once after it', async () => {
    const { sent, press } = await drawnOnAClock()
    const deny = press('Deny')
    const before = drawnNow()
    act(() => {
      vi.advanceTimersByTime(300)
    })
    tap(deny)
    await flush()
    act(() => {
      vi.advanceTimersByTime(ANSWERS_SETTLE_MS - 300 - 1)
    })
    tap(deny)
    await flush()
    expect(sent, 'a press that began 1 ms short of the time sends nothing').toEqual([])
    expect(drawnNow(), 'and changes nothing that is drawn').toEqual(before)
    act(() => {
      vi.advanceTimersByTime(1)
    })
    tap(deny)
    await flush()
    expect(sent, 'a press that began when the time had passed sends the pressed answer, once').toEqual(['denied'])
  })

  it('judges a key and an activation without a pointer by the same clock', async () => {
    const { sent, press } = await drawnOnAClock()
    const allow = press('Allow once')
    act(() => {
      vi.advanceTimersByTime(300)
    })
    // A key that goes down at 300 ms and up later answers nothing; nor does a click that no press led to.
    fireEvent.keyDown(allow, { key: 'Enter' })
    act(() => {
      vi.advanceTimersByTime(400)
    })
    fireEvent.keyUp(allow, { key: 'Enter' })
    await flush()
    expect(sent).toEqual([])
    // The time is counted from the start of the clock: the key went down inside it, the click comes after it.
    act(() => {
      vi.advanceTimersByTime(100)
    })
    fireEvent.click(allow, { detail: 0 })
    await flush()
    expect(sent, 'an activation that comes after the time sends the answer, once').toEqual(['approved'])
  })

  it('answers nothing to an activation without a pointer inside the time, and the answer once after it', async () => {
    const { sent, press } = await drawnOnAClock()
    const allow = press('Allow once')
    act(() => {
      vi.advanceTimersByTime(ANSWERS_SETTLE_MS - 1)
    })
    fireEvent.click(allow, { detail: 0 })
    await flush()
    expect(sent, 'a click that no press led to, 1 ms short of the time, sends nothing').toEqual([])
    act(() => {
      vi.advanceTimersByTime(1)
    })
    fireEvent.click(allow, { detail: 0 })
    await flush()
    expect(sent, 'the same activation when the time has passed sends the answer, once').toEqual(['approved'])
  })

  it('dates a press by the stamp of its event and not by the moment its handler ran', async () => {
    const { sent, press } = await drawnOnAClock()
    const deny = press('Deny')
    act(() => {
      vi.advanceTimersByTime(300)
    })
    // The press began at 300 ms; the page was held, so its handler runs after the time has passed.
    const began = performance.now()
    act(() => {
      vi.advanceTimersByTime(ANSWERS_SETTLE_MS)
    })
    for (const type of ['pointerDown', 'pointerUp'] as const) {
      const event = createEvent[type](deny, { ...AT, button: 0, pointerId: 1 })
      Object.defineProperty(event, 'timeStamp', { value: began })
      fireEvent(deny, event)
    }
    fireEvent.click(deny, { ...AT, detail: 1 })
    await flush()
    expect(sent, 'a press whose event began inside the time sends nothing, though its handler ran after it').toEqual([])
    tap(deny)
    await flush()
    expect(sent, 'a press that began after the time sends the answer, once').toEqual(['denied'])
  })
})
