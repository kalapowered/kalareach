/**
 * The phone's session controls: what Send does on a tap and on a long press, when Stop is drawn,
 * when the control switch is on, and what reaches the terminal without the control (KR-REQ-13.12,
 * 13.18).
 */

import { type ReactNode } from 'react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'

import { AppProvider } from '../../src/app/state'
import { fakeHost, LOST_CONTROL } from '../../src/host/fake'
import type { ProgramInput } from '../../src/host/port'
import { NO_LATCH, ROW_KEYS } from '../../src/mobile/model/accessory'
import { tapKey } from '../../src/mobile/session/key-send'
import { LONG_PRESS_MS } from '../../src/mobile/session/long-press'
import { SETTLE_MS } from '../../src/mobile/session/settle'
import { TerminalDock } from '../../src/mobile/session/TerminalDock'
import { MobileSession } from '../../src/mobile/views/MobileSession'
import { useLifecycle } from '../../src/mobile/useLifecycle'
import tieRefusals from '../../../../tests/fixtures/tie-refusals.json'

const SESSION_MAIN = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

function OnSession({ sessionId }: { readonly sessionId: string }): ReactNode {
  const lifecycle = useLifecycle(null)
  return (
    <MobileSession
      sessionId={sessionId}
      surface="ios"
      lifecycle={lifecycle}
      connected={true}
      onBack={() => undefined}
    />
  )
}

afterEach(() => {
  vi.useRealTimers()
  cleanup()
})

type Host = ReturnType<typeof fakeHost>

/** Opens the session once its conversation has been read. */
async function open(
  through: (port: Host['port']) => Host['port'] = (port) => port,
  prepare: (host: Host) => void = () => undefined
): Promise<{ host: Host; person: ReturnType<typeof userEvent.setup> }> {
  const host = fakeHost()
  prepare(host)
  const person = userEvent.setup()
  render(
    <AppProvider port={through(host.port)}>
      <OnSession sessionId={SESSION_MAIN} />
    </AppProvider>
  )
  await screen.findByText('Looking into why the reconnect test is flaky.')
  return { host, person }
}

/** Switches to the terminal view and waits for its screen. */
async function onTerminal(person: ReturnType<typeof userEvent.setup>): Promise<void> {
  await person.click(screen.getByRole('tab', { name: 'Terminal' }))
  await waitFor(() => {
    expect(screen.getAllByTestId('mobile-terminal-line').length).toBeGreaterThan(0)
  })
}

/** Every key, text, paste and wheel turn that reached the host for the program, in order. */
function programInputs(host: Host) {
  return (host.controls.terminalViews[0]?.inputs ?? []).filter(
    (input) => input.kind !== 'take' && input.kind !== 'release'
  )
}

/**
 * Presses `send` for as long as a long press takes, and releases it as a finger does. A page with no layout
 * has every box at the origin, so the finger stands on the control where it is at the origin.
 */
function longPress(send: HTMLElement): void {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
  fireEvent.pointerDown(send, { pointerId: 1, isPrimary: true, pointerType: 'touch', clientX: 0, clientY: 0 })
  act(() => {
    vi.advanceTimersByTime(LONG_PRESS_MS + 1)
  })
  fireEvent.pointerUp(send, { pointerId: 1, isPrimary: true, pointerType: 'touch', clientX: 0, clientY: 0 })
  fireEvent.click(send, { detail: 1 })
  vi.useRealTimers()
}

/** Lets a submission that a press started reach the host's port: it awaits the draft's claim first. */
async function settle(): Promise<void> {
  await act(async () => {
    await new Promise<void>((done) => setTimeout(done, 0))
  })
}

/**
 * Lets the settle time of a control that has just taken the place pass, in real time. A press that begins inside it
 * commits nothing, and a letter typed in the field does not end it for a Send that took Stop's place at a change of view.
 */
async function afterSettleTime(): Promise<void> {
  await act(async () => {
    await new Promise<void>((done) => setTimeout(done, SETTLE_MS + 50))
  })
}

describe("the phone's Send", () => {
  it('sends the text once on a tap, and a long press opens the panel and sends nothing', async () => {
    const submitted: string[] = []
    const { person } = await open((port) => ({
      ...port,
      composerSubmit: (params, opening, supersedes, mark) => {
        submitted.push(params.text ?? '')
        return port.composerSubmit(params, opening, supersedes, mark)
      }
    }))
    const field = screen.getByLabelText('Message this session')
    await person.type(field, 'ls')
    expect(field).toHaveFocus()
    const send = screen.getByRole('button', { name: 'Send' })

    longPress(send)
    await settle()
    expect(submitted).toEqual([])
    expect(screen.getByRole('button', { name: 'Steer' })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Queue' })).toBeInTheDocument()
    // The sheet takes the focus from the field, so no keyboard stands, and the draft stays.
    expect(field).not.toHaveFocus()
    expect(field).toHaveValue('ls')

    // A tap after it is a tap: the long press left nothing behind to swallow it.
    await person.keyboard('{Escape}')
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'More ways to send' })).toBeNull()
    })
    await person.click(send)
    await waitFor(() => {
      expect(submitted).toEqual(['ls'])
    })
  })

  it('leaves a press that drifts far from where it began as no long press', async () => {
    const { person } = await open()
    await person.type(screen.getByLabelText('Message this session'), 'ls')
    const send = screen.getByRole('button', { name: 'Send' })
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
    fireEvent.pointerDown(send, { pointerId: 1, isPrimary: true, pointerType: 'touch', clientX: 10, clientY: 10 })
    fireEvent.pointerMove(send, { pointerId: 1, isPrimary: true, pointerType: 'touch', clientX: 80, clientY: 10 })
    act(() => {
      vi.advanceTimersByTime(LONG_PRESS_MS + 1)
    })
    vi.useRealTimers()
    expect(screen.queryByRole('button', { name: 'Steer' })).toBeNull()
  })

  it('opens the same panel from the visible control, and closes it with Escape', async () => {
    const { person } = await open()
    await person.type(screen.getByLabelText('Message this session'), 'ls')
    const more = screen.getByRole('button', { name: 'More ways to send' })
    expect(more).toHaveAttribute('aria-expanded', 'false')
    await person.click(more)
    expect(more).toHaveAttribute('aria-expanded', 'true')
    expect(screen.getByRole('button', { name: 'Steer' })).toHaveAccessibleDescription(/Change the running turn now/)
    expect(screen.getByRole('button', { name: 'Queue' })).toHaveAccessibleDescription(/Send after this turn ends/)
    // The sheet has the dialog role and a name, and the focus is on its first control.
    expect(screen.getByRole('dialog', { name: 'More ways to send' })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Close' })).toHaveFocus()
    await person.keyboard('{Escape}')
    await waitFor(() => {
      expect(screen.queryByRole('button', { name: 'Steer' })).toBeNull()
    })
    // At the close the focus goes to the control that opened the sheet, never to the field. The page puts it
    // there as the sheet's close takes effect, which a loaded machine may do after the sheet's words are gone.
    await waitFor(() => {
      expect(more).toHaveFocus()
    })
  })
})

describe("the phone's Stop", () => {
  it('is drawn only while the host says that the agent works, and takes the place of Send while the field is empty', async () => {
    await open()
    // A turn runs: the field is empty, so Stop stands where Send would.
    const stop = await screen.findByTestId('composer-interrupt')
    expect(stop).toHaveTextContent('Stop')
    expect(screen.queryByRole('button', { name: 'Send' })).toBeNull()
    cleanup()

    // No turn runs: nothing stops, and Send is there.
    await open(undefined, (host) => {
      host.controls.records.endTurn(SESSION_MAIN)
    })
    expect(screen.queryAllByTestId('composer-interrupt').length).toBe(0)
    expect(screen.getByRole('button', { name: 'Send' })).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Stop' })).toBeNull()
  })

  it('is the first item of the terminal view’s tray, drawn only while the host says that the agent works', async () => {
    const { person } = await open()
    await onTerminal(person)
    expect(screen.queryByTestId('composer-interrupt')).toBeNull()
    await person.click(screen.getByRole('button', { name: 'More keys and options' }))
    expect(screen.getByTestId('composer-interrupt')).toBeInTheDocument()
    cleanup()

    const idle = await open(undefined, (host) => {
      host.controls.records.endTurn(SESSION_MAIN)
    })
    await onTerminal(idle.person)
    await idle.person.click(screen.getByRole('button', { name: 'More keys and options' }))
    expect(screen.queryByTestId('composer-interrupt')).toBeNull()
  })
})

describe("the phone's terminal control switch", () => {
  it('never reports a grant for a cancelled take, a late answer or a refusal', async () => {
    const { host, person } = await open(undefined, (each) => { each.controls.holdTerminalControl() })
    await onTerminal(person)
    const view = host.controls.terminalViews[0]
    const control = screen.getByRole('switch', { name: 'Take control' })
    const transitions: (string | null)[] = []
    const observer = new MutationObserver((changes) => {
      for (const change of changes) transitions.push(change.oldValue)
    })
    observer.observe(control, { attributeFilter: ['aria-checked'], attributeOldValue: true })
    const pending = async () => {
      await person.click(control)
      await waitFor(() => { expect(control).toHaveAttribute('aria-busy', 'true') })
      expect(control).not.toBeChecked()
      expect(screen.queryByLabelText('Type to the program')).toBeNull()
    }
    try {
      await pending()
      await person.click(control)
      await waitFor(() => { expect(control).not.toHaveAttribute('aria-busy') })
      act(() => { view.grantControl() })
      expect(view.control.state).toBe('watching')
      await pending()
      act(() => { view.refuseControl('Another person has control.') })
      await waitFor(() => { expect(control).not.toHaveAttribute('aria-busy') })
      await pending()
      expect(transitions).toEqual([])
      act(() => { view.grantControl() })
      await waitFor(() => { expect(control).toBeChecked() })
      await person.click(control)
      await waitFor(() => { expect(control).not.toBeChecked() })
      expect(transitions).toEqual(['false', 'true'])
      expect(view.inputs.map((input) => input.kind)).toEqual(['take', 'release', 'take', 'take', 'release'])
      expect(screen.getByRole('switch', { name: 'Take control' })).toBe(control)
    } finally {
      observer.disconnect()
    }
  })

  it('is on only once the host has granted the control, and off again when it ends', async () => {
    const { host, person } = await open(undefined, (each) => {
      each.controls.holdTerminalControl()
    })
    await onTerminal(person)
    const control = screen.getByRole('switch', { name: 'Take control' })
    expect(control.getAttribute('aria-checked')).toBe('false')
    expect(control).not.toHaveAttribute('aria-busy')

    await person.click(control)
    // Asked for, not granted: the switch does not claim a control that nobody gave.
    await waitFor(() => {
      expect(control).toHaveAttribute('aria-busy', 'true')
    })
    expect(control.getAttribute('aria-checked')).toBe('false')

    act(() => {
      host.controls.terminalViews[0]?.grantControl()
    })
    await waitFor(() => {
      expect(control).toHaveAttribute('aria-checked', 'true')
    })
    expect(control).not.toHaveAttribute('aria-busy')

    act(() => {
      host.controls.terminalViews[0]?.loseControl()
    })
    await waitFor(() => {
      expect(control).toHaveAttribute('aria-checked', 'false')
    })
    // The reason stands in the status line above the keys (the switch's own description repeats it for a screen reader).
    expect(within(screen.getByTestId('terminal-status')).getByText(LOST_CONTROL)).toBeInTheDocument()
  })

  it('says the loss of control in one live region only: the announcer’s, and not the status line’s words', async () => {
    const { host, person } = await open()
    await onTerminal(person)
    await person.click(screen.getByRole('switch', { name: 'Take control', checked: false }))
    await waitFor(() => {
      expect(host.controls.terminalViews[0]?.control.state).toBe('controlling')
    })
    act(() => {
      host.controls.terminalViews[0]?.loseControl()
    })
    await waitFor(() => {
      expect(screen.getByRole('switch', { name: 'Take control', checked: false })).toBeInTheDocument()
    })
    // Every live region of the page, the status line's included: the terminal's own text is not an announcement.
    const saying = (): string[] =>
      Array.from(
        document.querySelectorAll<HTMLElement>(
          '[role="status"], [role="alert"], [aria-live]:not([aria-live="off"]), [data-announcements]'
        )
      )
        .filter((region) => region.closest('.ms-view') === null)
        .map((region) => (region.textContent ?? '').trim())
        .filter((words) => words.includes(LOST_CONTROL) || words.includes('Control of the terminal ended.'))
    await waitFor(() => {
      expect(saying()).toEqual(['Control of the terminal ended.'])
    })
    // The reason still stands on the screen for the eye, outside every live region.
    const reason = within(screen.getByTestId('terminal-status')).getByText(LOST_CONTROL)
    expect(reason.closest('[role="status"], [role="alert"], [aria-live]:not([aria-live="off"])')).toBeNull()
  })

  it('takes the control with one tap, and gives it back with one', async () => {
    const { host, person } = await open()
    await onTerminal(person)
    await person.click(screen.getByRole('switch', { name: 'Take control', checked: false }))
    await waitFor(() => {
      expect(host.controls.terminalViews[0]?.control.state).toBe('controlling')
    })
    await person.click(await screen.findByRole('switch', { name: 'Take control', checked: true }))
    await waitFor(() => {
      expect(host.controls.terminalViews[0]?.control.state).toBe('watching')
    })
  })
})

describe('what reaches the terminal without the control', () => {
  it('sends no key and no text to the terminal while this device does not hold the control', async () => {
    const { host, person } = await open(undefined, (each) => {
      each.controls.holdTerminalControl()
    })
    await onTerminal(person)
    const row = screen.getByRole('group', { name: 'Terminal keys' })
    const keys = Array.from(row.querySelectorAll<HTMLButtonElement>('[data-key]'))
    expect(keys.length).toBeGreaterThan(0)

    // Watching: every key is off, and presses and typing reach nothing.
    for (const key of keys) expect(key).toBeDisabled()
    for (const key of keys) await person.click(key)
    await person.keyboard('{ArrowUp}ls')
    expect(programInputs(host)).toEqual([])

    // Asked for, not granted: still nothing.
    await person.click(screen.getByRole('switch', { name: 'Take control' }))
    await waitFor(() => {
      expect(screen.getByRole('switch', { name: 'Take control' })).toHaveAttribute('aria-busy', 'true')
    })
    for (const key of keys) expect(key).toBeDisabled()
    for (const key of keys) await person.click(key)
    expect(programInputs(host)).toEqual([])

    // Granted: the same key row now reaches the program, so the checks above saw the guard and not a dead row.
    act(() => {
      host.controls.terminalViews[0]?.grantControl()
    })
    await waitFor(() => {
      expect(within(row).getByRole('button', { name: 'Escape' })).toBeEnabled()
    })
    await person.click(within(row).getByRole('button', { name: 'Escape' }))
    await waitFor(() => {
      expect(programInputs(host).map((input) => input.kind)).toEqual(['key', 'key'])
    })
  })

  it('sends no input from a key held down while the control was lost and taken again, and sends the next press', async () => {
    const { host, person } = await open(undefined, (each) => {
      each.controls.holdTerminalControl()
    })
    await onTerminal(person)
    const row = screen.getByRole('group', { name: 'Terminal keys' })
    await person.click(screen.getByRole('switch', { name: 'Take control' }))
    act(() => {
      host.controls.terminalViews[0]?.grantControl()
    })
    await waitFor(() => {
      expect(within(row).getByRole('button', { name: 'Escape' })).toBeEnabled()
    })
    const escape = within(row).getByRole('button', { name: 'Escape' })
    const finger = { pointerId: 1, isPrimary: true, pointerType: 'touch', clientX: 0, clientY: 0 }

    // The finger comes down under the first control.
    fireEvent.pointerDown(escape, finger)
    // The control is lost and taken again while the finger stays down.
    act(() => {
      host.controls.terminalViews[0]?.loseControl()
    })
    await waitFor(() => {
      expect(escape).toBeDisabled()
    })
    await person.click(screen.getByRole('switch', { name: 'Take control' }))
    act(() => {
      host.controls.terminalViews[0]?.grantControl()
    })
    await waitFor(() => {
      expect(escape).toBeEnabled()
    })
    // The finger lifts: the press that began under the first control sends nothing under the second.
    fireEvent.pointerUp(escape, finger)
    fireEvent.click(escape)
    await settle()
    expect(programInputs(host)).toEqual([])

    // A press that begins and ends under the second control reaches the program: the key row was not dead.
    await person.click(escape)
    await waitFor(() => {
      expect(programInputs(host).map((input) => input.kind)).toEqual(['key', 'key'])
    })
  })

  it('opens the rest of the keys and the view words in a tray, and closes it with Escape', async () => {
    const { person } = await open()
    await person.click(screen.getByRole('tab', { name: 'Terminal' }))
    const more = await screen.findByRole('button', { name: 'More keys and options' })
    expect(more).toHaveAttribute('aria-expanded', 'false')
    expect(screen.queryByRole('group', { name: 'More terminal keys' })).toBeNull()
    await person.click(more)
    const extra = screen.getByRole('group', { name: 'More terminal keys' })
    expect(Array.from(extra.querySelectorAll('[data-key]')).map((key) => key.getAttribute('data-key'))).toEqual([
      'alt',
      'home',
      'end',
      'pipe',
      'dash',
      'slash',
      'tilde'
    ])
    expect(screen.getByRole('group', { name: 'Move the window' })).toBeInTheDocument()
    await person.keyboard('{Escape}')
    expect(screen.queryByRole('group', { name: 'More terminal keys' })).toBeNull()
    // A press on the opener takes no focus and the tray takes none, so Escape has none to give back: the
    // keyboard of a program's field would stay up.
    expect(more).toHaveAttribute('aria-expanded', 'false')
    expect(more).not.toHaveFocus()
  })

  it('closes the tray with Escape while the program’s field has the focus: the field keeps it and the program gets no key', async () => {
    const { host, person } = await open()
    await onTerminal(person)
    await person.click(screen.getByRole('switch', { name: 'Take control', checked: false }))
    await waitFor(() => {
      expect(host.controls.terminalViews[0]?.control.state).toBe('controlling')
    })
    const field = await screen.findByLabelText('Type to the program')
    act(() => {
      field.focus()
    })
    expect(field).toHaveFocus()
    const more = screen.getByRole('button', { name: 'More keys and options' })
    await person.click(more)
    expect(more).toHaveAttribute('aria-expanded', 'true')
    expect(screen.getByRole('group', { name: 'More terminal keys' })).toBeInTheDocument()
    // The press on the opener took no focus: the keyboard of the field is still the one that is up.
    expect(field).toHaveFocus()
    await settle()
    const before = programInputs(host).length

    await person.keyboard('{Escape}')
    expect(screen.queryByRole('group', { name: 'More terminal keys' })).toBeNull()
    expect(more).toHaveAttribute('aria-expanded', 'false')
    // The focus stays on the field, and the key that closed the tray reached the program neither as a press nor as a release.
    expect(field).toHaveFocus()
    await settle()
    expect(programInputs(host)).toHaveLength(before)

    // With the tray shut the next Escape is the program's: the field sends keys, so the count above was a guard and not a dead field.
    await person.keyboard('{Escape}')
    await waitFor(() => {
      expect(programInputs(host).length).toBeGreaterThan(before)
    })
    expect(programInputs(host).map((input) => input.kind)).toContain('key')
  })
})

describe('the keys of the row, on their own', () => {
  const control = {
    id: 'control',
    held: false,
    asking: false,
    disabled: false,
    reason: null,
    reasonId: 'control-reason',
    onTake: () => undefined,
    onRelease: () => undefined
  }

  /** The dock with its keys on or off, and what its key handler was given. */
  function dock(keysOff: boolean): { readonly taps: string[] } {
    const taps: string[] = []
    render(
      <TerminalDock
        surface="ios"
        latch={NO_LATCH}
        keysOff={keysOff}
        origin={() => ({ session: 'session', take: 1 })}
        onKey={(key) => {
          taps.push(key.id)
        }}
        control={control}
        stop={null}
        trayId="tray"
        trayOpener={document.createElement('button')}
        onTray={() => undefined}
        tray={null}
      />
    )
    return { taps }
  }

  it('are off for a person and a screen reader while this device does not hold the control, and a press calls the key handler no time', async () => {
    const person = userEvent.setup()
    const { taps } = dock(true)
    const keys = Array.from(document.querySelectorAll<HTMLButtonElement>('[data-key]'))
    expect(keys.length).toBeGreaterThan(ROW_KEYS.length)
    // The state of both rows as a value first: no key of the row or of the tray is enabled.
    expect(keys.filter((key) => !key.disabled).map((key) => key.dataset.key)).toEqual([])
    for (const key of keys) {
      expect(key).toBeDisabled()
      await person.click(key)
    }
    expect(taps).toEqual([])
  })

  it('give an open tray the room above the dock for its greatest height, and take it away as the tray shuts', () => {
    const props = {
      surface: 'ios',
      latch: NO_LATCH,
      keysOff: false,
      origin: () => ({ session: 'session', take: 1 }),
      onKey: () => undefined,
      control,
      stop: null,
      trayId: 'tray',
      onTray: () => undefined,
      tray: null
    } as const
    const shown = render(<TerminalDock {...props} trayOpener={document.createElement('button')} />)
    const element = shown.container.querySelector<HTMLElement>('.ms-dock')
    if (element === null) throw new Error('the dock is not in the page')
    // jsdom lays nothing out: the dock's box is given by hand, 300 px below the top of the window.
    vi.spyOn(element, 'getBoundingClientRect').mockImplementation(() => ({
      x: 0,
      y: 300,
      top: 300,
      bottom: 400,
      left: 0,
      right: 320,
      width: 320,
      height: 100,
      toJSON: () => ({})
    }))
    expect(element.style.getPropertyValue('--tray-room'), 'no room is written for a page that is not laid out').toBe('')
    act(() => {
      window.dispatchEvent(new Event('resize'))
    })
    expect(element.style.getPropertyValue('--tray-room')).toBe('300px')
    shown.rerender(<TerminalDock {...props} trayOpener={null} />)
    expect(element.style.getPropertyValue('--tray-room')).toBe('')
  })

  it('call the key handler once for a press while this device holds the control', async () => {
    const person = userEvent.setup()
    const { taps } = dock(false)
    for (const key of Array.from(document.querySelectorAll<HTMLButtonElement>('[data-key]'))) {
      expect(key).toBeEnabled()
      await person.click(key)
    }
    expect(taps.length).toBe(document.querySelectorAll('[data-key]').length)
  })

  it('send nothing to the view from a tap that reaches the handler without the control, and a press and a release with it', () => {
    const escape = ROW_KEYS.find((key) => key.id === 'esc')
    if (escape === undefined) throw new Error('the row has no Escape key')
    const reached: ProgramInput[] = []
    const tap = (held: boolean) => {
      tapKey({
        key: escape,
        locks: { capsLock: false, numLock: false },
        held,
        began: null,
        now: { session: 'session', take: 1 },
        latch: NO_LATCH,
        setLatch: () => undefined,
        takeLatch: () => NO_LATCH,
        toProgram: (input) => {
          reached.push(input)
          return Promise.resolve()
        }
      })
    }
    tap(false)
    expect(reached).toEqual([])
    tap(true)
    expect(reached.map((input) => (input.kind === 'key' ? input.event : input.kind))).toEqual(['press', 'release'])
  })

  it('send nothing from a press that began under another control or another session, and the press and the release from one that began under this', () => {
    const escape = ROW_KEYS.find((key) => key.id === 'esc')
    if (escape === undefined) throw new Error('the row has no Escape key')
    const now = { session: 'session', take: 2 }
    const sent = (began: { readonly session: string; readonly take: number | null } | null): string[] => {
      const reached: string[] = []
      tapKey({
        key: escape,
        locks: { capsLock: false, numLock: false },
        held: true,
        began,
        now,
        latch: NO_LATCH,
        setLatch: () => undefined,
        takeLatch: () => NO_LATCH,
        toProgram: (input) => {
          reached.push(input.kind === 'key' ? input.event : input.kind)
          return Promise.resolve()
        }
      })
      return reached
    }
    expect(sent({ session: 'session', take: 1 }), 'the control was lost and taken again').toEqual([])
    expect(sent({ session: 'session', take: null }), 'the press began where no control was held').toEqual([])
    expect(sent({ session: 'other', take: 2 }), 'another session').toEqual([])
    expect(sent({ session: 'session', take: 2 })).toEqual(['press', 'release'])
    expect(sent(null), 'a tap that no pointer began').toEqual(['press', 'release'])
  })

  it('keep a modifier as it was when its press began under another control', () => {
    const modifier = ROW_KEYS.find((key) => key.modifier === 'ctrl')
    if (modifier === undefined) throw new Error('the row has no Control key')
    const latches: unknown[] = []
    tapKey({
      key: modifier,
      locks: { capsLock: false, numLock: false },
      held: true,
      began: { session: 'session', take: 1 },
      now: { session: 'session', take: 2 },
      latch: NO_LATCH,
      setLatch: (next) => {
        latches.push(next)
      },
      takeLatch: () => NO_LATCH,
      toProgram: () => Promise.resolve()
    })
    expect(latches).toEqual([])
  })

  it('hand the handler what a press began under, read when the finger came down and not when it lifted', async () => {
    let take = 1
    const heard: Array<{ readonly id: string; readonly began: unknown }> = []
    render(
      <TerminalDock
        surface="ios"
        latch={NO_LATCH}
        keysOff={false}
        origin={() => ({ session: 'session', take })}
        onKey={(key, _locks, began) => {
          heard.push({ id: key.id, began })
        }}
        control={control}
        stop={null}
        trayId="tray"
        trayOpener={null}
        onTray={() => undefined}
        tray={null}
      />
    )
    const escape = document.querySelector<HTMLButtonElement>('[data-key="esc"]')
    if (escape === null) throw new Error('the row has no Escape key')
    fireEvent.pointerDown(escape, { pointerId: 1, isPrimary: true, pointerType: 'touch' })
    take = 2
    fireEvent.pointerUp(escape, { pointerId: 1, isPrimary: true, pointerType: 'touch' })
    fireEvent.click(escape)
    expect(heard).toEqual([{ id: 'esc', began: { session: 'session', take: 1 } }])
    // A tap that no pointer began (a key of the keyboard) carries no origin, and a finger that lifted off the key
    // leaves none behind for the next tap.
    heard.length = 0
    fireEvent.click(escape)
    expect(heard).toEqual([{ id: 'esc', began: null }])
    heard.length = 0
    fireEvent.pointerDown(escape, { pointerId: 1, isPrimary: true, pointerType: 'touch' })
    fireEvent.pointerUp(escape, { pointerId: 1, isPrimary: true, pointerType: 'touch', clientX: 500, clientY: 500 })
    fireEvent.click(escape)
    expect(heard).toEqual([{ id: 'esc', began: null }])
  })
})

describe("the composer's facts in the terminal view when the host stops offering a send", () => {
  const TIE = tieRefusals.ties.two_publishers.refusal
  const TIE_NOTICE = `No package is bound to this agent. The host says ${TIE}.`

  /**
   * Opens the terminal view, sends once (its outcome left unconfirmed where `unconfirmed`), and has the host stop
   * offering a send at the next read of the agent, which the host's return to the connection asks for.
   */
  async function sentThenWithdrawn(unconfirmed: boolean): Promise<void> {
    let withdrawn = false
    const { host, person } = await open((port) => ({
      ...port,
      sessionAgents: async (...args: Parameters<typeof port.sessionAgents>) => {
        const read = await port.sessionAgents(...args)
        if (!withdrawn) return read
        const instances = read.instances.instances.map((each) => ({ ...each, plugin_id: null, refusal: TIE }))
        return { ...read, instances: { ...read.instances, instances } }
      }
    }))
    await onTerminal(person)
    if (unconfirmed) host.controls.leaveNextSendUnconfirmed()
    await person.type(await screen.findByLabelText('Message this session'), 'run the migration')
    // Send took Stop's place when the view changed to the terminal: the press waits out the settle time of that change.
    await afterSettleTime()
    await person.click(screen.getByRole('button', { name: 'Send' }))
    await screen.findByTestId('send-state')
    withdrawn = true
    act(() => {
      host.controls.setConnected(false)
    })
    act(() => {
      host.controls.setConnected(true)
    })
    // The field goes with the offer, as it did: what follows is what stays.
    await waitFor(() => {
      expect(screen.queryByLabelText('Message this session')).toBeNull()
    })
  }

  it('keeps the reason and the outcome of the send, and the control that opens the whole form', async () => {
    await sentThenWithdrawn(false)
    expect(screen.getByText(TIE_NOTICE)).toBeInTheDocument()
    expect(screen.getByTestId('send-state')).toBeInTheDocument()
    expect(screen.getByTestId('composer-form')).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Send' })).toBeNull()
  })

  it('keeps an outcome that nobody knows, with the action that belongs to it', async () => {
    await sentThenWithdrawn(true)
    expect(screen.getByTestId('send-state')).toBeInTheDocument()
    expect(screen.getByTestId('composer-send-anyway')).toBeInTheDocument()
    expect(screen.getByTestId('composer-form')).toBeInTheDocument()
  })
})

describe('the tray that a finger draws down', () => {
  const control = {
    id: 'control',
    held: false,
    asking: false,
    disabled: false,
    reason: null,
    reasonId: 'control-reason',
    onTake: () => undefined,
    onRelease: () => undefined
  }

  /** Draws the open tray down by 200 px from its grip and lets the pointer go as `ending` says; returns what the tray did. */
  function drawn(ending: 'pointerUp' | 'pointerCancel'): { readonly closed: boolean[]; readonly transform: string } {
    // jsdom lays nothing out: the tray is 200 px high by hand, so that 200 px is far enough to close it.
    const height = vi.spyOn(HTMLElement.prototype, 'offsetHeight', 'get').mockReturnValue(200)
    try {
      const closed: boolean[] = []
      render(
        <TerminalDock
          surface="ios"
          latch={NO_LATCH}
          keysOff={false}
          origin={() => ({ session: 'session', take: 1 })}
          onKey={() => undefined}
          control={control}
          stop={null}
          trayId="tray"
          trayOpener={document.createElement('button')}
          onTray={(opener) => {
            closed.push(opener === null)
          }}
          tray={null}
        />
      )
      const grip = document.querySelector('.ms-tray-grab')
      const tray = document.querySelector<HTMLElement>('.ms-tray')
      if (grip === null || tray === null) throw new Error('the tray is not in the page')
      fireEvent.pointerDown(grip, { pointerId: 1, isPrimary: true, clientY: 100 })
      fireEvent.pointerMove(grip, { pointerId: 1, isPrimary: true, clientY: 300 })
      expect(tray.style.transform, 'the tray follows the finger').toBe('translateY(200px)')
      fireEvent[ending](grip, { pointerId: 1, isPrimary: true, clientY: 300 })
      return { closed, transform: tray.style.transform }
    } finally {
      height.mockRestore()
    }
  }

  it('closes at the release of a drag that far', () => {
    expect(drawn('pointerUp')).toEqual({ closed: [true], transform: 'translateY(200px)' })
  })

  it('goes back to its place at a cancel of the same drag, and stays open', () => {
    expect(drawn('pointerCancel')).toEqual({ closed: [], transform: '' })
  })
})
