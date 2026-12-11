/**
 * The computers the account lists, in the phone's computers place. A listed row is information for
 * the person and never a way to a computer: it draws as one plain row, carries no control that
 * pairs, connects or approves, and is removed from the account's list by its reference and nothing
 * else. A list that was not read, or that the person may not read, draws nothing but one quiet line
 * for a read that failed.
 */

import { act, cleanup, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, describe, expect, it, vi } from 'vitest'

import { AppProvider } from '../../src/app/state'
import { fakeHost, type FakeHostControls } from '../../src/host/fake'
import type { HostPort, HostRow } from '../../src/host/port'
import type { AccountView, ListedComputer, MachinesView } from '../../src/model/account'
import { MobileHosts } from './with-reader'

afterEach(() => {
  cleanup()
})

const STUDIO: HostRow = {
  reference: 'studio-reference',
  in_use: true,
  name: 'studio',
  mark: '3fa9-1c07-b2e4-77ab',
  owner: true,
  authority: 'view sessions',
  grant_expires_at_ms: null,
  in_contact: true
}

const SIGNED_IN: AccountView = {
  state: 'signed_in',
  email: 'sam@example.com',
  name: null,
  usage_readable: true,
  machines_readable: true,
  generation: 'grant-1',
  mark: 'an-account-mark',
  outcome: null
}

/** The third of December of this year at noon, in this device's own calendar. */
const THIRD_OF_DECEMBER = new Date(new Date().getFullYear(), 11, 3, 12).getTime()

/** One millisecond past the latest time that a date holds: the wire's reader takes it, a date does not. */
const ABOVE_THE_LATEST_DATE = 8_640_000_000_000_001

const OTHER: ListedComputer = {
  reference: 'listed-reference-1',
  platform: 'macOS',
  mark: '90c1-77aa-02ee-5d13',
  here: false,
  listed_at_ms: THIRD_OF_DECEMBER
}

const OF_STUDIO: ListedComputer = {
  reference: 'listed-reference-2',
  platform: 'macOS',
  mark: STUDIO.mark,
  here: true,
  listed_at_ms: THIRD_OF_DECEMBER
}

function listing(rows: readonly ListedComputer[], generation = 'grant-1'): MachinesView {
  return { state: 'listed', generation, rows }
}

/** A phone signed in whose account lists `answer`, paired with the studio. */
function signedInWith(controls: FakeHostControls, answer: MachinesView): void {
  controls.setPairing({ hosts: [STUDIO] })
  controls.account.set(SIGNED_IN)
  controls.account.setMachines(answer)
}

function show(port: HostPort): void {
  render(
    <AppProvider port={port}>
      <MobileHosts surface="ios" connected environmentId={null} />
    </AppProvider>
  )
}

describe('the computers the account lists, on a phone', () => {
  it('draws a listed computer this phone is not paired with as one row, and no control of its own', async () => {
    const { port, controls } = fakeHost()
    signedInWith(controls, listing([OTHER]))
    show(port)
    const section = await screen.findByTestId('listed-section')
    const card = within(section).getByTestId('listed-card')
    expect(card).toHaveTextContent('macOS · Not paired on this phone')
    // The day is in the details, never in the row.
    expect(card).not.toHaveTextContent('Listed on')
    expect(within(section).getByTestId('listed-pair-line').textContent).toBe('On that computer, run kr pair.')
    // The one control is the details toggle: nothing here pairs, connects or approves.
    expect(within(section).getAllByRole('button')).toHaveLength(1)
    expect(within(section).queryByRole('link')).toBeNull()
    expect(section).not.toHaveTextContent('online')
  })

  it('tells two rows of one platform apart, in what they say and in the names of their controls', async () => {
    const { port, controls } = fakeHost()
    const second: ListedComputer = { ...OTHER, reference: 'listed-reference-3', mark: '5e2d-14b0-9a31-c7f2' }
    signedInWith(controls, listing([OTHER, second]))
    show(port)
    const cards = await screen.findAllByTestId('listed-card')
    expect(cards).toHaveLength(2)
    expect(new Set(cards.map((card) => card.textContent)).size).toBe(2)
    expect(screen.getByRole('button', { name: 'Details of macOS 90c1' })).toBeInTheDocument()
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: 'Details of macOS 5e2d' }))
    expect(screen.getByRole('button', { name: 'Remove macOS 5e2d' })).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Remove macOS 90c1' })).toBeNull()
  })

  it('names a listed row by its platform alone where no other row lists that platform', async () => {
    const { port, controls } = fakeHost()
    const windows: ListedComputer = { ...OTHER, reference: 'listed-reference-3', platform: 'Windows' }
    signedInWith(controls, listing([OTHER, windows]))
    show(port)
    await screen.findAllByTestId('listed-card')
    expect(screen.getByRole('button', { name: 'Details of macOS' })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Details of Windows' })).toBeInTheDocument()
    expect(screen.queryByTestId('listed-mark-note')).toBeNull()
  })

  it('draws no section for a row that is paired here, and gives the paired card one quiet row with Remove', async () => {
    const { port, controls } = fakeHost()
    signedInWith(controls, listing([OF_STUDIO]))
    show(port)
    const user = userEvent.setup()
    await user.click(await screen.findByTestId('computer-details-toggle'))
    const row = await screen.findByTestId('host-listed')
    // The label says what the value is, so the value is the day alone.
    const expected = new Intl.DateTimeFormat(undefined, { day: 'numeric', month: 'long' }).format(
      THIRD_OF_DECEMBER
    )
    expect(row.querySelector('dt')?.textContent).toBe('Listed in your account')
    expect(row.querySelector('dd')?.textContent).toBe(expected)
    expect(row).not.toHaveTextContent('Listed on')
    expect(screen.getByTestId('remove-listed')).toBeInTheDocument()
    expect(screen.queryByTestId('listed-section')).toBeNull()
  })

  it('says the day beside Remove in the details, in this device’s own calendar', async () => {
    const { port, controls } = fakeHost()
    signedInWith(controls, listing([OTHER]))
    show(port)
    const user = userEvent.setup()
    await user.click(await screen.findByTestId('listed-details-toggle'))
    const day = within(await screen.findByTestId('listed-details')).getByTestId('listed-day')
    const expected = new Intl.DateTimeFormat(undefined, { day: 'numeric', month: 'long' }).format(
      THIRD_OF_DECEMBER
    )
    expect(day.textContent).toBe(`Listed on ${expected}`)
    expect(screen.getByTestId('remove-listed')).toBeInTheDocument()
  })

  it('says the year of a day of another year, and reads the year when the day is drawn', async () => {
    vi.useFakeTimers({ toFake: ['Date', 'setInterval', 'clearInterval'] })
    try {
      const year = new Date().getFullYear()
      // A little before the year turns: the day was this year's, so it is said without its year.
      vi.setSystemTime(new Date(year, 11, 31, 23, 59, 50))
      const { port, controls } = fakeHost()
      signedInWith(controls, listing([OTHER]))
      show(port)
      const user = userEvent.setup()
      await user.click(await screen.findByTestId('listed-details-toggle'))
      const day = (options: Intl.DateTimeFormatOptions): string =>
        `Listed on ${new Intl.DateTimeFormat(undefined, { day: 'numeric', month: 'long', ...options }).format(THIRD_OF_DECEMBER)}`
      expect((await screen.findByTestId('listed-day')).textContent).toBe(day({}))
      // The year turns while the details are open: the same day now belongs to another year.
      await act(async () => {
        await vi.advanceTimersByTimeAsync(40_000)
      })
      expect(screen.getByTestId('listed-day').textContent).toBe(day({ year: 'numeric' }))
    } finally {
      vi.useRealTimers()
    }
  })

  it('draws a listed row whose time no date can hold with no day, and the place stays', async () => {
    const { port, controls } = fakeHost()
    signedInWith(controls, listing([{ ...OTHER, listed_at_ms: ABOVE_THE_LATEST_DATE }]))
    show(port)
    const user = userEvent.setup()
    await user.click(await screen.findByTestId('listed-details-toggle'))
    const details = await screen.findByTestId('listed-details')
    expect(within(details).queryByTestId('listed-day')).toBeNull()
    expect(details).not.toHaveTextContent('Listed on')
    expect(within(details).getByTestId('remove-listed')).toBeInTheDocument()
    expect(screen.getByTestId('listed-card')).toHaveTextContent('macOS · Not paired on this phone')
  })

  it('draws a paired card’s listed row with no day when the time no date can hold, and the card stays', async () => {
    const { port, controls } = fakeHost()
    signedInWith(controls, listing([{ ...OF_STUDIO, listed_at_ms: ABOVE_THE_LATEST_DATE }]))
    show(port)
    const user = userEvent.setup()
    await user.click(await screen.findByTestId('computer-details-toggle'))
    const details = await screen.findByTestId('computer-details')
    expect(within(details).queryByTestId('host-listed')).toBeNull()
    expect(details).not.toHaveTextContent('Listed on')
    expect(within(details).getByTestId('host-mark')).toBeInTheDocument()
    expect(within(details).getByTestId('remove-listed')).toBeInTheDocument()
  })

  it('says in one quiet line that the list could not be read, and draws no row', async () => {
    const { port, controls } = fakeHost()
    signedInWith(controls, listing([OTHER]))
    controls.account.failMachines()
    show(port)
    const line = await screen.findByTestId('listed-read-failed')
    expect(line.textContent).toBe("Could not read your account's computers.")
    expect(screen.queryByTestId('listed-section')).toBeNull()
    expect(document.querySelector('[role="alert"]')).toBeNull()
  })

  it.each([
    ['a sign-in that may not read the list', { state: 'no_scope' }],
    ['a service that lists no computers', { state: 'not_offered' }],
    ['an account that lists none', { state: 'listed', generation: 'grant-1', rows: [] }],
    ['a list read for another sign-in', { state: 'listed', generation: 'grant-0', rows: [{ ...OTHER }] }]
  ] as const)('draws nothing for %s', async (_name, answer) => {
    const { port, controls } = fakeHost()
    signedInWith(controls, answer)
    show(port)
    await screen.findByTestId('computer-cards')
    await waitFor(() => {
      expect(controls.account.machineReads).toBeGreaterThan(0)
    })
    await act(async () => {
      await Promise.resolve()
    })
    expect(screen.queryByTestId('listed-section')).toBeNull()
    expect(screen.queryByTestId('listed-read-failed')).toBeNull()
  })

  it('reads nothing while no account is signed in', async () => {
    const { port, controls } = fakeHost()
    controls.setPairing({ hosts: [STUDIO] })
    show(port)
    await screen.findByTestId('computer-cards')
    await act(async () => {
      await Promise.resolve()
    })
    expect(controls.account.machineReads).toBe(0)
    expect(screen.queryByTestId('listed-section')).toBeNull()
    expect(screen.queryByTestId('listed-read-failed')).toBeNull()
  })
})

describe('removing a listed computer from the account’s list', () => {
  /** The details of the one listed row, open. */
  async function opened(port: HostPort): Promise<ReturnType<typeof userEvent.setup>> {
    show(port)
    const user = userEvent.setup()
    await user.click(await screen.findByTestId('listed-details-toggle'))
    return user
  }

  it('asks once, and sends nothing when the person keeps it', async () => {
    const { port, controls } = fakeHost()
    signedInWith(controls, listing([OTHER]))
    const user = await opened(port)
    await user.click(await screen.findByTestId('remove-listed'))
    const ask = await screen.findByTestId('remove-listed-ask')
    expect(ask).toHaveTextContent(
      "Remove from your account's list? It stays off the list until that computer signs in again. Pairings and sessions go on."
    )
    await user.click(screen.getByTestId('keep-listed'))
    expect(screen.queryByTestId('remove-listed-ask')).toBeNull()
    expect(controls.account.machineRemovals).toEqual([])
    await waitFor(() => {
      expect(document.activeElement).toBe(screen.getByTestId('remove-listed'))
    })
  })

  it('removes by the row’s reference, dims the row until the answer, and draws it no more before the list is read again', async () => {
    const { port, controls } = fakeHost()
    signedInWith(controls, listing([OTHER]))
    controls.account.holdMachines()
    controls.account.holdRemoval()
    show(port)
    await waitFor(() => {
      expect(controls.account.machineReads).toBeGreaterThan(0)
    })
    const first = controls.account.machineReads
    act(() => {
      for (let read = 0; read < first; read += 1) controls.account.answerMachines(read, listing([OTHER]))
    })
    const user = userEvent.setup()
    await user.click(await screen.findByTestId('listed-details-toggle'))
    await user.click(await screen.findByTestId('remove-listed'))
    await user.click(await screen.findByTestId('remove-listed-confirm'))
    expect(controls.account.machineRemovals).toEqual([OTHER.reference])
    expect(screen.getByTestId('listed-card').getAttribute('data-removing')).toBe('true')
    act(() => {
      controls.account.answerRemoval(0, { state: 'removed' })
    })
    // The list is read again, and that read is held: the row is gone before it answers.
    await waitFor(() => {
      expect(controls.account.machineReads).toBeGreaterThan(first)
    })
    await waitFor(() => {
      expect(screen.queryByTestId('listed-section')).toBeNull()
    })
    act(() => {
      for (let read = first; read < controls.account.machineReads; read += 1) {
        controls.account.answerMachines(read, listing([]))
      }
    })
    await act(async () => {
      await Promise.resolve()
    })
    expect(screen.queryByTestId('listed-section')).toBeNull()
  })

  it('keeps the row and says why in one line when the remove fails', async () => {
    const { port, controls } = fakeHost()
    signedInWith(controls, listing([OTHER]))
    controls.account.setRemoval({ state: 'failed' })
    const user = await opened(port)
    await user.click(await screen.findByTestId('remove-listed'))
    await user.click(await screen.findByTestId('remove-listed-confirm'))
    const line = await screen.findByTestId('remove-listed-failure')
    expect(line.textContent).toBe('Could not remove it.')
    const card = screen.getByTestId('listed-card')
    expect(card.getAttribute('data-removing')).toBeNull()
    expect(card).toHaveTextContent('macOS · Not paired on this phone')
  })

  it('keeps the row when the call is rejected', async () => {
    const { port, controls } = fakeHost()
    signedInWith(controls, listing([OTHER]))
    controls.account.failRemoval()
    const user = await opened(port)
    await user.click(await screen.findByTestId('remove-listed'))
    await user.click(await screen.findByTestId('remove-listed-confirm'))
    expect((await screen.findByTestId('remove-listed-failure')).textContent).toBe('Could not remove it.')
    expect(screen.getByTestId('listed-card')).toBeInTheDocument()
  })

  it('says nothing, draws no card and moves the focus to the place when the fresh list no longer holds the row that did not go', async () => {
    const { port, controls } = fakeHost()
    signedInWith(controls, listing([OTHER]))
    controls.account.holdRemoval()
    const user = await opened(port)
    await user.click(await screen.findByTestId('remove-listed'))
    await user.click(await screen.findByTestId('remove-listed-confirm'))
    await waitFor(() => {
      expect(document.activeElement).toBe(screen.getByTestId('remove-listed'))
    })
    // The service no longer lists it by the time the list is read again.
    controls.account.setMachines(listing([]))
    act(() => {
      controls.account.answerRemoval(0, { state: 'failed' })
    })
    await waitFor(() => {
      expect(screen.queryByTestId('listed-section')).toBeNull()
    })
    expect(screen.queryByTestId('remove-listed-failure')).toBeNull()
    await waitFor(() => {
      expect(document.activeElement).toBe(document.querySelector('.pl-place'))
    })
  })

  it('dims only the account’s entry of a paired card while its remove is out, and says it did not go when the row still stands', async () => {
    const { port, controls } = fakeHost()
    signedInWith(controls, listing([OF_STUDIO]))
    controls.account.holdRemoval()
    show(port)
    const user = userEvent.setup()
    await user.click(await screen.findByTestId('computer-details-toggle'))
    await user.click(await screen.findByTestId('remove-listed'))
    await user.click(await screen.findByTestId('remove-listed-confirm'))
    const card = screen.getByTestId('computer-details').closest('li')
    // The card, its name, its state, Use and Forget keep their strength: pairings and sessions go on.
    expect(card?.getAttribute('data-removing')).toBeNull()
    const entry = screen.getByTestId('host-listed')
    const block = screen.getByTestId('host-listed-remove')
    expect(entry.getAttribute('data-removing')).toBe('true')
    expect(block.getAttribute('data-removing')).toBe('true')
    expect(screen.queryByTestId('remove-listed-failure')).toBeNull()
    act(() => {
      controls.account.answerRemoval(0, { state: 'failed' })
    })
    const line = await screen.findByTestId('remove-listed-failure')
    expect(line.textContent).toBe('Could not remove it.')
    expect(within(screen.getByTestId('computer-details')).getByTestId('remove-listed')).toBeInTheDocument()
    expect(card?.getAttribute('data-removing')).toBeNull()
    expect(entry.getAttribute('data-removing')).toBeNull()
    expect(block.getAttribute('data-removing')).toBeNull()
  })
})

describe('no listed row reaches pairing, a grant, a connection or an owner action', () => {
  it('hands the pairing flow and the pairing members of the port nothing from a row', async () => {
    const { port, controls } = fakeHost()
    signedInWith(controls, listing([OTHER, OF_STUDIO]))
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
    const spies = touched.map((name) => vi.spyOn(port, name as never))
    show(port)
    const user = userEvent.setup()
    await user.click(await screen.findByTestId('listed-details-toggle'))
    await user.click(await screen.findByTestId('remove-listed'))
    await user.click(await screen.findByTestId('keep-listed'))
    expect(controls.account.machineRemovals).toEqual([])
    // The confirmed Remove of an unpaired row, then a paired card's Remove, confirmed.
    await user.click(await screen.findByTestId('remove-listed'))
    await user.click(await screen.findByTestId('remove-listed-confirm'))
    await waitFor(() => {
      expect(screen.queryByTestId('listed-section')).toBeNull()
    })
    await user.click(await screen.findByTestId('computer-details-toggle'))
    await user.click(await screen.findByTestId('remove-listed'))
    await user.click(await screen.findByTestId('remove-listed-confirm'))
    await waitFor(() => {
      expect(controls.account.machineRemovals).toEqual([OTHER.reference, OF_STUDIO.reference])
    })
    for (const spy of spies) expect(spy).not.toHaveBeenCalled()
    // The pairing flow is not open, and no attempt began.
    expect(screen.queryByTestId('pairing-back')).toBeNull()
  })
})
