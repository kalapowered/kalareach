/**
 * The pages that have a Back control of their own answer the platform's Back with that control: the
 * pairing flow of the Computers place, the first run's typed-code page, the account's deletion flow
 * and the terminal's key tray. A page stands in the stack of open surfaces only while it shows.
 *
 * The stand-in host delivers the Back, as the native side does on Android.
 */

import { act, cleanup, render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import type { ReactNode } from 'react'
import { afterEach, describe, expect, it, vi } from 'vitest'

import { AppProvider } from '../../src/app/state'
import { BackStackProvider } from '../../src/components/back-stack'
import { DeleteAccount, type DeletionFlow, type DeletionStep } from '../../src/components/DeleteAccount'
import { fakeHost, type FakeHostControls } from '../../src/host/fake'
import type { HostRow } from '../../src/host/port'
import { MobileApp } from '../../src/mobile/MobileApp'
import { FirstRun } from '../../src/mobile/first-run/FirstRun'
import { NO_LATCH } from '../../src/mobile/model/accessory'
import { TerminalDock } from '../../src/mobile/session/TerminalDock'

afterEach(() => {
  cleanup()
})

const STUDIO: HostRow = {
  reference: 'studio-reference',
  in_use: false,
  name: 'studio',
  mark: '3fa9-1c07-b2e4-77ab',
  owner: false,
  authority: 'view sessions',
  grant_expires_at_ms: null,
  in_contact: null
}

/** Presses the platform's Back, as the host delivers it to the page. */
function pressBack(controls: FakeHostControls): void {
  act(() => {
    controls.pressBack()
  })
}

describe('the pairing flow of the Computers place', () => {
  it('returns to the computers on a Back, as its own control does, and leaves nothing', async () => {
    const { port, controls } = fakeHost()
    render(
      <AppProvider port={port}>
        <BackStackProvider source={port}>
          <MobileApp surface="android" storage={null} />
        </BackStackProvider>
      </AppProvider>
    )
    act(() => {
      controls.setPairing({ hosts: [STUDIO] })
    })
    await userEvent.click(await screen.findByRole('button', { name: 'Computers' }))
    await userEvent.click(await screen.findByTestId('pair-another'))
    expect(await screen.findByTestId('pairing-back')).toBeInTheDocument()

    pressBack(controls)
    await waitFor(() => {
      expect(screen.queryByTestId('pairing-back')).toBeNull()
    })
    expect(await screen.findByTestId('computer-cards')).toBeInTheDocument()
    expect(controls.appLeft.count).toBe(0)
  })
})

describe('the first run’s typed-code page', () => {
  it('returns to the first page on a Back, as its Back control does, and the next Back leaves', async () => {
    const { port, controls } = fakeHost()
    controls.setPairing({ sources: { camera: true, photo: true } })
    render(
      <AppProvider port={port}>
        <BackStackProvider source={port}>
          <FirstRun surface="android">
            <div data-testid="the-application">The application</div>
          </FirstRun>
        </BackStackProvider>
      </AppProvider>
    )
    await userEvent.click(await screen.findByRole('button', { name: 'Enter code' }))
    await screen.findByLabelText('Pairing code')

    pressBack(controls)
    expect(await screen.findByRole('button', { name: 'Enter code' })).toBeInTheDocument()
    expect(screen.queryByLabelText('Pairing code')).toBeNull()
    expect(controls.appLeft.count).toBe(0)

    // The first page holds no item: a Back there leaves the application.
    pressBack(controls)
    expect(controls.appLeft.count).toBe(1)
  })
})

describe('the account’s deletion flow', () => {
  /** The flow at a step, with a spy for each control that a step can offer. */
  function flowAt(step: DeletionStep): DeletionFlow & {
    readonly spies: Record<'cancel' | 'back' | 'giveUp' | 'finish', ReturnType<typeof vi.fn>>
  } {
    const spies = { cancel: vi.fn(), back: vi.fn(), giveUp: vi.fn(), finish: vi.fn() }
    return {
      step,
      open: true,
      preview: null,
      code: '',
      codeSure: true,
      checking: false,
      refusal: null,
      said: null,
      begin: vi.fn(),
      cancel: spies.cancel,
      setCode: vi.fn(),
      sendCode: vi.fn(),
      confirm: vi.fn(),
      acknowledgeAll: vi.fn(),
      back: spies.back,
      checkAgain: vi.fn(),
      giveUp: spies.giveUp,
      finish: spies.finish,
      spies
    }
  }

  const ORGANISATIONS = [{ organisation_id: 'org-1', name: 'Acme', members: 4 }]

  it.each([
    [{ name: 'reading' }, 'cancel'],
    [{ name: 'failed' }, 'cancel'],
    [{ name: 'read' }, 'cancel'],
    [{ name: 'code' }, 'cancel'],
    [{ name: 'acknowledge', organisations: ORGANISATIONS }, 'back'],
    [{ name: 'unsettled' }, 'giveUp'],
    [{ name: 'result', progress: 'done' }, 'finish']
  ] as [DeletionStep, 'cancel' | 'back' | 'giveUp' | 'finish'][])(
    'does at %j what the step’s own control does: %s, and nothing else',
    (step, control) => {
      const { port, controls } = fakeHost()
      const flow = flowAt(step)
      render(
        <BackStackProvider source={port}>
          <DeleteAccount flow={flow} surface="android" />
        </BackStackProvider>
      )
      pressBack(controls)
      for (const [name, spy] of Object.entries(flow.spies)) {
        expect(spy, name).toHaveBeenCalledTimes(name === control ? 1 : 0)
      }
      expect(controls.appLeft.count).toBe(0)
    }
  )

  it('changes nothing where a confirmation is out, which has no control, and does not leave', () => {
    const { port, controls } = fakeHost()
    const flow = flowAt({ name: 'confirming' })
    render(
      <BackStackProvider source={port}>
        <DeleteAccount flow={flow} surface="android" />
      </BackStackProvider>
    )
    pressBack(controls)
    for (const [name, spy] of Object.entries(flow.spies)) {
      expect(spy, name).not.toHaveBeenCalled()
    }
    expect(controls.appLeft.count).toBe(0)
  })

  it('goes from the organisations back to the code, and the next Back cancels at the code', () => {
    const { port, controls } = fakeHost()
    const acknowledging = flowAt({ name: 'acknowledge', organisations: ORGANISATIONS })
    const atTheCode = flowAt({ name: 'code' })
    const tree = (flow: DeletionFlow): ReactNode => (
      <BackStackProvider source={port}>
        <DeleteAccount flow={flow} surface="android" />
      </BackStackProvider>
    )
    const shown = render(tree(acknowledging))
    pressBack(controls)
    expect(acknowledging.spies.back).toHaveBeenCalledTimes(1)
    // The step has changed in the same surface: the next Back is for the code, not passed on.
    shown.rerender(tree(atTheCode))
    pressBack(controls)
    expect(atTheCode.spies.cancel).toHaveBeenCalledTimes(1)
    expect(controls.appLeft.count).toBe(0)
  })

  it('leaves no item behind once the flow is gone', () => {
    const { port, controls } = fakeHost()
    const shown = render(
      <BackStackProvider source={port}>
        <DeleteAccount flow={flowAt({ name: 'code' })} surface="android" />
      </BackStackProvider>
    )
    shown.rerender(
      <BackStackProvider source={port}>
        <p>Account</p>
      </BackStackProvider>
    )
    pressBack(controls)
    expect(controls.appLeft.count).toBe(1)
  })
})

describe('the terminal’s key tray', () => {
  const control = {
    id: 'control',
    held: false,
    asking: false,
    disabled: false,
    reason: null,
    reasonId: 'control-reason',
    reasonTestId: null,
    onTake: () => undefined,
    onRelease: () => undefined
  }

  /** The dock under the stack, with the tray open or shut. */
  function dock(trayOpen: boolean, onTray: (open: boolean) => void): FakeHostControls {
    const { port, controls } = fakeHost()
    render(
      <BackStackProvider source={port}>
        <TerminalDock
          surface="android"
          latch={NO_LATCH}
          keysOff={false}
          onKey={() => undefined}
          control={control}
          stop={null}
          thin={null}
          trayId="tray"
          trayOpen={trayOpen}
          onTray={onTray}
          tray={null}
        />
      </BackStackProvider>
    )
    return controls
  }

  it('closes the tray on a Back, once, and leaves nothing', () => {
    const onTray = vi.fn()
    const controls = dock(true, onTray)
    pressBack(controls)
    expect(onTray).toHaveBeenCalledTimes(1)
    expect(onTray).toHaveBeenCalledWith(false)
    expect(controls.appLeft.count).toBe(0)
  })

  it('stands in no way of a Back while it is shut: the Back leaves', () => {
    const onTray = vi.fn()
    const controls = dock(false, onTray)
    pressBack(controls)
    expect(onTray).not.toHaveBeenCalled()
    expect(controls.appLeft.count).toBe(1)
  })
})
