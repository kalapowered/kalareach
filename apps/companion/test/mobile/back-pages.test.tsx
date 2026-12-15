/**
 * The pages that have a Back control of their own answer the platform's Back with that control: the
 * pairing flow of the Computers place, the first run's typed-code page, the first run's page of the
 * account's computers, the account's deletion flow and the terminal's key tray. A page stands in the
 * stack of open surfaces only while it shows. The question that a listed computer's Remove asks is
 * answered by a Back as Keep it answers it.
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
import type { AttemptState, HostRow, PairingView } from '../../src/host/port'
import { MobileApp } from '../../src/mobile/MobileApp'
import { FirstRun } from '../../src/mobile/first-run/FirstRun'
import { NO_LATCH } from '../../src/mobile/model/accessory'
import { TerminalDock } from '../../src/mobile/session/TerminalDock'
import type { AccountView, ListedComputer, MachinesView } from '../../src/model/account'
import { MobileHosts } from './with-reader'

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
    expect(screen.getByTestId('pair-another')).toHaveFocus()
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

const SIGNED_IN: AccountView = {
  state: 'signed_in',
  email: 'sam@example.com',
  name: null,
  usage_readable: false,
  machines_readable: true,
  generation: 'grant-1',
  mark: 'an-account-mark',
  outcome: null
}

const LISTED: ListedComputer = {
  reference: 'listed-reference-1',
  platform: 'macOS',
  mark: '90c1-77aa-02ee-5d13',
  here: false,
  listed_at_ms: new Date(new Date().getFullYear(), 11, 3, 12).getTime()
}

const LISTING: MachinesView = { state: 'listed', generation: 'grant-1', rows: [LISTED] }

describe('the first run’s page of the account’s computers', () => {
  /** The first page of a phone with no computer paired, under the stack, signed in to an account that lists one. */
  function firstPage(): FakeHostControls {
    const { port, controls } = fakeHost()
    controls.setPairing({ sources: { camera: true, photo: true } })
    controls.account.set(SIGNED_IN)
    controls.account.setMachines(LISTING)
    render(
      <AppProvider port={port}>
        <BackStackProvider source={port}>
          <FirstRun surface="android">
            <div data-testid="the-application">The application</div>
          </FirstRun>
        </BackStackProvider>
      </AppProvider>
    )
    return controls
  }

  it('returns to the first page on a Back, as its Back control does, and the next Back leaves', async () => {
    const controls = firstPage()
    await userEvent.click(await screen.findByTestId('see-computers'))
    await screen.findByRole('heading', { name: 'Listed in your account' })

    pressBack(controls)
    expect(controls.appLeft.count).toBe(0)
    expect(await screen.findByRole('heading', { name: 'Pair your computer' })).toBeInTheDocument()
    expect(screen.queryByRole('heading', { name: 'Listed in your account' })).toBeNull()

    // The first page holds no item: a Back there leaves the application.
    pressBack(controls)
    expect(controls.appLeft.count).toBe(1)
  })

  it('returns on a Back while the list is still read, as its Back control does', async () => {
    const controls = firstPage()
    controls.account.holdMachines()
    await userEvent.click(await screen.findByTestId('see-computers'))
    await screen.findByTestId('account-computers-loading')

    pressBack(controls)
    expect(controls.appLeft.count).toBe(0)
    expect(await screen.findByRole('heading', { name: 'Pair your computer' })).toBeInTheDocument()
    expect(screen.queryByTestId('account-computers-loading')).toBeNull()
  })

  it('closes the question of a Remove with the first Back, and the page with the next', async () => {
    const controls = firstPage()
    const user = userEvent.setup()
    await user.click(await screen.findByTestId('see-computers'))
    await user.click(await screen.findByTestId('listed-details-toggle'))
    await user.click(await screen.findByTestId('remove-listed'))
    await screen.findByTestId('remove-listed-ask')

    pressBack(controls)
    expect(screen.queryByTestId('remove-listed-ask')).toBeNull()
    expect(screen.getByRole('heading', { name: 'Listed in your account' })).toBeInTheDocument()
    expect(controls.account.machineRemovals).toEqual([])
    expect(controls.appLeft.count).toBe(0)
    await waitFor(() => {
      expect(document.activeElement).toBe(screen.getByTestId('remove-listed'))
    })

    // The question is gone, so the next Back is the page's own.
    pressBack(controls)
    expect(controls.appLeft.count).toBe(0)
    expect(await screen.findByRole('heading', { name: 'Pair your computer' })).toBeInTheDocument()
  })
})

describe('the Computers place’s listed rows', () => {
  it('closes the question of a Remove on a Back, and sends nothing', async () => {
    const { port, controls } = fakeHost()
    controls.setPairing({ hosts: [{ ...STUDIO, in_use: true, owner: true, in_contact: true }] })
    controls.account.set(SIGNED_IN)
    controls.account.setMachines(LISTING)
    render(
      <AppProvider port={port}>
        <BackStackProvider source={port}>
          <MobileHosts surface="android" connected environmentId={null} />
        </BackStackProvider>
      </AppProvider>
    )
    const user = userEvent.setup()
    await user.click(await screen.findByTestId('listed-details-toggle'))
    await user.click(await screen.findByTestId('remove-listed'))
    await screen.findByTestId('remove-listed-ask')

    pressBack(controls)
    expect(screen.queryByTestId('remove-listed-ask')).toBeNull()
    expect(screen.getByTestId('remove-listed')).toBeInTheDocument()
    expect(controls.account.machineRemovals).toEqual([])
    expect(controls.appLeft.count).toBe(0)
  })
})

const IN_FIVE_MINUTES = Date.now() + 5 * 60_000
const AWAITING: AttemptState = {
  state: 'awaiting_approval',
  value: 'f3c1 46fd',
  expires_at_ms: IN_FIVE_MINUTES,
  rights: ['view'],
  authority: 'answer questions',
  grant_expires_at_ms: null
}
const RECONNECTING: AttemptState = { state: 'reconnecting', value: 'f3c1 46fd', expires_at_ms: IN_FIVE_MINUTES }
const PASTED: Partial<PairingView> = {
  invitation: {
    mode: 'code',
    origin_host: 'reach.kala.to',
    names_another_origin: false,
    rights: null,
    authority: null,
    grant_expires_at_ms: null,
    expires_at_ms: null
  }
}
const PAIRED: AttemptState = {
  state: 'paired',
  host: { name: 'studio', owner: false, authority: 'answer questions', grant_expires_at_ms: null }
}

function attempt(controls: FakeHostControls, change: Partial<PairingView>): void {
  act(() => {
    controls.setPairing(change)
  })
}

/**
 * Each page of a pairing that ends with a stop of its own: the page, its state, its heading and its
 * stop control. The first run and the Computers place's column draw the same three.
 */
const PAGES = [
  ['the wait for an approval', { state: AWAITING }, 'Type this value on your computer', 'stop-waiting'],
  ['the reconnection', { state: RECONNECTING }, 'Type this value on your computer', 'stop-waiting'],
  ['a pasted invitation', PASTED, 'Pair with this code?', 'cancel-invitation']
] as const

describe('the first run’s pages that a person can cancel', () => {
  /** The first run on Android with nothing paired, on its first page. */
  async function startFirstRun(): Promise<FakeHostControls> {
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
    await screen.findByRole('heading', { name: 'Pair your computer' })
    return controls
  }

  it.each(PAGES)('stops %s on a Back, as its own control does, and the next Back leaves', async (_page, change, title) => {
    const controls = await startFirstRun()
    attempt(controls, change)
    await screen.findByRole('heading', { name: title })

    pressBack(controls)
    expect(await screen.findByRole('heading', { name: 'Pair your computer' })).toBeInTheDocument()
    expect(controls.stops.count).toBe(1)
    expect(controls.appLeft.count).toBe(0)

    // The first page holds no item: a Back there leaves the application.
    pressBack(controls)
    expect(controls.appLeft.count).toBe(1)
  })

  it('asks for one stop where a Back and the page’s own control come while the stop is out', async () => {
    const controls = await startFirstRun()
    attempt(controls, { state: AWAITING })
    const stopControl = await screen.findByTestId('stop-waiting')
    const held = controls.holdStop()

    pressBack(controls)
    expect(controls.stops.count).toBe(1)
    await userEvent.click(stopControl)
    expect(controls.stops.count).toBe(1)
    act(() => {
      held.answer()
    })
    expect(await screen.findByRole('heading', { name: 'Pair your computer' })).toBeInTheDocument()
    expect(controls.stops.count).toBe(1)
    expect(controls.appLeft.count).toBe(0)
  })

  it('stands one item for the page, so that the third Back while its stop is out leaves, once', async () => {
    const controls = await startFirstRun()
    attempt(controls, { state: AWAITING })
    const stopControl = await screen.findByTestId('stop-waiting')
    controls.holdStop()

    // The stop is out. The first Back asks it. The second finds the page's item marked: it asks for
    // nothing and leaves nothing. A page that stood two items would spend the third Back as well.
    pressBack(controls)
    expect(controls.stops.count).toBe(1)
    expect(stopControl).toHaveAttribute('aria-disabled', 'true')
    pressBack(controls)
    expect(controls.stops.count).toBe(1)
    expect(controls.appLeft.count).toBe(0)

    // The third finds no item, and does what a Back does at a page with none.
    pressBack(controls)
    expect(controls.stops.count).toBe(1)
    expect(controls.appLeft.count).toBe(1)
  })

  it.each(PAGES)(
    'asks for %s’s stop anew on a Back once the computer has refused it, and never leaves',
    async (_page, change, title, stopTestId) => {
      const controls = await startFirstRun()
      attempt(controls, change)
      await screen.findByRole('heading', { name: title })
      const stopControl = screen.getByTestId(stopTestId)
      const held = controls.holdStop()

      // The stop is out: a second Back asks for nothing more, and leaves nothing.
      pressBack(controls)
      expect(controls.stops.count).toBe(1)
      expect(stopControl).toHaveAttribute('aria-disabled', 'true')
      pressBack(controls)
      expect(controls.stops.count).toBe(1)
      expect(controls.appLeft.count).toBe(0)

      // The computer refuses it: the page stays, its control works again, and the next Back asks anew.
      await act(async () => {
        held.refuse('The computer did not answer.')
        await Promise.resolve()
      })
      await waitFor(() => {
        expect(screen.getByTestId(stopTestId)).toHaveAttribute('aria-disabled', 'false')
      })
      expect(screen.getByRole('heading', { name: title })).toBeInTheDocument()
      expect(controls.appLeft.count).toBe(0)

      pressBack(controls)
      expect(controls.stops.count).toBe(2)
      expect(await screen.findByRole('heading', { name: 'Pair your computer' })).toBeInTheDocument()
      expect(controls.appLeft.count).toBe(0)
    }
  )

  it('gives no answer to the question about notifications on a Back, and the Back leaves', async () => {
    const controls = await startFirstRun()
    attempt(controls, { state: PAIRED, hosts: [STUDIO] })
    await userEvent.click(await screen.findByRole('button', { name: 'Set up notifications' }))
    await screen.findByRole('heading', { name: 'Tell me when an agent needs me' })

    // A Back answers no question for a person: nothing is turned on, the question stays, and with no
    // page below it the application goes to the background.
    pressBack(controls)
    expect(controls.appLeft.count).toBe(1)
    expect(controls.pushEnabled).toEqual([])
    expect(screen.getByRole('heading', { name: 'Tell me when an agent needs me' })).toBeInTheDocument()
    expect(screen.queryByTestId('the-application')).toBeNull()
  })
})

describe('the Computers place’s pairing column', () => {
  /** The Computers place on Android with one computer paired, on the column that pairs another. */
  async function openColumn(): Promise<FakeHostControls> {
    const { port, controls } = fakeHost()
    render(
      <AppProvider port={port}>
        <BackStackProvider source={port}>
          <MobileApp surface="android" storage={null} />
        </BackStackProvider>
      </AppProvider>
    )
    attempt(controls, { hosts: [STUDIO] })
    await userEvent.click(await screen.findByRole('button', { name: 'Computers' }))
    await userEvent.click(await screen.findByTestId('pair-another'))
    await screen.findByRole('heading', { name: 'Pair another computer' })
    return controls
  }

  it.each(PAGES)(
    'stops %s on a Back, as its own control does, and the next Back returns to the computers',
    async (_page, change, title) => {
      const controls = await openColumn()
      attempt(controls, change)
      await screen.findByRole('heading', { name: title })

      pressBack(controls)
      expect(await screen.findByRole('heading', { name: 'Pair another computer' })).toBeInTheDocument()
      expect(controls.stops.count).toBe(1)
      expect(controls.appLeft.count).toBe(0)

      // The column's own item is below the page's: it takes the computers' place back.
      pressBack(controls)
      expect(await screen.findByTestId('computer-cards')).toBeInTheDocument()
      expect(screen.queryByTestId('pairing-back')).toBeNull()
      expect(controls.stops.count).toBe(1)
      expect(controls.appLeft.count).toBe(0)
    }
  )

  it.each(PAGES)(
    'asks for %s’s stop anew on a Back once the computer has refused it, and never leaves',
    async (_page, change, title, stopTestId) => {
      const controls = await openColumn()
      attempt(controls, change)
      await screen.findByRole('heading', { name: title })
      const stopControl = screen.getByTestId(stopTestId)
      const held = controls.holdStop()

      // The stop is out: a second Back asks for nothing more and does not return to the computers.
      pressBack(controls)
      expect(controls.stops.count).toBe(1)
      expect(stopControl).toHaveAttribute('aria-disabled', 'true')
      pressBack(controls)
      expect(controls.stops.count).toBe(1)
      expect(controls.appLeft.count).toBe(0)
      expect(screen.queryByTestId('computer-cards')).toBeNull()

      await act(async () => {
        held.refuse('The computer did not answer.')
        await Promise.resolve()
      })
      await waitFor(() => {
        expect(screen.getByTestId(stopTestId)).toHaveAttribute('aria-disabled', 'false')
      })
      expect(screen.getByRole('heading', { name: title })).toBeInTheDocument()

      pressBack(controls)
      expect(controls.stops.count).toBe(2)
      expect(await screen.findByRole('heading', { name: 'Pair another computer' })).toBeInTheDocument()
      expect(controls.appLeft.count).toBe(0)
    }
  )

  it('asks for no stop on the confirmation of a pairing, which has no stop item', async () => {
    const controls = await openColumn()
    attempt(controls, { state: PAIRED })
    await screen.findByRole('heading', { name: 'Paired with studio' })

    pressBack(controls)
    expect(controls.stops.count).toBe(0)
    expect(controls.appLeft.count).toBe(0)
  })
})

describe('the Computers place’s question about forgetting a computer', () => {
  it('is answered by a Back as Keep it answers it: nothing is forgotten, the cards stay, and the next Back leaves', async () => {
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
    await userEvent.click(await screen.findByTestId('computer-details-toggle'))
    await userEvent.click(await screen.findByTestId('forget-host'))
    expect(await screen.findByTestId('forget-host-ask')).toBeInTheDocument()

    pressBack(controls)
    await waitFor(() => {
      expect(screen.queryByTestId('forget-host-ask')).toBeNull()
    })
    expect(screen.getByTestId('computer-cards')).toBeInTheDocument()
    expect(screen.getByTestId('forget-host')).toHaveFocus()
    expect(controls.appLeft.count).toBe(0)
  })

  it('stands only while the question shows: a computer that leaves the list takes the question’s Back with it', async () => {
    const { port, controls } = fakeHost()
    render(
      <AppProvider port={port}>
        <BackStackProvider source={port}>
          <MobileApp surface="android" storage={null} />
        </BackStackProvider>
      </AppProvider>
    )
    const GARDEN: HostRow = { ...STUDIO, reference: 'garden-reference', name: 'garden', mark: '9b2e-77d1-0a4c-5f10' }
    attempt(controls, { hosts: [STUDIO, GARDEN] })
    await userEvent.click(await screen.findByRole('button', { name: 'Computers' }))
    await userEvent.click(await screen.findByRole('button', { name: 'Details of studio' }))
    await userEvent.click(await screen.findByTestId('forget-host'))
    expect(await screen.findByTestId('forget-host-ask')).toBeInTheDocument()

    // The list loses the computer that is asked about: the question goes, and so does its item.
    attempt(controls, { hosts: [GARDEN] })
    await waitFor(() => {
      expect(screen.queryByTestId('forget-host-ask')).toBeNull()
    })
    expect(screen.getByTestId('computer-cards')).toBeInTheDocument()

    // With no question and no page open, the Back is the place's own and leaves the application.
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

  it('closes an unsettled deletion on the Back that comes after the look at it has ended, not before', () => {
    const { port, controls } = fakeHost()
    const unsettled = flowAt({ name: 'unsettled' })
    const looking: DeletionFlow = { ...unsettled, checking: true }
    const tree = (flow: DeletionFlow): ReactNode => (
      <BackStackProvider source={port}>
        <DeleteAccount flow={flow} surface="android" />
      </BackStackProvider>
    )
    const shown = render(tree(looking))
    // While a look is out the step can be neither closed nor left: this Back changes nothing, and is spent.
    pressBack(controls)
    expect(unsettled.spies.giveUp).not.toHaveBeenCalled()
    expect(controls.appLeft.count).toBe(0)
    // The look ends: the step is another screen, so the next Back is for it and not passed on.
    shown.rerender(tree(unsettled))
    pressBack(controls)
    expect(unsettled.spies.giveUp).toHaveBeenCalledTimes(1)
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
  function dock(trayOpen: boolean, onTray: (opener: HTMLButtonElement | null) => void): FakeHostControls {
    const { port, controls } = fakeHost()
    render(
      <BackStackProvider source={port}>
        <TerminalDock
          surface="android"
          latch={NO_LATCH}
          keysOff={false}
          origin={() => ({ session: 'session', take: 1 })}
          onKey={() => undefined}
          control={control}
          stop={null}
          trayId="tray"
          trayOpener={trayOpen ? document.createElement('button') : null}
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
    expect(onTray).toHaveBeenCalledWith(null)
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
