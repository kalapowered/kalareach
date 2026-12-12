/**
 * The computers the account lists, on a phone that has paired none. A person sees them before any
 * pairing: every state is one line and one way on, Back returns to the first screen, and no control
 * of the screen reaches pairing or changes a pairing.
 */

import { act, cleanup, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, describe, expect, it, vi } from 'vitest'

import { AppProvider } from '../../src/app/state'
import { fakeHost, type FakeHostControls } from '../../src/host/fake'
import type { AttemptState, HostPort } from '../../src/host/port'
import type { AccountView, ListedComputer, MachinesView } from '../../src/model/account'
import { FirstRun } from '../../src/mobile/first-run/FirstRun'

afterEach(() => {
  cleanup()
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

const SIGNED_OUT: AccountView = { state: 'signed_out', outcome: null }

const ROW: ListedComputer = {
  reference: 'listed-reference-1',
  platform: 'macOS',
  mark: '90c1-77aa-02ee-5d13',
  here: false,
  listed_at_ms: new Date(new Date().getFullYear(), 11, 3, 12).getTime()
}

const AWAITING: AttemptState = {
  state: 'awaiting_approval',
  value: 'f3c1 46fd',
  expires_at_ms: Date.now() + 5 * 60_000,
  rights: ['view'],
  authority: 'answer questions',
  grant_expires_at_ms: null
}

const IDLE: AttemptState = { state: 'idle' }

function listing(rows: readonly ListedComputer[]): MachinesView {
  return { state: 'listed', generation: 'grant-1', rows }
}

/**
 * A phone with no host paired, at its first screen, with the account as given. A read of the
 * account's computers answers `machines` where a case gives one, and what the stand-in gives
 * otherwise (an empty list for a signed-in account).
 */
function start(
  account: AccountView,
  machines?: MachinesView
): { port: HostPort; controls: FakeHostControls } {
  const { port, controls } = fakeHost()
  controls.setPairing({ sources: { camera: true, photo: true } })
  controls.account.set(account)
  if (machines !== undefined) controls.account.setMachines(machines)
  render(
    <AppProvider port={port}>
      <FirstRun surface="ios">
        <div data-testid="the-application">The application</div>
      </FirstRun>
    </AppProvider>
  )
  return { port, controls }
}

/** The first screen's quiet button, pressed. */
async function open(): Promise<ReturnType<typeof userEvent.setup>> {
  const user = userEvent.setup()
  await user.click(await screen.findByTestId('see-computers'))
  return user
}

async function heading(name: string): Promise<HTMLElement> {
  return screen.findByRole('heading', { name })
}

describe('the first screen', () => {
  it('has one quiet button for the account, and Back returns to it with that button in focus', async () => {
    start(SIGNED_OUT)
    expect(await screen.findByRole('button', { name: "See your account's computers" })).toBeInTheDocument()
    const user = await open()
    await heading("Sign in to see your account's computers.")
    await user.click(screen.getByTestId('account-computers-back'))
    await heading('Pair your computer')
    await waitFor(() => {
      expect(document.activeElement).toBe(screen.getByTestId('see-computers'))
    })
    expect(screen.getByRole('button', { name: 'Scan code' })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Enter code' })).toBeInTheDocument()
  })

  it('moves focus to the heading when the screen opens', async () => {
    start(SIGNED_IN, listing([ROW]))
    await open()
    const title = await heading('Listed in your account')
    await waitFor(() => {
      expect(document.activeElement).toBe(title)
    })
  })
})

describe('every state of the screen has one line and one way on, and Back', () => {
  it('(1) says it is busy while the list is read, with no heading and with Back', async () => {
    const { controls } = start(SIGNED_IN)
    controls.account.holdMachines()
    await open()
    const busy = await screen.findByTestId('account-computers-loading')
    expect(busy.getAttribute('aria-busy')).toBe('true')
    const page = screen.getByRole('main')
    expect(page).toContainElement(busy)
    expect(within(page).queryByRole('heading')).toBeNull()
    expect(within(page).getByRole('button', { name: 'Back' })).toBeInTheDocument()
  })

  it('(2) asks a signed out phone to sign in, and an ended sign-in too', async () => {
    const { controls } = start(SIGNED_OUT)
    await open()
    await heading("Sign in to see your account's computers.")
    expect(screen.getByRole('button', { name: 'Sign in' })).toBeInTheDocument()
    expect(screen.queryByTestId('account-who')).toBeNull()
    act(() => {
      controls.account.set({ state: 'ended' })
    })
    await heading("Sign in to see your account's computers.")
    expect(screen.getByRole('button', { name: 'Sign in' })).toBeInTheDocument()
  })

  it('(2) shows the line and Sign in for a view that could not be read, not a busy screen', async () => {
    start({ state: 'unreadable' })
    await open()
    await heading("Sign in to see your account's computers.")
    expect(screen.getByRole('button', { name: 'Sign in' })).toBeInTheDocument()
    expect(screen.queryByTestId('account-computers-loading')).toBeNull()
  })

  it('(3) says Signing in with Cancel, and Cancel returns to the first line with nothing changed', async () => {
    const { controls } = start(SIGNED_OUT)
    const user = await open()
    await user.click(await screen.findByRole('button', { name: 'Sign in' }))
    await heading('Signing in')
    expect(controls.account.signIns).toBe(1)
    expect(screen.getByRole('button', { name: 'Back' })).toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: 'Cancel' }))
    await heading("Sign in to see your account's computers.")
    expect(screen.getByRole('button', { name: 'Sign in' })).toBeInTheDocument()
    expect(screen.queryByTestId('account-note')).toBeNull()
  })

  it('(3) offers no Cancel once the answer is being exchanged', async () => {
    const { controls } = start(SIGNED_OUT)
    await open()
    act(() => {
      controls.account.set({ state: 'finishing' })
    })
    await heading('Signing in')
    expect(screen.queryByRole('button', { name: 'Cancel' })).toBeNull()
    expect(screen.getByRole('button', { name: 'Back' })).toBeInTheDocument()
  })

  it('(3) says once that a sign-in did not work, and Sign in is still the way on', async () => {
    const { controls } = start(SIGNED_OUT)
    const user = await open()
    await user.click(await screen.findByRole('button', { name: 'Sign in' }))
    act(() => {
      controls.account.finishSignIn({ state: 'signed_out', outcome: 'port_busy' })
    })
    await heading("Sign in to see your account's computers.")
    expect((await screen.findByTestId('account-note')).textContent).toBe(
      'Another app is using port 8765, which signing in needs. Close it and try again.'
    )
    expect(screen.getByRole('button', { name: 'Sign in' })).toBeInTheDocument()
  })

  it('shows the existing sentence, with Back only, where no sign-in can be offered', async () => {
    start({ state: 'unavailable', reason: 'no_returning_browser' })
    await open()
    await heading('Signing in needs a browser that can return you to KalaReach, such as a current Chrome.')
    expect(screen.queryByRole('button', { name: 'Sign in' })).toBeNull()
    expect(screen.getByRole('button', { name: 'Back' })).toBeInTheDocument()
  })

  it('(4) asks a sign-in from before the feature to sign in again while the read has not answered, and never shows an empty list', async () => {
    const { controls } = start({ ...SIGNED_IN, machines_readable: false })
    controls.account.holdMachines()
    await open()
    await heading("Sign in again to see your account's computers.")
    await waitFor(() => {
      expect(controls.account.machineReads).toBe(1)
    })
    expect(screen.getByRole('button', { name: 'Sign in' })).toBeInTheDocument()
    expect(screen.queryByTestId('account-computers-loading')).toBeNull()
    expect(screen.queryByText('No computers are listed.')).toBeNull()
    expect(screen.queryByTestId('listed-cards')).toBeNull()
  })

  it('(4) asks a sign-in from before the feature to sign in again when the service says it has no scope', async () => {
    start({ ...SIGNED_IN, machines_readable: false }, { state: 'no_scope' })
    await open()
    await heading("Sign in again to see your account's computers.")
    expect(screen.getByRole('button', { name: 'Sign in' })).toBeInTheDocument()
  })

  it('(5) says the service lists no computers when it has answered so, whatever the sign-in’s flag says', async () => {
    start({ ...SIGNED_IN, machines_readable: false }, { state: 'not_offered' })
    await open()
    await heading('This service does not list computers.')
    expect(screen.queryByRole('button', { name: 'Sign in' })).toBeNull()
    expect(screen.getByRole('button', { name: 'Back' })).toBeInTheDocument()
  })

  it('(6) says a read failed, with Try again, when it has answered so, whatever the sign-in’s flag says', async () => {
    start({ ...SIGNED_IN, machines_readable: false }, { state: 'could_not_read' })
    await open()
    await heading("Could not read your account's computers.")
    expect(screen.getByRole('button', { name: 'Try again' })).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Sign in' })).toBeNull()
  })

  it('(4) follows the service when it says the sign-in has no scope', async () => {
    start(SIGNED_IN, { state: 'no_scope' })
    await open()
    await heading("Sign in again to see your account's computers.")
    expect(screen.getByRole('button', { name: 'Sign in' })).toBeInTheDocument()
  })

  it('(5) says that the service lists no computers, with Back as the way on', async () => {
    start(SIGNED_IN, { state: 'not_offered' })
    await open()
    await heading('This service does not list computers.')
    expect(screen.getByRole('button', { name: 'Back' })).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Sign in' })).toBeNull()
  })

  it('(6) says a read failed and reads again on Try again', async () => {
    const { controls } = start(SIGNED_IN)
    controls.account.holdMachines()
    const user = await open()
    await waitFor(() => {
      expect(controls.account.machineReads).toBe(1)
    })
    act(() => {
      controls.account.answerMachines(0, { state: 'could_not_read' })
    })
    await heading("Could not read your account's computers.")
    await user.click(screen.getByRole('button', { name: 'Try again' }))
    await waitFor(() => {
      expect(controls.account.machineReads).toBe(2)
    })
    expect(screen.queryByRole('button', { name: 'Try again' })).toBeNull()
    act(() => {
      controls.account.answerMachines(1, listing([ROW]))
    })
    await heading('Listed in your account')
  })

  it('(6) says a read failed, with Try again, when it answers signed out under a sign-in that stands', async () => {
    const { controls } = start(SIGNED_IN, { state: 'signed_out' })
    const user = await open()
    await heading("Could not read your account's computers.")
    expect(screen.queryByTestId('account-computers-loading')).toBeNull()
    await user.click(screen.getByRole('button', { name: 'Try again' }))
    await waitFor(() => {
      expect(controls.account.machineReads).toBe(2)
    })
    // The same answer again: the screen says it once more and keeps the way on.
    await heading("Could not read your account's computers.")
    controls.account.setMachines(listing([ROW]))
    await user.click(await screen.findByRole('button', { name: 'Try again' }))
    await heading('Listed in your account')
  })

  it('(6) says a read that was rejected could not be done', async () => {
    const { controls } = start(SIGNED_IN)
    controls.account.failMachines()
    await open()
    await heading("Could not read your account's computers.")
    expect(screen.getByRole('button', { name: 'Try again' })).toBeInTheDocument()
  })

  it('(7) says none are listed, and how a computer comes to be', async () => {
    start(SIGNED_IN, listing([]))
    await open()
    await heading('No computers are listed.')
    expect(screen.getByTestId('none-listed-line').textContent).toBe(
      'In a terminal on your computer, run kr account sign-in.'
    )
    expect(screen.getByRole('button', { name: 'Back' })).toBeInTheDocument()
  })

  it('(8) lists the rows the Computers place draws, then how to pair', async () => {
    start(SIGNED_IN, listing([ROW]))
    await open()
    await heading('Listed in your account')
    expect(screen.getByTestId('listed-card')).toHaveTextContent('macOS · Not paired on this phone')
    expect(screen.getByTestId('listed-pair-line')).toHaveTextContent('On that computer, run kr pair.')
  })

  it('(8) tells two rows of one platform apart, in what they say and in the names of their controls', async () => {
    const second: ListedComputer = { ...ROW, reference: 'listed-reference-2', mark: '5e2d-14b0-9a31-c7f2' }
    start(SIGNED_IN, listing([ROW, second]))
    const user = await open()
    await heading('Listed in your account')
    const cards = screen.getAllByTestId('listed-card')
    expect(cards).toHaveLength(2)
    expect(new Set(cards.map((card) => card.textContent)).size).toBe(2)
    expect(screen.getByRole('button', { name: 'Details of macOS 90c1' })).toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: 'Details of macOS 5e2d' }))
    expect(screen.getByRole('button', { name: 'Remove macOS 5e2d' })).toBeInTheDocument()
  })

  it.each([
    ['the list is read', null, null],
    ['no scope', { state: 'no_scope' }, "Sign in again to see your account's computers."],
    ['not offered', { state: 'not_offered' }, 'This service does not list computers.'],
    ['a read that failed', { state: 'could_not_read' }, "Could not read your account's computers."],
    ['none listed', listing([]), 'No computers are listed.'],
    ['computers listed', listing([ROW]), 'Listed in your account']
  ] as const)(
    '(9) names the account and offers Sign out while %s, and Sign out returns to the first line',
    async (_state, answer, title) => {
      const { controls } = start({ ...SIGNED_IN, name: 'Sam' }, answer ?? undefined)
      if (answer === null) controls.account.holdMachines()
      const user = await open()
      if (title === null) await screen.findByTestId('account-computers-loading')
      else await heading(title)
      expect(screen.getByTestId('account-who').textContent).toBe('Sam')
      await user.click(screen.getByRole('button', { name: 'Sign out' }))
      await heading("Sign in to see your account's computers.")
      expect(screen.queryByTestId('account-who')).toBeNull()
    }
  )

  it('(9) says a sign-out that did not go while the list is read, keeps the account and Sign out, and keeps the line when the list is drawn', async () => {
    const said = 'KalaReach could not remove the sign-in from this phone. Try again.'
    const { controls } = start({ ...SIGNED_IN, name: 'Sam' })
    controls.account.holdMachines()
    controls.account.failSignOut()
    const user = await open()
    await screen.findByTestId('account-computers-loading')
    await user.click(screen.getByRole('button', { name: 'Sign out' }))
    const line = await screen.findByTestId('account-note')
    expect(line.textContent).toBe(said)
    expect(line.getAttribute('role')).toBe('status')
    // The read is still out, and no busy element holds the sentence: a screen reader that holds back
    // what a busy element holds would hold it back until the read ends.
    expect(screen.getByTestId('account-computers-loading').getAttribute('aria-busy')).toBe('true')
    expect(line.closest('[aria-busy="true"]')).toBeNull()
    expect(screen.getByTestId('account-who').textContent).toBe('Sam')
    expect(screen.getByRole('button', { name: 'Sign out' })).toBeInTheDocument()
    act(() => {
      controls.account.answerMachines(0, listing([ROW]))
    })
    await heading('Listed in your account')
    expect(screen.getByTestId('account-note').textContent).toBe(said)
    expect(screen.getByTestId('account-who').textContent).toBe('Sam')
  })
})

describe('an invitation or a native state that arrives while the list shows', () => {
  it('takes the screen, and the first screen returns after it', async () => {
    const { controls } = start(SIGNED_IN, listing([ROW]))
    await open()
    await heading('Listed in your account')
    act(() => {
      controls.setPairing({ state: AWAITING })
    })
    await heading('Type this value on your computer')
    expect(screen.queryByTestId('listed-cards')).toBeNull()
    act(() => {
      controls.setPairing({ state: IDLE })
    })
    await heading('Pair your computer')
    expect(screen.queryByTestId('listed-cards')).toBeNull()
  })

  it('takes the screen for an invitation that arrives, and the list does not stay under it', async () => {
    const { controls } = start(SIGNED_IN, listing([ROW]))
    await open()
    await heading('Listed in your account')
    act(() => {
      controls.setPairing({
        invitation: {
          mode: 'code',
          origin_host: 'reach.kala.to',
          names_another_origin: false,
          rights: null,
          authority: null,
          grant_expires_at_ms: null,
          expires_at_ms: null
        }
      })
    })
    await heading('Pair with this code?')
    expect(screen.queryByTestId('listed-cards')).toBeNull()
    expect(screen.queryByTestId('account-who')).toBeNull()
  })
})

describe('no control of the screen reaches pairing or changes a pairing', () => {
  it('calls none of the pairing members of the port, whichever control is pressed', async () => {
    const touched: readonly (keyof HostPort)[] = [
      'pairingStartCode',
      'pairingPaste',
      'pairingScan',
      'pairingScanPhoto',
      'pairingSetOrigin',
      'hostsUse',
      'hostsForget',
      'ownerConfirmationReview',
      'revocationRevoke'
    ]
    const { port, controls } = fakeHost()
    controls.setPairing({ sources: { camera: true, photo: true } })
    controls.account.set(SIGNED_IN)
    controls.account.setMachines(listing([ROW]))
    const spies = touched.map((name) => vi.spyOn(port, name as never))
    render(
      <AppProvider port={port}>
        <FirstRun surface="ios">
          <div data-testid="the-application">The application</div>
        </FirstRun>
      </AppProvider>
    )
    const user = await open()
    await user.click(await screen.findByTestId('listed-details-toggle'))
    await user.click(await screen.findByTestId('remove-listed'))
    await user.click(await screen.findByTestId('keep-listed'))
    expect(controls.account.machineRemovals).toEqual([])
    // The confirmed Remove takes the row off the account's list, and the list is read again and fails:
    // Try again reads it once more.
    controls.account.failMachines()
    await user.click(await screen.findByTestId('remove-listed'))
    await user.click(await screen.findByTestId('remove-listed-confirm'))
    await heading("Could not read your account's computers.")
    await user.click(screen.getByRole('button', { name: 'Try again' }))
    await heading("Could not read your account's computers.")
    await user.click(screen.getByRole('button', { name: 'Back' }))
    await user.click(await screen.findByTestId('see-computers'))
    // The screen offers Sign out while the list is still read, then draws the failed read in its
    // place: the press waits for that settled screen, or it can land on a button that is gone.
    await heading("Could not read your account's computers.")
    await user.click(screen.getByRole('button', { name: 'Sign out' }))
    await user.click(await screen.findByRole('button', { name: 'Sign in' }))
    await user.click(await screen.findByRole('button', { name: 'Cancel' }))
    for (const spy of spies) expect(spy).not.toHaveBeenCalled()
    expect(controls.account.machineRemovals).toEqual([ROW.reference])
    expect(screen.queryByTestId('the-application')).toBeNull()
  })
})
