/**
 * The computers the account lists, on the desktop's pairing screen. The section draws with no
 * pairing at all, says in the words for a computer that a row is not paired here, and removes a row
 * from the account's list by its reference and nothing else. A listed row is information for the
 * person: it hands the pairing flow nothing.
 */

import { act, cleanup, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import type { ReactNode } from 'react'
import { afterEach, describe, expect, it, vi } from 'vitest'

import { App } from '../src/App'
import { AppProvider } from '../src/app/state'
import { fakeHost, type FakeHostControls } from '../src/host/fake'
import type { HostPort } from '../src/host/port'
import { ListedComputers } from '../src/pairing/ListedComputers'
import { listedOn, type AccountView, type ListedComputer, type MachinesView } from '../src/model/account'

afterEach(() => {
  cleanup()
})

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

const OTHER: ListedComputer = {
  reference: 'listed-reference-1',
  platform: 'Linux',
  mark: '90c1-77aa-02ee-5d13',
  here: false,
  listed_at_ms: new Date(new Date().getFullYear(), 11, 3, 12).getTime()
}

/** One millisecond past the latest time that a date holds: the wire's reader takes it, a date does not. */
const ABOVE_THE_LATEST_DATE = 8_640_000_000_000_001

function listing(rows: readonly ListedComputer[]): MachinesView {
  return { state: 'listed', generation: 'grant-1', rows }
}

describe('the day a computer was listed', () => {
  it('is no day for a time that no date can hold, and asking never throws', () => {
    const now = Date.now()
    for (const time of [ABOVE_THE_LATEST_DATE, Number.MAX_SAFE_INTEGER, Number.NaN]) {
      expect(() => listedOn(time, now)).not.toThrow()
      expect(listedOn(time, now)).toBeNull()
    }
    expect(listedOn(now, now)).toMatch(/^Listed on /)
  })
})

describe('the year a computer was listed in', () => {
  it('says the year of a day of another year, and reads the year when the day is drawn', async () => {
    vi.useFakeTimers({ toFake: ['Date', 'setInterval', 'clearInterval'] })
    try {
      const year = new Date().getFullYear()
      // A little before the year turns: the day was this year's, so it is said without its year.
      vi.setSystemTime(new Date(year, 11, 31, 23, 59, 50))
      const { port, controls } = fakeHost()
      const listedOnThird = new Date(year, 11, 3, 12)
      controls.account.setMachines(listing([{ ...OTHER, listed_at_ms: listedOnThird.getTime() }]))
      start(controls, port)
      const day = (options: Intl.DateTimeFormatOptions): string =>
        `Listed on ${new Intl.DateTimeFormat(undefined, { day: 'numeric', month: 'long', ...options }).format(listedOnThird)}`
      expect((await screen.findByTestId('listed-day')).textContent).toBe(day({}))
      // The year turns while the screen is open: the same day now belongs to another year.
      await act(async () => {
        await vi.advanceTimersByTimeAsync(40_000)
      })
      expect(screen.getByTestId('listed-day').textContent).toBe(day({ year: 'numeric' }))
    } finally {
      vi.useRealTimers()
    }
  })
})

function start(controls: FakeHostControls, port: HostPort): void {
  controls.account.set(SIGNED_IN)
  render(
    <AppProvider port={port} initialPlace={{ view: 'pairing' }}>
      <App />
    </AppProvider>
  )
}

describe('a read of the account’s computers that is out when the account signs out', () => {
  it('draws nothing of a late answer, for no account at all and for another that signed in after the read began', async () => {
    const { port, controls } = fakeHost()
    controls.account.holdMachines()
    start(controls, port)
    await waitFor(() => {
      expect(controls.account.machineReads).toBe(1)
    })
    // The account signs out while its read is out: the read answers late, and no account shows rows.
    act(() => {
      controls.account.set({ state: 'signed_out', outcome: 'signed_out' })
    })
    act(() => {
      controls.account.answerMachines(0, listing([OTHER]))
    })
    await act(async () => {
      await Promise.resolve()
    })
    expect(screen.queryByTestId('listed-section')).toBeNull()
    // Another account signs in and signs out while its own read is out, and a third signs in.
    act(() => {
      controls.account.set({ ...SIGNED_IN, generation: 'grant-2' })
    })
    await waitFor(() => {
      expect(controls.account.machineReads).toBe(2)
    })
    act(() => {
      controls.account.set({ state: 'signed_out', outcome: 'signed_out' })
    })
    act(() => {
      controls.account.set({ ...SIGNED_IN, generation: 'grant-3' })
    })
    await waitFor(() => {
      expect(controls.account.machineReads).toBe(3)
    })
    // The second account's read answers while the third's is out: its rows are not shown for the third.
    act(() => {
      controls.account.answerMachines(1, { state: 'listed', generation: 'grant-2', rows: [OTHER] })
    })
    await act(async () => {
      await Promise.resolve()
    })
    expect(screen.queryByTestId('listed-section')).toBeNull()
    const later: ListedComputer = { ...OTHER, reference: 'listed-reference-2', platform: 'Windows' }
    act(() => {
      controls.account.answerMachines(2, { state: 'listed', generation: 'grant-3', rows: [later] })
    })
    expect(await screen.findByTestId('listed-host')).toHaveTextContent('Windows · Not paired on this computer')
    expect(screen.getAllByTestId('listed-host')).toHaveLength(1)
  })
})

describe('two reads of the account’s computers that overlap', () => {
  it('keeps the rows of the read that started last when the older read answers after it', async () => {
    const { port, controls } = fakeHost()
    controls.account.set(SIGNED_IN)
    controls.account.holdMachines()
    const shown = (pairings: string): ReactNode => (
      <AppProvider port={port}>
        <ListedComputers pairings={pairings} onGone={() => undefined} />
      </AppProvider>
    )
    const { rerender } = render(shown('one'))
    await waitFor(() => {
      expect(controls.account.machineReads).toBe(1)
    })
    // A change of what this computer is paired with reads the list again, while the first read is out.
    rerender(shown('two'))
    await waitFor(() => {
      expect(controls.account.machineReads).toBe(2)
    })
    const later: ListedComputer = { ...OTHER, reference: 'listed-reference-2', platform: 'Windows' }
    act(() => {
      controls.account.answerMachines(1, listing([later]))
    })
    expect(await screen.findByTestId('listed-host')).toHaveTextContent('Windows · Not paired on this computer')
    // The older read answers last, with another row: it changes nothing.
    act(() => {
      controls.account.answerMachines(0, listing([OTHER]))
    })
    await act(async () => {
      await Promise.resolve()
    })
    expect(screen.getAllByTestId('listed-host')).toHaveLength(1)
    expect(screen.getByTestId('listed-host')).toHaveTextContent('Windows · Not paired on this computer')
  })

  it('keeps the rows of the read that started last when the older read fails after it', async () => {
    const { port, controls } = fakeHost()
    controls.account.set(SIGNED_IN)
    controls.account.holdMachines()
    const shown = (pairings: string): ReactNode => (
      <AppProvider port={port}>
        <ListedComputers pairings={pairings} onGone={() => undefined} />
      </AppProvider>
    )
    const { rerender } = render(shown('one'))
    await waitFor(() => {
      expect(controls.account.machineReads).toBe(1)
    })
    rerender(shown('two'))
    await waitFor(() => {
      expect(controls.account.machineReads).toBe(2)
    })
    act(() => {
      controls.account.answerMachines(1, listing([OTHER]))
    })
    expect(await screen.findByTestId('listed-host')).toBeInTheDocument()
    act(() => {
      controls.account.answerMachines(0, { state: 'could_not_read' })
    })
    await act(async () => {
      await Promise.resolve()
    })
    expect(screen.getByTestId('listed-host')).toBeInTheDocument()
    expect(screen.queryByTestId('listed-read-failed')).toBeNull()
  })
})

describe('the computers the account lists, on a computer', () => {
  it('draws a listed computer with no pairing at all, in the words for a computer', async () => {
    const { port, controls } = fakeHost()
    controls.account.setMachines(listing([OTHER]))
    start(controls, port)
    const section = await screen.findByTestId('listed-section')
    expect(within(section).getByTestId('listed-host')).toHaveTextContent('Linux · Not paired on this computer')
    expect(within(section).getByTestId('listed-day').textContent).toMatch(/^Listed on /)
    expect(within(section).getByTestId('listed-pair-line').textContent).toBe('On that computer, run kr pair.')
    // Nothing here pairs, connects or approves: the one control is Remove.
    expect(within(section).getAllByRole('button')).toHaveLength(1)
    expect(screen.queryByTestId('paired-hosts')).toBeNull()
  })

  it('draws a row whose time no date can hold with no day, and the screen stays', async () => {
    const { port, controls } = fakeHost()
    controls.account.setMachines(listing([{ ...OTHER, listed_at_ms: ABOVE_THE_LATEST_DATE }]))
    start(controls, port)
    const section = await screen.findByTestId('listed-section')
    expect(within(section).getByTestId('listed-host')).toHaveTextContent('Linux · Not paired on this computer')
    expect(within(section).queryByTestId('listed-day')).toBeNull()
    expect(section).not.toHaveTextContent('Listed on')
    expect(within(section).getByTestId('remove-listed')).toBeInTheDocument()
    expect(screen.getByRole('heading', { name: 'Pair another computer' })).toBeInTheDocument()
  })

  it('tells two rows of one platform apart, in what they say and in the name of Remove', async () => {
    const { port, controls } = fakeHost()
    const second: ListedComputer = { ...OTHER, reference: 'listed-reference-2', mark: '5e2d-14b0-9a31-c7f2' }
    controls.account.setMachines(listing([OTHER, second]))
    start(controls, port)
    const rows = await screen.findAllByTestId('listed-host')
    expect(rows).toHaveLength(2)
    expect(new Set(rows.map((row) => row.textContent)).size).toBe(2)
    expect(screen.getByRole('button', { name: 'Remove Linux 90c1' })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Remove Linux 5e2d' })).toBeInTheDocument()
  })

  it('names a row by its platform alone where no other row lists that platform', async () => {
    const { port, controls } = fakeHost()
    const windows: ListedComputer = { ...OTHER, reference: 'listed-reference-2', platform: 'Windows' }
    controls.account.setMachines(listing([OTHER, windows]))
    start(controls, port)
    await screen.findAllByTestId('listed-host')
    expect(screen.getByRole('button', { name: 'Remove Linux' })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Remove Windows' })).toBeInTheDocument()
  })

  it('says in one quiet line that the list could not be read', async () => {
    const { port, controls } = fakeHost()
    controls.account.setMachines(listing([OTHER]))
    controls.account.failMachines()
    start(controls, port)
    const line = await screen.findByTestId('listed-read-failed')
    expect(line.textContent).toBe("Could not read your account's computers.")
    expect(screen.queryByTestId('listed-section')).toBeNull()
  })

  it('draws nothing while no account is signed in, and reads nothing', async () => {
    const { port, controls } = fakeHost()
    controls.account.setMachines(listing([OTHER]))
    render(
      <AppProvider port={port} initialPlace={{ view: 'pairing' }}>
        <App />
      </AppProvider>
    )
    await screen.findByRole('heading', { name: 'Pair another computer' })
    await act(async () => {
      await Promise.resolve()
    })
    expect(controls.account.machineReads).toBe(0)
    expect(screen.queryByTestId('listed-section')).toBeNull()
  })

  it('asks once, then removes by the row’s reference and draws the row no more before the list is read again', async () => {
    const { port, controls } = fakeHost()
    const spies = (['pairingStartCode', 'pairingPaste', 'hostsUse', 'hostsForget'] as const).map((name) =>
      vi.spyOn(port, name)
    )
    await startHeld(controls, port, [OTHER])
    const user = userEvent.setup()
    await user.click(await screen.findByTestId('remove-listed'))
    expect(await screen.findByTestId('remove-listed-ask')).toHaveTextContent(
      "Remove from your account's list? It stays off the list until that computer signs in again. Pairings and sessions go on."
    )
    await user.click(screen.getByTestId('keep-listed'))
    expect(controls.account.machineRemovals).toEqual([])
    await user.click(screen.getByTestId('remove-listed'))
    await user.click(await screen.findByTestId('remove-listed-confirm'))
    expect(controls.account.machineRemovals).toEqual([OTHER.reference])
    // The list is read again, and that read is held: the row is gone before it answers.
    await waitFor(() => {
      expect(controls.account.machineReads).toBe(2)
    })
    await waitFor(() => {
      expect(screen.queryByTestId('listed-section')).toBeNull()
    })
    act(() => {
      controls.account.answerMachines(1, listing([]))
    })
    await act(async () => {
      await Promise.resolve()
    })
    expect(screen.queryByTestId('listed-section')).toBeNull()
    for (const spy of spies) expect(spy).not.toHaveBeenCalled()
  })

  it('keeps the row and says why in one line when the remove fails', async () => {
    const { port, controls } = fakeHost()
    controls.account.setMachines(listing([OTHER]))
    controls.account.setRemoval({ state: 'failed' })
    start(controls, port)
    const user = userEvent.setup()
    await user.click(await screen.findByTestId('remove-listed'))
    await user.click(await screen.findByTestId('remove-listed-confirm'))
    expect((await screen.findByTestId('remove-listed-failure')).textContent).toBe('Could not remove it.')
    expect(screen.getByTestId('listed-host')).toBeInTheDocument()
  })
})

/**
 * Starts the pairing screen with every read of the list held, answers the first with `rows`, and
 * returns once the rows show. The next read, the one after a remove, stays held until a case answers it.
 */
async function startHeld(
  controls: FakeHostControls,
  port: HostPort,
  rows: readonly ListedComputer[]
): Promise<void> {
  controls.account.setMachines(listing(rows))
  controls.account.holdMachines()
  start(controls, port)
  await waitFor(() => {
    expect(controls.account.machineReads).toBe(1)
  })
  act(() => {
    controls.account.answerMachines(0, listing(rows))
  })
  await screen.findByTestId('listed-host')
}

/** Removes the one row through its question, and returns once the list is read again. */
async function removeOnly(controls: FakeHostControls): Promise<void> {
  const user = userEvent.setup()
  await user.click(screen.getByTestId('remove-listed'))
  await user.click(await screen.findByTestId('remove-listed-confirm'))
  await waitFor(() => {
    expect(controls.account.machineReads).toBe(2)
  })
}

describe('what a computer says after a remove that did not go', () => {
  it('keeps the row as it was while the list is read again, then says it when the row still stands', async () => {
    const { port, controls } = fakeHost()
    controls.account.setRemoval({ state: 'failed' })
    await startHeld(controls, port, [OTHER])
    await removeOnly(controls)
    expect(screen.getByTestId('listed-host')).toHaveAttribute('data-removing', 'true')
    expect(screen.getByTestId('remove-listed')).toHaveAttribute('aria-disabled', 'true')
    expect(screen.queryByTestId('remove-listed-failure')).toBeNull()
    act(() => {
      controls.account.answerMachines(1, listing([OTHER]))
    })
    expect((await screen.findByTestId('remove-listed-failure')).textContent).toBe('Could not remove it.')
    expect(screen.getByTestId('listed-host')).not.toHaveAttribute('data-removing')
    expect(screen.getByTestId('remove-listed')).toHaveAttribute('aria-disabled', 'false')
  })

  it('says nothing, draws no row and moves the focus to the screen’s heading when the fresh list no longer holds it', async () => {
    const { port, controls } = fakeHost()
    controls.account.setRemoval({ state: 'failed' })
    await startHeld(controls, port, [OTHER])
    await removeOnly(controls)
    await waitFor(() => {
      expect(document.activeElement).toBe(screen.getByTestId('remove-listed'))
    })
    act(() => {
      controls.account.answerMachines(1, listing([]))
    })
    await waitFor(() => {
      expect(screen.queryByTestId('listed-section')).toBeNull()
    })
    expect(screen.queryByTestId('remove-listed-failure')).toBeNull()
    await waitFor(() => {
      expect(document.activeElement).toBe(document.getElementById('pairing-entry'))
    })
  })

  it('leaves the focus where it stands when it is not in the row that the fresh list takes away', async () => {
    const { port, controls } = fakeHost()
    controls.account.setRemoval({ state: 'failed' })
    await startHeld(controls, port, [OTHER])
    await removeOnly(controls)
    const elsewhere = document.createElement('button')
    document.body.append(elsewhere)
    elsewhere.focus()
    expect(document.activeElement).toBe(elsewhere)
    act(() => {
      controls.account.answerMachines(1, listing([]))
    })
    await waitFor(() => {
      expect(screen.queryByTestId('listed-section')).toBeNull()
    })
    // The screen's effects run after the row has left: a product that moved the focus whatever it
    // stood on would have done it by now.
    await act(async () => {
      await new Promise<void>((resolve) => setTimeout(resolve, 0))
    })
    expect(document.activeElement).toBe(elsewhere)
    elsewhere.remove()
  })

  it('does not move the focus for a row that stayed when another sign-in’s list answered and the row later leaves', async () => {
    const { port, controls } = fakeHost()
    controls.account.setRemoval({ state: 'failed' })
    await startHeld(controls, port, [OTHER])
    await removeOnly(controls)
    // The focus stands in the row when the list of another sign-in answers; that list is not drawn.
    await waitFor(() => {
      expect(document.activeElement).toBe(screen.getByTestId('remove-listed'))
    })
    act(() => {
      controls.account.answerMachines(1, { state: 'listed', generation: 'grant-2', rows: [OTHER] })
    })
    await waitFor(() => {
      expect(screen.getByTestId('listed-host')).not.toHaveAttribute('data-removing')
    })
    expect(screen.getByTestId('listed-host')).toBeInTheDocument()
    // The person moves on, and the row then leaves for another reason: the account signs out.
    const elsewhere = document.createElement('button')
    document.body.append(elsewhere)
    elsewhere.focus()
    act(() => {
      controls.account.set({ state: 'signed_out', outcome: 'signed_out' })
    })
    await waitFor(() => {
      expect(screen.queryByTestId('listed-section')).toBeNull()
    })
    await act(async () => {
      await new Promise<void>((resolve) => setTimeout(resolve, 0))
    })
    expect(document.activeElement).toBe(elsewhere)
    elsewhere.remove()
  })

  it('says nothing after a row that was not listed, whose fresh list does not hold it', async () => {
    const { port, controls } = fakeHost()
    controls.account.setRemoval({ state: 'not_listed' })
    await startHeld(controls, port, [OTHER])
    await removeOnly(controls)
    act(() => {
      controls.account.answerMachines(1, listing([]))
    })
    await waitFor(() => {
      expect(screen.queryByTestId('listed-section')).toBeNull()
    })
    expect(screen.queryByTestId('remove-listed-failure')).toBeNull()
  })

  it('reads the list again after a call that was rejected, and says it when the row still stands', async () => {
    const { port, controls } = fakeHost()
    controls.account.failRemoval()
    await startHeld(controls, port, [OTHER])
    await removeOnly(controls)
    expect(screen.queryByTestId('remove-listed-failure')).toBeNull()
    act(() => {
      controls.account.answerMachines(1, listing([OTHER]))
    })
    expect(await screen.findByTestId('remove-listed-failure')).toBeInTheDocument()
  })

  it('says nothing when the fresh list cannot be read: the place says that', async () => {
    const { port, controls } = fakeHost()
    controls.account.setRemoval({ state: 'failed' })
    await startHeld(controls, port, [OTHER])
    await removeOnly(controls)
    act(() => {
      controls.account.answerMachines(1, { state: 'could_not_read' })
    })
    expect(await screen.findByTestId('listed-read-failed')).toBeInTheDocument()
    expect(screen.queryByTestId('remove-listed-failure')).toBeNull()
  })

  it('leaves no line and no dimming of the old row for another account whose list holds the same reference', async () => {
    const { port, controls } = fakeHost()
    controls.account.setRemoval({ state: 'failed' })
    await startHeld(controls, port, [OTHER])
    await removeOnly(controls)
    // The account signs out before the fresh list answers, and another account signs in.
    act(() => {
      controls.account.set({ state: 'signed_out', outcome: 'signed_out' })
    })
    act(() => {
      controls.account.set({ ...SIGNED_IN, generation: 'grant-2' })
    })
    await waitFor(() => {
      expect(controls.account.machineReads).toBe(3)
    })
    // The first account's fresh list answers late, with the row still on it, and is not shown.
    act(() => {
      controls.account.answerMachines(1, listing([OTHER]))
    })
    await act(async () => {
      await Promise.resolve()
    })
    expect(screen.queryByTestId('listed-section')).toBeNull()
    // The other account lists the same reference: the row shows as it is, with no line of the old one.
    act(() => {
      controls.account.answerMachines(2, { state: 'listed', generation: 'grant-2', rows: [OTHER] })
    })
    expect(await screen.findByTestId('listed-host')).not.toHaveAttribute('data-removing')
    expect(screen.getByTestId('remove-listed')).toHaveAttribute('aria-disabled', 'false')
    expect(screen.queryByTestId('remove-listed-failure')).toBeNull()
  })
})
