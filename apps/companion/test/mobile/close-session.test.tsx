/**
 * Closing a session from the phone.
 *
 * The session's bar carries `Session actions` where this device may close a session. Its sheet holds
 * one action, `Close session`, which asks first; the close is one call made under the opening of the
 * session screen, and an applied one leads where Back leads (the place the session was opened from, or
 * Sessions) with a message in passing.
 */

import { useLayoutEffect, type ReactNode } from 'react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'

import { AppProvider, useApp } from '../../src/app/state'
import { BackStackProvider } from '../../src/components/back-stack'
import { FakeHostError, fakeHost } from '../../src/host/fake'
import { CloseSession } from '../../src/mobile/session/CloseSession'

/** The session that an agent runs in, and the one that holds no agent. */
const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const SESSION_WITHOUT_AGENT = '8a7b6c50-22bb-4c3d-8e4f-000000000103'
const SHARE = '5d0e2a40-77aa-4b2c-9d3e-000000000901'
const OPENING = 'opening-one'
const UNANSWERED_MS = 20_000
/** What is said where nobody knows whether a close was done. */
const UNKNOWN = 'Not known whether the session closed. The list shows it.'

afterEach(() => {
  cleanup()
  vi.restoreAllMocks()
})

type Host = ReturnType<typeof fakeHost>
type Port = Host['port']
type Closed = Awaited<ReturnType<Port['sessionClose']>>

/** Every message in passing that was said, in order: one entry for each call of `say`. */
const spoken = vi.hoisted((): string[] => [])

// The application's hook, with its `say` recorded where it is called. Two calls in one task draw one
// message, so a record of what is drawn counts them once: this record counts each call.
vi.mock('../../src/app/state', async (importOriginal) => {
  const real = await importOriginal<{ useApp: typeof useApp }>()
  const { useMemo } = await import('react')
  function useRecordedApp(): ReturnType<typeof useApp> {
    const app = real.useApp()
    const { say } = app
    const recording = useMemo<typeof say>(
      () =>
        (...call) => {
          spoken.push(call[0])
          say(...call)
        },
      [say]
    )
    return useMemo(() => ({ ...app, say: recording }), [app, recording])
  }
  return { ...real, useApp: useRecordedApp }
})

/** The message in passing, as the application holds it. */
function Said(): ReactNode {
  const { toast } = useApp()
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
        data-testid="reconnecting"
        onClick={() => {
          openings.apply(session, OPENING, { state: 'reconnecting', reason: 'Offline', capacity: false }, Date.now())
        }}
      />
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
    /** A throw of the page's own code that stands before the host: the close's call throws before it returns. */
    readonly throwsBeforeSending?: Error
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
  const thrown = given.throwsBeforeSending
  const port: Port = {
    ...host.port,
    sessionRead: async (params) => {
      if (gates.read !== null) await gates.read
      return (given.read ?? host.port.sessionRead)(params)
    },
    sessionClose:
      thrown === undefined
        ? async (params, subject, opening) => {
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
        : () => {
            throw thrown
          }
  }
  render(
    <AppProvider port={port}>
      <BackStackProvider source={port}>
        <Opened host={host} session={session} token={OPENING} grantId={given.grantId ?? null} />
        <CloseSession
          agent={session === SESSION ? 'Claude Code' : null}
          sessionId={session}
          visitComputerKey={null}
          holdsClose={given.holdsClose ?? true}
          target={44}
          onClosed={onClosed}
        />
        <Moves session={session} />
        <Said />
      </BackStackProvider>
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
  it('reports closing without claiming the session has closed', async () => {
    const { host, closes, onClosed } = draw()
    host.controls.withCloseAnswer('closing')
    const read = await host.port.sessionRead({ session_id: SESSION })
    await ask()
    fireEvent.click(screen.getByTestId('close-session-confirm'))
    await waitFor(() => {
      expect(onClosed).toHaveBeenCalledTimes(1)
    })
    expect(spoken).toEqual([`Closing session ${read.session.display_number}.`])
    expect(closes).toHaveLength(1)
  })

  it('announces a delayed acceptance once without moving a person who went back', async () => {
    const { host, hold, closes, onClosed } = draw()
    host.controls.withCloseAnswer('closing')
    const read = await host.port.sessionRead({ session_id: SESSION })
    await ask()
    await waitFor(() => {
      expect(screen.getByTestId('sheet')).toHaveAttribute('data-presentation', 'here')
    })
    const release = hold('close')
    const confirm = screen.getByTestId('close-session-confirm')
    fireEvent.click(confirm)
    await waitFor(() => {
      expect(closes).toHaveLength(1)
    })
    fireEvent.click(confirm)
    pressBack(host)
    await waitFor(() => {
      expect(screen.getByTestId('sheet')).toHaveAttribute('data-open', 'false')
    })
    release()
    await saidOnce(`Closing session ${read.session.display_number}.`)
    expect(onClosed).not.toHaveBeenCalled()
    expect(closes).toHaveLength(1)
  })

  for (const reply of [
    { state: 'closed', session_id: SESSION },
    { state: 'live', session_id: SESSION },
    { state: 'creating', session_id: SESSION },
    { state: 'closing', session_id: SESSION_WITHOUT_AGENT }
  ] as const) {
    it(`keeps a conflicting result uncertain: ${JSON.stringify(reply)}`, async () => {
      const { closes, onClosed } = draw({
        answer: (done) => ({
          ...done,
          value: { closure: null, durability: 'volatile', ...reply }
        })
      })
      await ask()
      fireEvent.click(screen.getByTestId('close-session-confirm'))
      await saidOnce(UNKNOWN)
      expect(closes).toHaveLength(1)
      expect(onClosed).not.toHaveBeenCalled()
    })
  }

  it('does not submit the close if contact was lost during the read', async () => {
    const { closes, onClosed, hold } = draw()
    await ask()
    const release = hold('read')
    fireEvent.click(screen.getByTestId('close-session-confirm'))
    fireEvent.click(screen.getByTestId('reconnecting'))
    release()
    expect(await screen.findByTestId('close-session-refusal')).toHaveTextContent('Not closed.')
    expect(closes).toHaveLength(0)
    expect(onClosed).not.toHaveBeenCalled()
  })

  it('does not confirm a closure from another epoch', async () => {
    const { closes, onClosed } = draw({
      answer: (done) => {
        if (!done.value?.closure) throw new Error('Expected the final record')
        return { ...done, value: { ...done.value, closure: { ...done.value.closure, session_epoch: '2' } } }
      }
    })
    await ask()
    fireEvent.click(screen.getByTestId('close-session-confirm'))
    await saidOnce(UNKNOWN)
    expect(onClosed).not.toHaveBeenCalled()
    expect(closes).toHaveLength(1)
  })

  for (const lost of ['lost', 'absent'] as const) {
    it(`does not confirm a result when the delivery flag is ${lost}`, async () => {
      const { closes, onClosed } = draw({
        answer: (done) =>
          lost === 'lost'
            ? { ...done, answer_lost: true }
            : { receipt: null, value: done.value, action_id: done.action_id }
      })
      await ask()
      fireEvent.click(screen.getByTestId('close-session-confirm'))
      await saidOnce(UNKNOWN)
      expect(onClosed).not.toHaveBeenCalled()
      expect(closes).toHaveLength(1)
    })
  }

  it('keeps an applied close without a result uncertain', async () => {
    const { closes, onClosed } = draw({
      answer: (done) => ({
        ...done,
        receipt: {
          accepted_deadline_ms: '2',
          action_id: SESSION,
          actor_id: 'device-1',
          error: null,
          method: 'session.close',
          method_version: 1,
          payload_digest: 'f'.repeat(64),
          reason: null,
          revision: '1',
          state: 'applied',
          updated_at_ms: '1'
        },
        value: null
      })
    })
    await ask()
    fireEvent.click(screen.getByTestId('close-session-confirm'))
    await waitFor(() => {
      expect(spoken).toHaveLength(1)
    })
    expect(spoken).toEqual([UNKNOWN])
    expect(onClosed).not.toHaveBeenCalled()
    expect(closes).toHaveLength(1)
  })

  it('shows a pre-dispatch refusal from the native link without retrying', async () => {
    const { closes, onClosed } = draw({
      close: () => Promise.reject(new FakeHostError('RESOURCE_UNAVAILABLE', 'No connection.').toPayload())
    })
    await ask()
    fireEvent.click(screen.getByTestId('close-session-confirm'))
    expect(await screen.findByTestId('close-session-refusal')).toHaveTextContent('No connection.')
    expect(closes).toHaveLength(1)
    expect(onClosed).not.toHaveBeenCalled()
    await saidNothing()
  })

  it('reports an uncertain close if the connection fails after dispatch', async () => {
    const { closes, onClosed } = draw({
      close: () => Promise.resolve({ receipt: null, value: null, action_id: SESSION, answer_lost: true })
    })
    await ask()
    fireEvent.click(screen.getByTestId('close-session-confirm'))
    await waitFor(() => {
      expect(spoken.length + screen.queryAllByTestId('close-session-refusal').length).toBe(1)
    })
    expect(spoken).toEqual([UNKNOWN])
    expect(onClosed).not.toHaveBeenCalled()
    expect(closes).toHaveLength(1)
  })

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
    expect(served.receipt).toBeNull()
    expect(served.answer_lost).toBe(false)
    expect(served.value).toMatchObject({
      session_id: SESSION,
      state: 'closed',
      closure: { session_id: SESSION, reason: 'close_requested' }
    })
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
        Promise.reject(new FakeHostError('PERMISSION_DENIED', 'This device may not close that session.').toPayload())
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
      new FakeHostError('PERMISSION_DENIED', 'This device may not close that session.', 'pair_again').toPayload()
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
    await saidOnce('This device may not close that session.')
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

  it('says on its held control that it is closing, and says Close session again once the host has refused', async () => {
    const { hold } = draw({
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
    const confirm = screen.getByTestId('close-session-confirm')
    expect(confirm).toHaveTextContent('Close session')
    const release = hold('close')
    fireEvent.click(confirm)
    await waitFor(() => {
      expect(confirm).toBeDisabled()
    })
    expect(confirm).toHaveTextContent('Closing…')
    release()
    await screen.findByTestId('close-session-refusal')
    expect(confirm).toBeEnabled()
    expect(confirm).toHaveTextContent('Close session')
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
    // Every message that was said, not only the last: this one was said once.
    await saidOnce('Not closed. The screen was left.')
    expect(closes).toHaveLength(0)
    expect(onClosed).not.toHaveBeenCalled()
  })

  it('sends nothing, says so once and leads nowhere where a Back closes the sheet while the session is read', async () => {
    const { host, hold, closes, onClosed } = draw()
    await ask()
    const sheet = screen.getByTestId('sheet')
    await waitFor(() => {
      expect(sheet).toHaveAttribute('data-presentation', 'here')
    })
    const release = hold('read')
    fireEvent.click(screen.getByTestId('close-session-confirm'))
    pressBack(host)
    await waitFor(() => {
      expect(sheet).toHaveAttribute('data-open', 'false')
    })
    release()
    await saidOnce('Not closed.')
    expect(closes, 'no close was sent').toHaveLength(0)
    expect(onClosed).not.toHaveBeenCalled()
  })

  it('sends nothing, says so once and leads nowhere where the sheet is opened again before the session is read', async () => {
    const { host, hold, closes, onClosed } = draw()
    await ask()
    const first = screen.getByTestId('sheet')
    await waitFor(() => {
      expect(first).toHaveAttribute('data-presentation', 'here')
    })
    const release = hold('read')
    fireEvent.click(screen.getByTestId('close-session-confirm'))
    pressBack(host)
    await waitFor(() => {
      expect(first).toHaveAttribute('data-open', 'false')
    })
    await reopen()
    release()
    await saidOnce('Not closed.')
    expect(closes, 'no close was sent').toHaveLength(0)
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
    await saidOnce(`Session ${read.session.display_number} closed.`)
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
    await saidOnce('A share holds this session.')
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
      'Not known whether the session closed. The list shows it.'
    )
    expect(closes).toHaveLength(1)
    // An answer that comes late changes nothing: it is not said again, and it leads nowhere.
    release()
    await saidOnce('Not known whether the session closed. The list shows it.')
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

/** Presses the platform's Back, as the host delivers it to the page. */
function pressBack(host: Host): void {
  act(() => {
    host.controls.pressBack()
  })
}

describe('the platform’s back, with the sheet of actions open', () => {
  it('closes the sheet, and the session and its control stay', async () => {
    const { host, onClosed } = draw()
    fireEvent.click(screen.getByRole('button', { name: 'Session actions' }))
    const sheet = await screen.findByRole('dialog', { name: 'Session actions' })
    await waitFor(() => {
      expect(sheet).toHaveAttribute('data-presentation', 'here')
    })
    pressBack(host)
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Session actions' })).toBeNull()
    })
    expect(onClosed).not.toHaveBeenCalled()
    expect(host.controls.appLeft.count).toBe(0)
    expect(screen.getByRole('button', { name: 'Session actions' })).toBeInTheDocument()
  })

  it('closes the sheet on a Back while a close is on its way, says that it was closed once, and moves nobody', async () => {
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
    pressBack(host)
    await waitFor(() => {
      expect(sheet).toHaveAttribute('data-open', 'false')
    })
    release()
    await saidOnce(`Session ${read.session.display_number} closed.`)
    expect(closes).toHaveLength(1)
    // The person chose to stay on the session screen: an applied close does not lead them away.
    expect(onClosed).not.toHaveBeenCalled()
  })

  it('says a refusal once, in passing and with the reason alone, where a Back closed the sheet while the close was out', async () => {
    const { host, hold, closes, onClosed } = draw({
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
    pressBack(host)
    await waitFor(() => {
      expect(sheet).toHaveAttribute('data-open', 'false')
    })
    release()
    await saidOnce('A share holds this session.')
    // Nothing is written into the closed sheet: it shows no refusal where it is opened again.
    expect(screen.queryByTestId('close-session-refusal')).toBeNull()
    expect(closes).toHaveLength(1)
    expect(onClosed).not.toHaveBeenCalled()
  })

  it('takes no item from the stack once its cross has closed it: the next Back leaves the application', async () => {
    const { host } = draw()
    fireEvent.click(screen.getByRole('button', { name: 'Session actions' }))
    const sheet = await screen.findByRole('dialog', { name: 'Session actions' })
    await waitFor(() => {
      expect(sheet).toHaveAttribute('data-presentation', 'here')
    })
    fireEvent.click(within(sheet).getByRole('button', { name: 'Dismiss the actions' }))
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Session actions' })).toBeNull()
    })
    pressBack(host)
    await waitFor(() => {
      expect(host.controls.appLeft.count).toBe(1)
    })
  })
})

/** Opens the sheet of actions again, after a Back closed it, and waits until it is at rest. */
async function reopen(): Promise<HTMLElement> {
  fireEvent.click(screen.getByRole('button', { name: 'Session actions' }))
  await waitFor(() => {
    const sheet = screen.getByTestId('sheet')
    expect(sheet).toHaveAttribute('data-open', 'true')
    expect(sheet).toHaveAttribute('data-presentation', 'here')
  })
  return screen.getByTestId('sheet')
}

/** Gives a second message the time that it would need to come. */
async function later(): Promise<void> {
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 100))
  })
}

/**
 * Waits until what was said in passing is exactly `words`, once, and shows that nothing more is said
 * after it. The record is made at each call of `say`, and a message that comes later is not in it yet:
 * every case that asserts what was said reads the record through this, or through `saidNothing`.
 */
async function saidOnce(words: string): Promise<void> {
  await waitFor(() => {
    expect(spoken).toEqual([words])
  })
  await later()
  expect(spoken).toEqual([words])
  expect(screen.getByTestId('said').textContent).toBe(words)
}

/** Shows that nothing was said in passing: it gives a message the time that it would need to come, then reads the record. */
async function saidNothing(): Promise<void> {
  await later()
  expect(spoken).toEqual([])
}

describe('an answer that comes after the sheet was closed by a Back and opened again', () => {
  /**
   * Presses Close session, closes the sheet by a Back while the close is out, and opens the sheet again.
   * `wait`, where a case holds the time limit, is read just before the press, so that the case can
   * fire the limit that the press armed, and again just after it, before anything else is drawn: the
   * limits that other parts of the screen arm later (a message's, as the sheet opens again) are not the
   * press's, and are not counted.
   */
  async function backedOutAndBack(
    given: Parameters<typeof draw>[0] = {},
    wait?: ReturnType<typeof bounded>
  ): Promise<
    ReturnType<typeof draw> & {
      readonly sheet: HTMLElement
      readonly release: () => void
      readonly armedBefore: number
      readonly armedByThePress: number
    }
  > {
    const drawn = draw(given)
    await ask()
    const first = screen.getByTestId('sheet')
    await waitFor(() => {
      expect(first).toHaveAttribute('data-presentation', 'here')
    })
    const release = drawn.hold('close')
    const armedBefore = wait?.armed() ?? 0
    fireEvent.click(screen.getByTestId('close-session-confirm'))
    const armedByThePress = (wait?.armed() ?? 0) - armedBefore
    await waitFor(() => {
      expect(drawn.closes).toHaveLength(1)
    })
    pressBack(drawn.host)
    await waitFor(() => {
      expect(first).toHaveAttribute('data-open', 'false')
    })
    const sheet = await reopen()
    return { ...drawn, sheet, release, armedBefore, armedByThePress }
  }

  it('leaves the sheet open and the person where they are where the close was applied, and says so once', async () => {
    const { host, closes, onClosed, sheet, release } = await backedOutAndBack()
    const read = await host.port.sessionRead({ session_id: SESSION })
    release()
    await saidOnce(`Session ${read.session.display_number} closed.`)
    expect(sheet).toHaveAttribute('data-open', 'true')
    expect(onClosed).not.toHaveBeenCalled()
    expect(closes).toHaveLength(1)
  })

  it('writes no refusal into the sheet that was opened again, and says it once in passing', async () => {
    const { release, closes, onClosed, sheet } = await backedOutAndBack({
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
    release()
    await saidOnce('A share holds this session.')
    expect(sheet).toHaveAttribute('data-open', 'true')
    // The question that stands in the sheet starts clean: the old answer wrote nothing for it to show.
    expect(screen.getByTestId('close-session-words')).toBeInTheDocument()
    expect(screen.queryByTestId('close-session-refusal')).toBeNull()
    expect(closes).toHaveLength(1)
    expect(onClosed).not.toHaveBeenCalled()
  })

  it('shows the same held question, with its busy word, where the sheet is opened again while the close is out', async () => {
    const { sheet, release, closes } = await backedOutAndBack()
    const confirm = screen.getByTestId('close-session-confirm')
    expect(screen.getByTestId('close-session-words'), 'the question, and not the list of actions').toBeInTheDocument()
    expect(confirm).toBeDisabled()
    expect(confirm).toHaveTextContent('Closing…')
    expect(screen.getByRole('button', { name: 'Cancel' })).toBeDisabled()
    expect(screen.getByRole('button', { name: 'Dismiss the question' })).toBeDisabled()
    expect(sheet).toHaveAttribute('data-open', 'true')
    // The answer ends the hold: the question is offered as any question is, and nothing was sent again.
    release()
    await waitFor(() => {
      expect(confirm).toBeEnabled()
    })
    expect(confirm).toHaveTextContent('Close session')
    expect(closes).toHaveLength(1)
  })

  it('does not close the sheet that was opened again where the receipt settles nothing', async () => {
    const { release, closes, onClosed, sheet } = await backedOutAndBack({
      answer: (done) => ({ ...done, receipt: { ...done.receipt, state: 'received' } }) as unknown as Closed
    })
    release()
    await saidOnce(UNKNOWN)
    expect(sheet).toHaveAttribute('data-open', 'true')
    expect(closes).toHaveLength(1)
    expect(onClosed).not.toHaveBeenCalled()
  })

  it('does not close the sheet that was opened again where the close runs into its time limit', async () => {
    const wait = bounded()
    const { sheet, release, closes, onClosed, armedBefore, armedByThePress } = await backedOutAndBack({}, wait)
    expect(armedByThePress, 'the press armed one time limit').toBe(1)
    wait.fire(armedBefore)
    await saidOnce(UNKNOWN)
    expect(sheet).toHaveAttribute('data-open', 'true')
    // The answer that comes late changes nothing and is not said again.
    release()
    await saidOnce(UNKNOWN)
    expect(sheet).toHaveAttribute('data-open', 'true')
    expect(closes).toHaveLength(1)
    expect(onClosed).not.toHaveBeenCalled()
  })
})

describe('an answer that comes after the sheet was closed by a Back', () => {
  it('moves nobody where the answer comes after the Back', async () => {
    let answered = false
    const { host, hold, closes, onClosed } = draw({
      answer: (done) => {
        answered = true
        return done
      }
    })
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
    // The Back and the answer come in one act scope, which draws nothing of its own until it ends. The
    // stack commits the change that a Back makes before it returns, so the sheet is drawn closed, and its
    // sitting is over, before the answer arrives. The Back is given to the page as the host gives it.
    await act(async () => {
      host.controls.pressBack()
      expect(sheet, 'the Back closed the sheet at once').toHaveAttribute('data-open', 'false')
      expect(host.controls.appLeft.count, 'the application was not left').toBe(0)
      release()
      await vi.waitFor(() => {
        expect(answered, 'the host answered').toBe(true)
      })
      // The rest of the answer's way is microtasks, which all run before this timer does.
      await new Promise((resolve) => setTimeout(resolve, 0))
      expect(onClosed, 'the answer that came after the Back led nowhere').not.toHaveBeenCalled()
    })
    await saidOnce(`Session ${read.session.display_number} closed.`)
    expect(sheet).toHaveAttribute('data-open', 'false')
    expect(onClosed).not.toHaveBeenCalled()
    expect(closes).toHaveLength(1)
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
  it('goes the one way where the answer settles nothing: the sheet goes, one message, nothing sent again', async () => {
    const { closes, onClosed } = draw({
      answer: () => ({ receipt: null, value: null, action_id: null })
    })
    await ask()
    fireEvent.click(screen.getByTestId('close-session-confirm'))
    await waitFor(() => {
      expect(screen.getByTestId('sheet')).toHaveAttribute('data-open', 'false')
    })
    await saidOnce(UNKNOWN)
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
    await saidOnce(UNKNOWN)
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
    await saidOnce(UNKNOWN)
    expect(screen.queryByTestId('close-session-refusal')).toBeNull()
    expect(closes).toHaveLength(1)
    expect(onClosed).not.toHaveBeenCalled()
  })

  it('goes the same way where a failure that came through the boundary says the outcome is unknown', async () => {
    const { closes, onClosed } = draw({
      close: () =>
        Promise.reject(new FakeHostError('OUTCOME_UNKNOWN', 'The host could not establish what became of it.').toPayload())
    })
    await ask()
    fireEvent.click(screen.getByTestId('close-session-confirm'))
    await waitFor(() => {
      expect(screen.getByTestId('sheet')).toHaveAttribute('data-open', 'false')
    })
    await saidOnce(UNKNOWN)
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
      await saidOnce(UNKNOWN)
      expect(screen.queryByTestId('close-session-refusal')).toBeNull()
      expect(closes).toHaveLength(1)
      expect(onClosed).not.toHaveBeenCalled()
    })
  }

  it('offers the close again after a refusal that came through the boundary, and that is a refusal, not an unknown outcome', async () => {
    const { closes } = draw({
      close: () =>
        Promise.reject(new FakeHostError('PERMISSION_DENIED', 'This device may not close that session.').toPayload())
    })
    await ask()
    fireEvent.click(screen.getByTestId('close-session-confirm'))
    await screen.findByTestId('close-session-refusal')
    await saidNothing()
    expect(screen.getByTestId('sheet')).toHaveAttribute('data-open', 'true')
    expect(screen.getByTestId('close-session-confirm')).toBeEnabled()
    fireEvent.click(screen.getByTestId('close-session-confirm'))
    await waitFor(() => {
      expect(closes).toHaveLength(2)
    })
  })

  it('has sent nothing where the failure comes before the call: the sheet stays with its reason and the close is offered again', async () => {
    // The read that the close makes has no session in it: the subject of the close cannot be made.
    let reads = 0
    const { closes, onClosed } = draw({
      read: () => {
        reads += 1
        return Promise.resolve({} as never)
      }
    })
    await ask()
    fireEvent.click(screen.getByTestId('close-session-confirm'))
    const reason = await screen.findByTestId('close-session-refusal')
    expect(reads, 'only the confirmed close requests the session epoch').toBe(1)
    // The sheet's own words for a close that was not done, and not the engine's ("Cannot read properties of undefined").
    expect(reason.textContent).toBe('Not closed. Try again.')
    expect(closes).toHaveLength(0)
    await saidNothing()
    expect(screen.getByTestId('sheet')).toHaveAttribute('data-open', 'true')
    expect(screen.getByTestId('close-session-confirm')).toBeEnabled()
    expect(onClosed).not.toHaveBeenCalled()
  })

  it('says the sheet’s own words where the page’s code throws before the call returns, and not an unknown outcome', async () => {
    const { closes, onClosed } = draw({ throwsBeforeSending: new Error('the port threw before it sent') })
    await ask()
    fireEvent.click(screen.getByTestId('close-session-confirm'))
    const reason = await screen.findByTestId('close-session-refusal')
    // Nothing left: the close is offered again, in the sheet's own words and not the throw's.
    expect(reason.textContent).toBe('Not closed. Try again.')
    expect(closes).toHaveLength(0)
    await saidNothing()
    expect(screen.getByTestId('sheet')).toHaveAttribute('data-open', 'true')
    expect(screen.getByTestId('close-session-confirm')).toBeEnabled()
    expect(onClosed).not.toHaveBeenCalled()
  })

  it('says the sheet’s own words where the read of the session throws before the call, and not the throw’s', async () => {
    const { closes } = draw({ read: () => Promise.reject(new Error('socket hang up')) })
    await ask()
    fireEvent.click(screen.getByTestId('close-session-confirm'))
    const reason = await screen.findByTestId('close-session-refusal')
    expect(reason.textContent).toBe('Not closed. Try again.')
    expect(closes).toHaveLength(0)
  })

  it('says the host’s own words where the read of the session is refused through the boundary before the call', async () => {
    const { closes } = draw({
      read: () =>
        Promise.reject(
          new FakeHostError('PERMISSION_DENIED', 'This device may not read that session.', 'pair_again').toPayload()
        )
    })
    await ask()
    fireEvent.click(screen.getByTestId('close-session-confirm'))
    const reason = await screen.findByTestId('close-session-refusal')
    expect(reason.textContent).toBe('This device may not read that session. Pair this device with the host again.')
    expect(closes).toHaveLength(0)
  })
})
