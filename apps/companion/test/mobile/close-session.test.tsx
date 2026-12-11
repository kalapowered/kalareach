/**
 * Closing a session from the phone.
 *
 * The session's bar carries `Session actions` where this device may close a session. Its sheet holds
 * one action, `Close session`, which asks first; the close is one call made under the opening of the
 * session screen, and an applied one leads back to the list with a message in passing.
 */

import { useEffect, useLayoutEffect, type ReactNode } from 'react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'

import { AppProvider, useApp } from '../../src/app/state'
import { FakeHostError, fakeHost } from '../../src/host/fake'
import { CloseSession } from '../../src/mobile/session/CloseSession'

/** The session that an agent runs in, and the one that holds no agent. */
const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const SESSION_WITHOUT_AGENT = '8a7b6c50-22bb-4c3d-8e4f-000000000103'
const SHARE = '5d0e2a40-77aa-4b2c-9d3e-000000000901'
const OPENING = 'opening-one'
const UNANSWERED_MS = 20_000

/**
 * Lets the pop that a sheet asks for as it leaves arrive, before the next case begins. The history
 * drops a pop that is still on its way when an entry is pushed, and the sheets count the pops they
 * asked for: a case that opened a sheet straight after the one before it left one pop counted that
 * never arrived, and a later Back that the person makes was then taken for it and closed nothing.
 */
async function historySettled(): Promise<void> {
  await act(async () => {
    await new Promise<void>((resolve) => {
      const listening = new AbortController()
      // A case that left no sheet standing has no pop on its way: the wait ends by itself.
      const timer = setTimeout(() => {
        listening.abort()
        resolve()
      }, 50)
      window.addEventListener(
        'popstate',
        () => {
          clearTimeout(timer)
          resolve()
        },
        { once: true, signal: listening.signal }
      )
    })
  })
}

afterEach(async () => {
  cleanup()
  vi.restoreAllMocks()
  await historySettled()
})

type Host = ReturnType<typeof fakeHost>
type Port = Host['port']
type Closed = Awaited<ReturnType<Port['sessionClose']>>

/** Every message in passing that was said, in order, each time it was said. */
const spoken: string[] = []

/** The message in passing, as the application holds it, and the record of each one that was said. */
function Said(): ReactNode {
  const { toast } = useApp()
  useEffect(() => {
    const text = toast?.text
    if (text !== undefined) spoken.push(text)
  }, [toast])
  return <p data-testid="said">{toast?.text ?? ''}</p>
}

/** The session screen's opening, as the screen holds it and as the host stand-in does. */
function Opened({
  host,
  session,
  token,
  grantId
}: {
  readonly host: Host
  readonly session: string
  readonly token: string
  readonly grantId: string | null
}): ReactNode {
  const { openings } = useApp()
  useLayoutEffect(() => {
    void host.port.openSession({ sessionId: session, grantId, opening: token })
    openings.begin(session, token, grantId, Date.now())
    return () => {
      openings.end(session, token)
    }
  }, [host, openings, session, token, grantId])
  return null
}

/** Two controls that stand for the person leaving the session and for the screen opening it again. */
function Moves({ session }: { readonly session: string }): ReactNode {
  const { openings } = useApp()
  return (
    <>
      <button
        type="button"
        data-testid="leave"
        onClick={() => {
          openings.end(session, OPENING)
        }}
      />
      <button
        type="button"
        data-testid="reopen"
        onClick={() => {
          openings.begin(session, 'opening-two', null, Date.now())
        }}
      />
    </>
  )
}

/**
 * Draws the control with the host stand-in's port around it, under the opening a session screen
 * holds, and notes each close it makes with the opening it carries.
 */
function draw(
  given: {
    readonly holdsClose?: boolean
    readonly session?: string
    readonly close?: Port['sessionClose']
    /** Changes what the host answers to the read of the session that a close is made from. */
    readonly read?: Port['sessionRead']
    /** Changes what the host answers to the close. */
    readonly answer?: (done: Closed) => Closed
    /** Whether this device is a phone paired with the computer, which serves a close only on an opening. */
    readonly phone?: boolean
    readonly grantId?: string | null
    /** Whether the call that reaches the host leaves out the opening the control gave it. */
    readonly leavesOpeningOut?: boolean
  } = {}
): {
  readonly host: Host
  readonly closes: unknown[]
  readonly sent: (string | undefined)[]
  readonly onClosed: ReturnType<typeof vi.fn>
  /** Holds the next reads of the session, or the next close, until the returned function is called. */
  readonly hold: (which: 'read' | 'close') => () => void
} {
  spoken.length = 0
  const host = fakeHost()
  if (given.phone === true) host.controls.reachAsPhone()
  const session = given.session ?? SESSION
  const closes: unknown[] = []
  const sent: (string | undefined)[] = []
  const gates: { read: Promise<void> | null; close: Promise<void> | null } = { read: null, close: null }
  const onClosed = vi.fn()
  const port: Port = {
    ...host.port,
    sessionRead: async (params) => {
      if (gates.read !== null) await gates.read
      return (given.read ?? host.port.sessionRead)(params)
    },
    sessionClose: async (params, subject, opening) => {
      closes.push(params)
      sent.push(opening)
      if (gates.close !== null) await gates.close
      const done = await (given.close ?? host.port.sessionClose)(
        params,
        subject,
        given.leavesOpeningOut === true ? undefined : opening
      )
      return given.answer === undefined ? done : given.answer(done)
    }
  }
  render(
    <AppProvider port={port}>
      <Opened host={host} session={session} token={OPENING} grantId={given.grantId ?? null} />
      <CloseSession
        sessionId={session}
        holdsClose={given.holdsClose ?? true}
        target={44}
        onClosed={onClosed}
      />
      <Moves session={session} />
      <Said />
    </AppProvider>
  )
  const hold = (which: 'read' | 'close'): (() => void) => {
    let release: () => void = () => undefined
    gates[which] = new Promise<void>((resolve) => {
      release = resolve
    })
    return release
  }
  return { host, closes, sent, onClosed, hold }
}

/**
 * Takes the timer that bounds a close's wait, so that a case runs it when it chooses and no other
 * timer is held back. Another part of the screen may arm a timer of the same length, so a case notes
 * `armed()` before the press and fires the timer at that place, which the press armed.
 */
function bounded(): { readonly fire: (index?: number) => void; readonly armed: () => number } {
  const real = globalThis.setTimeout
  const waiting: (() => void)[] = []
  vi.spyOn(globalThis, 'setTimeout').mockImplementation(((
    callback: () => void,
    delay?: number,
    ...rest: unknown[]
  ) => {
    if (delay === UNANSWERED_MS) {
      waiting.push(callback)
      return 0
    }
    return real.call(globalThis, callback, delay, ...rest)
  }) as unknown as typeof setTimeout)
  return {
    fire: (index = 0) => {
      act(() => {
        waiting.splice(index, 1)[0]?.()
      })
    },
    armed: () => waiting.length
  }
}

/** Opens the sheet of actions and presses its action, which asks. */
async function ask(): Promise<void> {
  fireEvent.click(screen.getByRole('button', { name: 'Session actions' }))
  fireEvent.click(await screen.findByRole('button', { name: 'Close session' }))
  await screen.findByText('Close this session?')
}

/** What the question says, once the pairing and the session it names have been read. */
const WORDS = (): string => screen.getByTestId('close-session-words').textContent ?? ''

describe('the control for a session’s actions', () => {
  it('is not there where this device does not hold the right to close a session', () => {
    draw({ holdsClose: false })
    expect(screen.queryByRole('button', { name: 'Session actions' })).toBeNull()
  })

  it('is not drawn under a share: a close waits for a read of the session that goes on the opening', async () => {
    const { closes } = draw({ grantId: SHARE })
    await waitFor(() => {
      expect(screen.queryByRole('button', { name: 'Session actions' })).toBeNull()
    })
    expect(closes).toHaveLength(0)
  })

  it('opens a sheet with one action, Close session, in the destructive tone', async () => {
    draw()
    fireEvent.click(screen.getByRole('button', { name: 'Session actions' }))
    const action = await screen.findByRole('button', { name: 'Close session' })
    expect(action.className).toContain('btn-danger')
    // The one action is the only control that is not the sheet's own dismissal.
    expect(screen.queryByRole('button', { name: 'Cancel' })).toBeNull()
    expect(screen.getAllByRole('button', { name: 'Close session' })).toHaveLength(1)
  })
})

describe('the question closing asks', () => {
  it('asks first, naming the computer and the agent that stops, and calls nothing until it is told to', async () => {
    // A phone is paired with a computer, and the computer in use is the one the question names.
    const { host, closes } = draw({ phone: true })
    const view = await host.port.pairingView()
    const computer = view.hosts.find((each) => each.in_use)?.name
    expect(computer).toBeTruthy()
    await ask()
    await waitFor(() => {
      expect(WORDS()).toBe(`Its terminal on ${computer ?? ''} ends. Claude Code stops, and its work ends.`)
    })
    expect(screen.getByRole('button', { name: 'Close session' }).className).toContain('btn-danger')
    expect(screen.getByRole('button', { name: 'Cancel' })).toBeTruthy()
    expect(closes).toHaveLength(0)
  })

  it('says a program stops where no agent is bound to the session', async () => {
    const { host } = draw({ session: SESSION_WITHOUT_AGENT, phone: true })
    const view = await host.port.pairingView()
    const computer = view.hosts.find((each) => each.in_use)?.name
    expect(computer).toBeTruthy()
    await ask()
    await waitFor(() => {
      expect(WORDS()).toBe(`Its terminal on ${computer ?? ''} ends. A program that runs in it stops.`)
    })
  })

  it('puts the focus on Cancel as the question takes the place of the control that was pressed', async () => {
    draw()
    await ask()
    await waitFor(() => {
      expect(document.activeElement).toBe(screen.getByRole('button', { name: 'Cancel' }))
    })
  })
})

describe('closing a session', () => {
  it('makes one close call under the screen’s opening, leads back and says the session’s number', async () => {
    const { host, closes, sent, onClosed } = draw()
    const read = await host.port.sessionRead({ session_id: SESSION })
    await ask()
    const confirm = screen.getByTestId('close-session-confirm')
    // A second press before the host has answered does nothing.
    act(() => {
      confirm.click()
      confirm.click()
    })
    await waitFor(() => {
      expect(onClosed).toHaveBeenCalledTimes(1)
    })
    expect(closes).toEqual([{ session_id: SESSION }])
    expect(sent).toEqual([OPENING])
    expect(screen.getByTestId('said').textContent).toBe(`Session ${read.session.display_number} closed.`)
  })

  it('closes over a computer that serves a close only under the screen’s opening', async () => {
    const { host, sent, onClosed } = draw({ phone: true })
    await ask()
    fireEvent.click(screen.getByTestId('close-session-confirm'))
    await waitFor(() => {
      expect(onClosed).toHaveBeenCalledTimes(1)
    })
    expect(sent).toEqual([OPENING])
    expect(host.controls.standings.carried.filter((each) => each.command === 'sessionClose')).toEqual([
      { command: 'sessionClose', sessionId: SESSION, opening: OPENING }
    ])
  })

  it('is refused over a paired computer when it names no opening, as the native side refuses it', async () => {
    // The close leaves its opening out, as the control did before it named one.
    const { onClosed } = draw({ phone: true, leavesOpeningOut: true })
    await ask()
    fireEvent.click(screen.getByTestId('close-session-confirm'))
    const reason = await screen.findByTestId('close-session-refusal')
    expect(reason.textContent).toContain("this is asked from the session's own screen")
    expect(onClosed).not.toHaveBeenCalled()
  })

  it('is served over the computer’s own screen with no opening, which is how the stand-in tells the two apart', async () => {
    const owner = fakeHost()
    const read = await owner.port.sessionRead({ session_id: SESSION })
    const subject = { sessionId: SESSION, sessionEpoch: read.session.session_epoch }
    const served = await owner.port.sessionClose({ session_id: SESSION }, subject)
    expect(served.receipt?.state).toBe('applied')
    const phone = fakeHost()
    phone.controls.reachAsPhone()
    const refusal = await Promise.resolve()
      .then(() => phone.port.sessionClose({ session_id: SESSION }, subject))
      .then(
        () => null,
        (failure: unknown) => failure
      )
    expect(refusal).toMatchObject({ code: 'INVALID_ARGUMENT' })
  })

  it('calls nothing when it is cancelled', async () => {
    const { closes, onClosed } = draw()
    await ask()
    fireEvent.click(within(screen.getByRole('dialog')).getByRole('button', { name: 'Cancel' }))
    // The sheet leaves with its motion, which the cases wait for as the other sheets' do.
    await waitFor(
      () => {
        expect(screen.queryByText('Close this session?')).toBeNull()
      },
      { timeout: 3000 }
    )
    expect(closes).toHaveLength(0)
    expect(onClosed).not.toHaveBeenCalled()
    expect(screen.getByTestId('said').textContent).toBe('')
  })
})

describe('when the host does not apply the close', () => {
  it('says the host’s reason in the sheet, which stays, when the host refuses', async () => {
    const { closes, onClosed } = draw({
      close: () =>
        Promise.reject(new FakeHostError('PERMISSION_DENIED', 'This device may not close that session.', 'refused').toPayload())
    })
    await ask()
    fireEvent.click(screen.getByTestId('close-session-confirm'))
    const reason = await screen.findByTestId('close-session-refusal')
    expect(reason.textContent).toContain('This device may not close that session.')
    expect(closes).toHaveLength(1)
    expect(onClosed).not.toHaveBeenCalled()
    expect(screen.getByText('Close this session?')).toBeTruthy()
  })

  /** The host's refusal as the boundary makes it, with a word of what the person can do about it. */
  const refusal = (): Promise<never> =>
    Promise.reject(
      new FakeHostError('PERMISSION_DENIED', 'This device may not close that session.', 'refused', 'pair_again').toPayload()
    )

  it('says what the person can do after the host’s words, in the sheet', async () => {
    const { closes } = draw({ close: refusal })
    await ask()
    fireEvent.click(screen.getByTestId('close-session-confirm'))
    const reason = await screen.findByTestId('close-session-refusal')
    expect(reason.textContent).toBe('This device may not close that session. Pair this device with the host again.')
    expect(closes).toHaveLength(1)
  })

  it('says the host’s words alone, without what the person can do, in passing where the screen was left', async () => {
    const { hold, closes } = draw({ close: refusal })
    await ask()
    const release = hold('close')
    fireEvent.click(screen.getByTestId('close-session-confirm'))
    await waitFor(() => {
      expect(closes).toHaveLength(1)
    })
    fireEvent.click(screen.getByTestId('leave'))
    release()
    await waitFor(() => {
      expect(screen.getByTestId('said').textContent).toBe('This device may not close that session.')
    })
    expect(spoken).toEqual(['This device may not close that session.'])
  })

  it('says the reason in the receipt of a refused close, with one way on', async () => {
    const { onClosed } = draw({
      answer: (done) =>
        ({
          ...done,
          receipt: {
            ...done.receipt,
            state: 'refused',
            error: { code: 'PERMISSION_DENIED', message: 'a share holds this session' }
          }
        }) as unknown as Closed
    })
    await ask()
    fireEvent.click(screen.getByTestId('close-session-confirm'))
    const reason = await screen.findByTestId('close-session-refusal')
    expect(reason.textContent).toBe('A share holds this session. Cancel keeps the session.')
    expect(onClosed).not.toHaveBeenCalled()
    expect(screen.getByText('Close this session?')).toBeTruthy()
  })

  it('says the host’s own words, and one way on, where its receipt gives no reason', async () => {
    draw({
      answer: (done) =>
        ({ ...done, receipt: { ...done.receipt, state: 'refused', error: null } }) as unknown as Closed
    })
    await ask()
    fireEvent.click(screen.getByTestId('close-session-confirm'))
    const reason = await screen.findByTestId('close-session-refusal')
    expect(reason.textContent).toBe('The host refused that. Cancel keeps the session.')
  })
})

describe('a close that is on its way', () => {
  it('holds the sheet: neither its dismissal, the escape key nor Cancel takes it away', async () => {
    const { hold, onClosed } = draw()
    await ask()
    const release = hold('close')
    fireEvent.click(screen.getByTestId('close-session-confirm'))
    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Cancel' }).hasAttribute('disabled')).toBe(true)
    })
    fireEvent.keyDown(document, { key: 'Escape' })
    fireEvent.click(screen.getByRole('button', { name: 'Dismiss the question' }))
    // Longer than the sheet's own leaving takes.
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 500))
    })
    expect(screen.getByText('Close this session?')).toBeTruthy()
    expect(onClosed).not.toHaveBeenCalled()
    // The answer comes, and the sheet is held no longer.
    release()
    await waitFor(() => {
      expect(onClosed).toHaveBeenCalledTimes(1)
    })
  })

  it('starts afresh when the screen opens the session again', async () => {
    draw()
    await ask()
    act(() => {
      fireEvent.click(screen.getByTestId('reopen'))
    })
    expect(screen.queryByRole('dialog')).toBeNull()
    fireEvent.click(screen.getByRole('button', { name: 'Session actions' }))
    // The list of actions, and not the question that the earlier opening asked.
    expect(await screen.findByRole('button', { name: 'Close session' })).toBeTruthy()
    expect(screen.queryByText('Close this session?')).toBeNull()
  })

  it('sends nothing, says so once and leads nowhere where the screen is left while the session is read', async () => {
    const { hold, closes, onClosed } = draw()
    await ask()
    const release = hold('read')
    fireEvent.click(screen.getByTestId('close-session-confirm'))
    fireEvent.click(screen.getByTestId('leave'))
    release()
    await waitFor(() => {
      expect(screen.getByTestId('said').textContent).toBe('Not closed. The screen was left.')
    })
    // Every message that was said, not only the last: this one was said once.
    expect(spoken).toEqual(['Not closed. The screen was left.'])
    expect(closes).toHaveLength(0)
    expect(onClosed).not.toHaveBeenCalled()
  })

  it('says it was closed, once, and leads nowhere where the screen is left before the host answers', async () => {
    const { host, hold, closes, onClosed } = draw()
    const read = await host.port.sessionRead({ session_id: SESSION })
    await ask()
    const release = hold('close')
    fireEvent.click(screen.getByTestId('close-session-confirm'))
    await waitFor(() => {
      expect(closes).toHaveLength(1)
    })
    fireEvent.click(screen.getByTestId('leave'))
    release()
    await waitFor(() => {
      expect(screen.getByTestId('said').textContent).toBe(`Session ${read.session.display_number} closed.`)
    })
    expect(spoken).toEqual([`Session ${read.session.display_number} closed.`])
    expect(onClosed).not.toHaveBeenCalled()
  })

  it('says why it was refused, once, and leads nowhere where the screen is left before the host answers', async () => {
    const { hold, closes, onClosed } = draw({
      answer: (done) =>
        ({
          ...done,
          receipt: {
            ...done.receipt,
            state: 'refused',
            error: { code: 'PERMISSION_DENIED', message: 'a share holds this session' }
          }
        }) as unknown as Closed
    })
    await ask()
    const release = hold('close')
    fireEvent.click(screen.getByTestId('close-session-confirm'))
    await waitFor(() => {
      expect(closes).toHaveLength(1)
    })
    fireEvent.click(screen.getByTestId('leave'))
    release()
    // A message in passing holds the reason alone: the question's own controls are not there to point at.
    await waitFor(() => {
      expect(screen.getByTestId('said').textContent).toBe('A share holds this session.')
    })
    expect(spoken).toEqual(['A share holds this session.'])
    expect(onClosed).not.toHaveBeenCalled()
  })
})

describe('a close that is never answered', () => {
  it('is unknown after twenty seconds: the sheet goes, one message says so, and nothing is sent again', async () => {
    const wait = bounded()
    const { hold, closes, onClosed } = draw()
    await ask()
    const release = hold('close')
    const before = wait.armed()
    fireEvent.click(screen.getByTestId('close-session-confirm'))
    expect(wait.armed() - before, 'the press arms one time limit').toBe(1)
    await waitFor(() => {
      expect(closes).toHaveLength(1)
    })
    wait.fire(before)
    await waitFor(
      () => {
        expect(screen.queryByText('Close this session?')).toBeNull()
      },
      { timeout: 3000 }
    )
    expect(screen.getByTestId('said').textContent).toBe(
      'Not known if the session closed. The list of sessions shows it.'
    )
    expect(closes).toHaveLength(1)
    // An answer that comes late changes nothing: it is not said again, and it leads nowhere.
    release()
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 100))
    })
    expect(screen.getByTestId('said').textContent).toBe(
      'Not known if the session closed. The list of sessions shows it.'
    )
    expect(spoken).toEqual(['Not known if the session closed. The list of sessions shows it.'])
    expect(onClosed).not.toHaveBeenCalled()
    expect(closes).toHaveLength(1)
  })

  it('sends nothing where it is the read of the session that is never answered', async () => {
    const wait = bounded()
    const { hold, closes, onClosed } = draw()
    await ask()
    const release = hold('read')
    const before = wait.armed()
    fireEvent.click(screen.getByTestId('close-session-confirm'))
    expect(wait.armed() - before, 'the press arms one time limit').toBe(1)
    wait.fire(before)
    const reason = await screen.findByTestId('close-session-refusal')
    expect(reason.textContent).toBe('Not closed. Try again.')
    // The read answers late: nothing is sent, and the sheet is open to a press again.
    release()
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 100))
    })
    expect(closes).toHaveLength(0)
    expect(onClosed).not.toHaveBeenCalled()
    expect(screen.getByTestId('close-session-confirm').hasAttribute('disabled')).toBe(false)
  })

  it('is no wait at all for a close the host answers: the time limit finds the press ended and says nothing', async () => {
    const wait = bounded()
    const { onClosed } = draw()
    await ask()
    const before = wait.armed()
    fireEvent.click(screen.getByTestId('close-session-confirm'))
    await waitFor(() => {
      expect(onClosed).toHaveBeenCalledTimes(1)
    })
    // The first timer held after the press is the press's own (a message in passing may hold one too).
    expect(wait.armed()).toBeGreaterThan(before)
    wait.fire(before)
    expect(screen.getByTestId('said').textContent).toMatch(/^Session \d+ closed\.$/)
    expect(onClosed).toHaveBeenCalledTimes(1)
  })
})

/** A pointer event at a height, with the time it happened, so a gesture means the same on every machine. */
function gesture(type: string, clientY: number, timeStamp: number): PointerEvent {
  const event = new PointerEvent(type, { bubbles: true, clientY })
  Object.defineProperty(event, 'timeStamp', { value: timeStamp })
  return event
}

describe('the sheet while a close is on its way', () => {
  it('has a disabled cross and no drag that moves it', async () => {
    const { hold, onClosed } = draw()
    await ask()
    const sheet = screen.getByTestId('sheet')
    await waitFor(() => {
      expect(sheet).toHaveAttribute('data-presentation', 'here')
    })
    const release = hold('close')
    fireEvent.click(screen.getByTestId('close-session-confirm'))
    const cross = screen.getByRole('button', { name: 'Dismiss the question' })
    await waitFor(() => {
      expect(cross).toBeDisabled()
    })

    const grip = screen.getByTestId('sheet-grip')
    act(() => {
      grip.dispatchEvent(gesture('pointerdown', 200, 1_000))
    })
    act(() => {
      grip.dispatchEvent(gesture('pointermove', 380, 1_016))
    })
    expect(sheet.style.transform).toBe('translate3d(0, 0px, 0)')
    act(() => {
      grip.dispatchEvent(gesture('pointerup', 380, 1_032))
    })
    expect(sheet).toHaveAttribute('data-open', 'true')
    expect(onClosed).not.toHaveBeenCalled()

    // The answer comes, and the close is made.
    release()
    await waitFor(() => {
      expect(onClosed).toHaveBeenCalledTimes(1)
    })
  })
})

describe('the platform’s back, with the sheet of actions open', () => {
  it('closes the sheet, and the session and its control stay', async () => {
    const { onClosed } = draw()
    fireEvent.click(screen.getByRole('button', { name: 'Session actions' }))
    const sheet = await screen.findByRole('dialog', { name: 'Session actions' })
    await waitFor(() => {
      expect(sheet).toHaveAttribute('data-presentation', 'here')
    })
    act(() => {
      window.history.back()
    })
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Session actions' })).toBeNull()
    })
    expect(onClosed).not.toHaveBeenCalled()
    expect(screen.getByRole('button', { name: 'Session actions' })).toBeInTheDocument()
  })

  it('closes the sheet on a Back while a close is on its way, and says that it was closed once, in passing', async () => {
    const { host, hold, closes, onClosed } = draw()
    const read = await host.port.sessionRead({ session_id: SESSION })
    await ask()
    const sheet = screen.getByTestId('sheet')
    await waitFor(() => {
      expect(sheet).toHaveAttribute('data-presentation', 'here')
    })
    const release = hold('close')
    fireEvent.click(screen.getByTestId('close-session-confirm'))
    await waitFor(() => {
      expect(closes).toHaveLength(1)
    })
    act(() => {
      window.history.back()
    })
    await waitFor(() => {
      expect(sheet).toHaveAttribute('data-open', 'false')
    })
    release()
    await waitFor(() => {
      expect(screen.getByTestId('said').textContent).toBe(`Session ${read.session.display_number} closed.`)
    })
    expect(spoken).toEqual([`Session ${read.session.display_number} closed.`])
    expect(closes).toHaveLength(1)
    expect(onClosed).toHaveBeenCalledTimes(1)
  })

  it('says a refusal once, in passing and with the reason alone, where a Back closed the sheet while the close was out', async () => {
    const { hold, closes, onClosed } = draw({
      answer: (done) =>
        ({
          ...done,
          receipt: {
            ...done.receipt,
            state: 'refused',
            error: { code: 'PERMISSION_DENIED', message: 'a share holds this session' }
          }
        }) as unknown as Closed
    })
    await ask()
    const sheet = screen.getByTestId('sheet')
    await waitFor(() => {
      expect(sheet).toHaveAttribute('data-presentation', 'here')
    })
    const release = hold('close')
    fireEvent.click(screen.getByTestId('close-session-confirm'))
    await waitFor(() => {
      expect(closes).toHaveLength(1)
    })
    act(() => {
      window.history.back()
    })
    await waitFor(() => {
      expect(sheet).toHaveAttribute('data-open', 'false')
    })
    release()
    await waitFor(() => {
      expect(screen.getByTestId('said').textContent).toBe('A share holds this session.')
    })
    expect(spoken).toEqual(['A share holds this session.'])
    expect(closes).toHaveLength(1)
    expect(onClosed).not.toHaveBeenCalled()
  })

  it('takes its entry away when its cross closes it, so that no stray entry stays', async () => {
    const before: unknown = window.history.state
    draw()
    fireEvent.click(screen.getByRole('button', { name: 'Session actions' }))
    const sheet = await screen.findByRole('dialog', { name: 'Session actions' })
    await waitFor(() => {
      expect(sheet).toHaveAttribute('data-presentation', 'here')
    })
    expect(window.history.state).toEqual({ kr: 'sheet' })
    fireEvent.click(within(sheet).getByRole('button', { name: 'Dismiss the actions' }))
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Session actions' })).toBeNull()
    })
    await waitFor(() => {
      expect(window.history.state).toEqual(before)
    })
  })
})

describe('the question, while its sheet leaves', () => {
  it('makes no close request where its own control is pressed after Cancel', async () => {
    const { closes } = draw()
    await ask()
    const sheet = screen.getByTestId('sheet')
    const confirm = screen.getByTestId('close-session-confirm')
    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }))
    await waitFor(() => {
      expect(sheet).toHaveAttribute('data-open', 'false')
    })
    // The sheet stands while it leaves, with the question's control in it: a press is no request.
    fireEvent.click(confirm)
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 30))
    })
    expect(closes).toHaveLength(0)
  })
})

describe('a close that left and of which nobody knows what became', () => {
  const UNKNOWN = 'Not known if the session closed. The list of sessions shows it.'

  it('goes the one way where the answer settles nothing: the sheet goes, one message, nothing sent again', async () => {
    const { closes, onClosed } = draw({
      answer: () => ({ receipt: null, value: null, action_id: null })
    })
    await ask()
    fireEvent.click(screen.getByTestId('close-session-confirm'))
    await waitFor(() => {
      expect(screen.getByTestId('sheet')).toHaveAttribute('data-open', 'false')
    })
    expect(spoken).toEqual([UNKNOWN])
    expect(screen.queryByTestId('close-session-refusal')).toBeNull()
    expect(closes).toHaveLength(1)
    expect(onClosed).not.toHaveBeenCalled()
  })

  it('goes the same way where the wait fails after the request left', async () => {
    const { closes, onClosed } = draw({ close: () => Promise.reject(new Error('the link broke')) })
    await ask()
    fireEvent.click(screen.getByTestId('close-session-confirm'))
    await waitFor(() => {
      expect(screen.getByTestId('sheet')).toHaveAttribute('data-open', 'false')
    })
    expect(spoken).toEqual([UNKNOWN])
    expect(screen.queryByTestId('close-session-refusal')).toBeNull()
    expect(closes).toHaveLength(1)
    expect(onClosed).not.toHaveBeenCalled()
  })

  it('goes the same way where a failure that has the host’s shape but did not come through the boundary follows the request', async () => {
    const { closes, onClosed } = draw({
      close: () => Promise.reject({ code: 'PERMISSION_DENIED', message: 'This device may not close that session.' })
    })
    await ask()
    fireEvent.click(screen.getByTestId('close-session-confirm'))
    await waitFor(() => {
      expect(screen.getByTestId('sheet')).toHaveAttribute('data-open', 'false')
    })
    expect(spoken).toEqual([UNKNOWN])
    expect(screen.queryByTestId('close-session-refusal')).toBeNull()
    expect(closes).toHaveLength(1)
    expect(onClosed).not.toHaveBeenCalled()
  })

  it('goes the same way where a failure that came through the boundary says the outcome is unknown', async () => {
    const { closes, onClosed } = draw({
      close: () =>
        Promise.reject(
          new FakeHostError('OUTCOME_UNKNOWN', 'The host could not establish what became of it.', 'unknown').toPayload()
        )
    })
    await ask()
    fireEvent.click(screen.getByTestId('close-session-confirm'))
    await waitFor(() => {
      expect(screen.getByTestId('sheet')).toHaveAttribute('data-open', 'false')
    })
    expect(spoken).toEqual([UNKNOWN])
    expect(screen.queryByTestId('close-session-refusal')).toBeNull()
    expect(closes).toHaveLength(1)
    expect(onClosed).not.toHaveBeenCalled()
  })

  for (const state of ['received', 'accepted', 'dispatching'] as const) {
    it(`goes the same way where the receipt is still on its way (${state}): nothing is offered again`, async () => {
      const { closes, onClosed } = draw({
        answer: (done) => ({ ...done, receipt: { ...done.receipt, state } }) as unknown as Closed
      })
      await ask()
      fireEvent.click(screen.getByTestId('close-session-confirm'))
      await waitFor(() => {
        expect(screen.getByTestId('sheet')).toHaveAttribute('data-open', 'false')
      })
      expect(spoken).toEqual([UNKNOWN])
      expect(screen.queryByTestId('close-session-refusal')).toBeNull()
      expect(closes).toHaveLength(1)
      expect(onClosed).not.toHaveBeenCalled()
    })
  }

  it('offers the close again after a refusal that came through the boundary, and that is a refusal, not an unknown outcome', async () => {
    const { closes } = draw({
      close: () =>
        Promise.reject(new FakeHostError('PERMISSION_DENIED', 'This device may not close that session.', 'refused').toPayload())
    })
    await ask()
    fireEvent.click(screen.getByTestId('close-session-confirm'))
    await screen.findByTestId('close-session-refusal')
    expect(spoken).toEqual([])
    expect(screen.getByTestId('sheet')).toHaveAttribute('data-open', 'true')
    expect(screen.getByTestId('close-session-confirm')).toBeEnabled()
    fireEvent.click(screen.getByTestId('close-session-confirm'))
    await waitFor(() => {
      expect(closes).toHaveLength(2)
    })
  })

  it('offers the close again after a failure that came through the boundary and says that nothing was sent', async () => {
    const { closes, onClosed } = draw({
      close: () =>
        Promise.reject(
          new FakeHostError('NOT_REACHABLE', 'This phone cannot reach the computer.', 'not_sent').toPayload()
        )
    })
    await ask()
    fireEvent.click(screen.getByTestId('close-session-confirm'))
    await screen.findByTestId('close-session-refusal')
    expect(spoken).toEqual([])
    expect(screen.getByTestId('sheet')).toHaveAttribute('data-open', 'true')
    expect(screen.getByTestId('close-session-confirm')).toBeEnabled()
    fireEvent.click(screen.getByTestId('close-session-confirm'))
    await waitFor(() => {
      expect(closes).toHaveLength(2)
    })
    expect(onClosed).not.toHaveBeenCalled()
  })

  it('has sent nothing where the failure comes before the call: the sheet stays with its reason and the close is offered again', async () => {
    // A read of the session with no session in it: the subject of the close cannot be made.
    const { closes, onClosed } = draw({ read: () => Promise.resolve({} as never) })
    await ask()
    fireEvent.click(screen.getByTestId('close-session-confirm'))
    await screen.findByTestId('close-session-refusal')
    expect(closes).toHaveLength(0)
    expect(spoken).toEqual([])
    expect(screen.getByTestId('sheet')).toHaveAttribute('data-open', 'true')
    expect(screen.getByTestId('close-session-confirm')).toBeEnabled()
    expect(onClosed).not.toHaveBeenCalled()
  })
})

// A close is one of two named exceptions to "not offered again after unknown": the computer refuses
// a second close of a closed session, and each press is a request of its own.
describe('a second close, after a first that ended as each of the three values', () => {
  const SESSION_ENDED = 'This session has ended.'

  // One code and three values: only the member of the first failure changes. The sheet stays with
  // its reason after a refusal and after a request that never left, and goes after one of unknown
  // outcome, which says where the outcome shows; every case then presses the close again.
  it.each([
    ['refused', 'stays'],
    ['not_sent', 'stays'],
    ['unknown', 'goes']
  ] as const)(
    'goes out, and the computer’s refusal of it is told as a refusal, after a first that ended as %s',
    async (outcome, sheet) => {
      let presses = 0
      const { closes, onClosed } = draw({
        close: () => {
          presses += 1
          return Promise.reject(
            presses === 1
              ? new FakeHostError('UNAVAILABLE', 'The host went away.', outcome).toPayload()
              : new FakeHostError('SESSION_CLOSED', SESSION_ENDED, 'refused').toPayload()
          )
        }
      })
      await ask()
      fireEvent.click(screen.getByTestId('close-session-confirm'))
      if (sheet === 'goes') {
        await waitFor(
          () => {
            expect(screen.queryByText('Close this session?')).toBeNull()
          },
          { timeout: 3000 }
        )
        expect(spoken).toEqual(['Not known if the session closed. The list of sessions shows it.'])
        // The words never ask for the close again; the control stays, and the actions open to it.
        expect(spoken.join(' ')).not.toMatch(/again/i)
        await ask()
      } else {
        await screen.findByTestId('close-session-refusal')
        expect(spoken).toEqual([])
      }
      expect(closes).toHaveLength(1)

      fireEvent.click(screen.getByTestId('close-session-confirm'))
      await waitFor(() => {
        expect(closes).toHaveLength(2)
      })
      await waitFor(() => {
        expect(screen.getByTestId('close-session-refusal')).toHaveTextContent(SESSION_ENDED)
      })
      expect(screen.getByTestId('close-session-refusal').textContent).not.toMatch(/Not known/)
      expect(onClosed).not.toHaveBeenCalled()
    }
  )

  // The answer form of the same: the host's answer carries only an action's identifier.
  it('goes out, and the computer’s refusal of it is told as a refusal, after a first whose answer said nothing', async () => {
    let answers = 0
    const { closes, onClosed } = draw({
      answer: (done) => {
        answers += 1
        if (answers === 1) {
          return { receipt: null, value: null, action_id: 'c2000000-0000-4000-8000-000000000001' }
        }
        return {
          ...done,
          receipt: {
            ...done.receipt,
            state: 'refused',
            error: { code: 'SESSION_CLOSED', message: 'this session has ended' }
          }
        } as unknown as Closed
      }
    })
    await ask()
    fireEvent.click(screen.getByTestId('close-session-confirm'))
    await waitFor(
      () => {
        expect(screen.queryByText('Close this session?')).toBeNull()
      },
      { timeout: 3000 }
    )
    expect(spoken).toEqual(['Not known if the session closed. The list of sessions shows it.'])
    expect(spoken.join(' ')).not.toMatch(/again/i)
    await ask()
    fireEvent.click(screen.getByTestId('close-session-confirm'))
    await waitFor(() => {
      expect(closes).toHaveLength(2)
    })
    await waitFor(() => {
      expect(screen.getByTestId('close-session-refusal')).toHaveTextContent(SESSION_ENDED)
    })
    expect(onClosed).not.toHaveBeenCalled()
  })
})
