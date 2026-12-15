/**
 * The computers place of a phone: one card for each paired computer, in plain words. A card draws
 * only its own computer's facts, says what a computer is doing no more than this phone knows (a
 * computer out of contact is offline and never failed; one still being reached has no state; one
 * that refused says so in its own words), and forgets a computer by that computer's own reference.
 */

import { act, cleanup, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, describe, expect, it, vi } from 'vitest'

import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import type { HostError, HostPort, HostRow, OtherHost, VersionFit } from '../../src/host/port'
import { receivedFailure } from '../../src/host/tauri'
import { MobileHosts } from './with-reader'

afterEach(() => {
  cleanup()
  vi.useRealTimers()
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

const LAPTOP: HostRow = {
  ...STUDIO,
  reference: 'laptop-reference',
  in_use: false,
  name: 'laptop',
  mark: '41b2-9c0d-77e1-02aa',
  in_contact: false
}

const REFUSAL: HostError = receivedFailure({
  code: 'PERMISSION_DENIED',
  message: 'this device may not read this host',
  user_action: 'fix_configuration',
  retry: 'configuration_change'
})

/** A promise that the case settles when it chooses. */
function deferred(): { promise: Promise<void>; resolve: () => void; reject: (failure: unknown) => void } {
  let resolve: () => void = () => undefined
  let reject: (failure: unknown) => void = () => undefined
  const promise = new Promise<void>((done, fail) => {
    resolve = done
    reject = fail
  })
  return { promise, resolve, reject }
}

/** The environment of the scripted host, which the connection names once it is made. */
const ENVIRONMENT = '3f1a2c40-11aa-4b2c-9d3e-000000000001'

function show(port: HostPort, connected = true, environmentId: string | null = ENVIRONMENT): void {
  render(
    <AppProvider port={port}>
      <MobileHosts surface="ios" connected={connected} environmentId={environmentId} />
    </AppProvider>
  )
}

/** The cards, in the order they stand. */
function cardsOf(list: HTMLElement): HTMLElement[] {
  return Array.from(list.querySelectorAll<HTMLElement>(':scope > li'))
}

/** The card that says `text`. */
function cardSaying(list: HTMLElement, text: string): HTMLElement {
  const found = cardsOf(list).find((each) => (each.textContent ?? '').includes(text))
  if (found === undefined) throw new Error(`no card says ${text}`)
  return found
}

describe('the computers place of a phone', () => {
  it('draws a computer that is out of contact as offline, and never as failed', async () => {
    const { port, controls } = fakeHost()
    const lost: OtherHost = {
      reference: LAPTOP.reference,
      name: 'laptop',
      contact: {
        state: 'out_of_contact',
        since_ms: Date.now() - 18 * 60_000,
        escalates_at_ms: Date.now() + 3_600_000
      },
      inbox_epoch: 1
    }
    controls.setPairing({ hosts: [STUDIO, LAPTOP] })
    controls.setOtherHosts([lost])
    show(port)
    const cards = await screen.findByTestId('computer-cards')
    // The words arrive with the read of the other computers; the card's state is checked on its
    // own value as soon as they stand.
    await waitFor(() => {
      expect(cards.textContent).toContain('Offline for 18 minutes')
    })
    const card = cardSaying(cards, 'laptop')
    // The pill's own kind, and the card's.
    expect(within(card).getByTestId('status-pill').getAttribute('data-status')).toBe('offline')
    expect(card.getAttribute('data-status')).toBe('offline')
    // Nothing on the page is drawn as a failure: not the card, not its pill, not a line of words.
    expect(document.querySelector('[data-status="failed"]')).toBeNull()
    expect(document.querySelector('.danger-text, .btn-danger')).toBeNull()
  })

  it('says a computer’s name, system, sessions and state in plain words', async () => {
    const { port, controls } = fakeHost()
    controls.setHostInUse({ kind: 'paired', reference: STUDIO.reference, name: 'studio' })
    controls.setPairing({ hosts: [STUDIO] })
    show(port)
    const card = await screen.findByTestId('host-in-use')
    await waitFor(() => {
      expect(card).toHaveTextContent('macOS · 3 sessions · In use')
    })
    expect(card).toHaveTextContent('studio')
    // A computer that can be reached has no pill.
    expect(within(card).queryAllByTestId('status-pill')).toHaveLength(0)
    expect(card.closest('li')?.getAttribute('data-status')).toBe('connected')
  })

  // A card draws the connection's facts only where the connection is to that very computer. The
  // pairing list names the new computer in use first and the connection follows, and in between the
  // new card says that it is reaching the computer and nothing of the one before.
  it('draws nothing of another computer on a card while the connection is still to that one', async () => {
    const { port, controls } = fakeHost()
    controls.setHostInUse({ kind: 'paired', reference: STUDIO.reference, name: 'studio' })
    controls.setPairing({ hosts: [STUDIO, LAPTOP] })
    show(port)
    const cards = await screen.findByTestId('computer-cards')
    await waitFor(() => {
      expect(cards.textContent).toContain('macOS · 3 sessions · In use')
    })

    // The pairing changes to the laptop; the connection's change is held back.
    const release = controls.holdPublications()
    act(() => {
      controls.setPairing({ hosts: [{ ...STUDIO, in_use: false }, { ...LAPTOP, in_use: true }] })
    })
    await waitFor(() => {
      expect(screen.getByTestId('host-in-use').textContent).toContain('laptop')
    })
    const said = screen.getByTestId('host-in-use').textContent ?? ''
    expect(said.includes('macOS')).toBe(false)
    expect(said.includes('sessions')).toBe(false)
    expect(said.includes('Connected')).toBe(false)
    expect(said).toContain('Reaching laptop')

    // Once the connection follows, the card draws its own facts.
    act(() => {
      release()
    })
    await waitFor(() => {
      expect(screen.getByTestId('host-in-use').textContent).toContain('macOS')
    })
    expect(screen.getByTestId('host-in-use').textContent).not.toContain('Reaching')
  })

  // Offline is said only where contact is known to be lost: while the phone still reaches the
  // computer there is no state, and the card says that it is reaching it.
  it('says no state while a computer is still being reached', async () => {
    const { port, controls } = fakeHost()
    controls.setHostInUse({ kind: 'paired', reference: STUDIO.reference, name: 'studio' })
    controls.setContact({ state: 'unknown' })
    controls.setPairing({ hosts: [{ ...STUDIO, in_contact: null }] })
    show(port, false)
    const card = await screen.findByTestId('host-in-use')
    await waitFor(() => {
      expect(card.textContent).toContain('Reaching studio')
    })
    expect(within(card).queryAllByTestId('status-pill')).toHaveLength(0)
    expect(card.textContent).not.toContain('Offline')
  })

  it('says that a computer refused, in its own words, and never that it is connected', async () => {
    const { port, controls } = fakeHost()
    controls.setHostInUse({ kind: 'paired', reference: STUDIO.reference, name: 'studio' })
    controls.setContact({ state: 'refused', refusal: REFUSAL, request: 'connection' })
    controls.setPairing({ hosts: [STUDIO] })
    show(port)
    const card = await screen.findByTestId('host-in-use')
    await waitFor(() => {
      expect(within(card).queryAllByTestId('status-pill').map((pill) => pill.textContent)).toEqual(['Refused'])
    })
    expect(card.textContent).not.toContain('Connected')
    expect(card.closest('li')?.getAttribute('data-status')).toBe('refused')
    expect(within(card).getByTestId('host-refusal-words').textContent).toContain('may not read this host')
  })

  // A computer that refuses its session list reads as an empty list, so a count is drawn only for
  // the computer in use.
  it('draws a session count only for the computer in use', async () => {
    const { port, controls } = fakeHost()
    controls.setHostInUse({ kind: 'paired', reference: STUDIO.reference, name: 'studio' })
    controls.setPairing({ hosts: [STUDIO, { ...LAPTOP, in_contact: null }] })
    controls.setInboxHosts([
      {
        reference: LAPTOP.reference,
        name: 'laptop',
        inbox_epoch: 1,
        read_serial: 1,
        read_at_ms: Date.now(),
        result: {
          items: [],
          more: false,
          dropped: '0',
          gaps: [],
          quiet_hours: null,
          quiet_hours_provable: true,
          quiet_now: false
        },
        sessions: []
      }
    ])
    show(port)
    const cards = await screen.findByTestId('computer-cards')
    await waitFor(() => {
      expect(cardSaying(cards, 'studio').textContent).toContain('3 sessions')
    })
    expect(cardSaying(cards, 'laptop').textContent).not.toContain('session')
  })

  // A count is a claim about now. From a read that was made longer ago than a count may be taken
  // from, the card says nothing of sessions, and the host's silence since then changes nothing.
  it('draws no session count from a read that was made too long ago', async () => {
    const { port, controls } = fakeHost()
    controls.setHostInUse({ kind: 'paired', reference: STUDIO.reference, name: 'studio' })
    controls.setPairing({ hosts: [STUDIO] })
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'Date'] })
    let answering = true
    show({
      ...port,
      environmentList: () => (answering ? port.environmentList() : new Promise<never>(() => undefined))
    })
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1_000)
    })
    const young = screen.getByTestId('host-in-use').textContent ?? ''
    expect(young).toContain('3 sessions')

    // The host stops answering; the last read it answered is now more than 15 seconds old.
    answering = false
    await act(async () => {
      await vi.advanceTimersByTimeAsync(16_000)
    })
    const old = screen.getByTestId('host-in-use').textContent ?? ''
    expect(old.includes('session')).toBe(false)
    expect(old).toContain('macOS')
  })

  // A card draws the environment that the connection names. A list that holds no such environment
  // is not taken for it by its place in the list, so the card draws no system and no count.
  it('draws no system and no count from a list that holds no environment of the connection', async () => {
    const { port, controls } = fakeHost()
    controls.setHostInUse({ kind: 'paired', reference: STUDIO.reference, name: 'studio' })
    controls.setPairing({ hosts: [STUDIO] })
    let answered = 0
    show(
      {
        ...port,
        environmentList: async () => {
          const list = await port.environmentList()
          answered += 1
          return list
        }
      },
      true,
      'another-environment'
    )
    const card = await screen.findByTestId('host-in-use')
    await waitFor(() => {
      expect(answered).toBeGreaterThan(0)
    })
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0))
    })
    const said = card.textContent ?? ''
    expect(said.includes('macOS')).toBe(false)
    expect(said.includes('session')).toBe(false)
    expect(said).toContain('In use')
  })

  // A tap that changes the computer shows it, in view, and a second tap waits for the first.
  it('says that it is reaching a computer after a tap, and ignores a second tap', async () => {
    const { port, controls } = fakeHost()
    controls.setPairing({ hosts: [STUDIO, { ...LAPTOP, in_contact: null }] })
    const gate = deferred()
    const used: string[] = []
    show({
      ...port,
      hostsUse: async (reference) => {
        used.push(reference)
        await gate.promise
        return port.hostsUse(reference)
      }
    })
    const cards = await screen.findByTestId('computer-cards')
    await userEvent.click(await within(cards).findByTestId('use-host'))
    expect(cardSaying(cards, 'laptop').textContent).toContain('Reaching laptop')
    await userEvent.click(within(cards).getByTestId('use-host'))
    expect(used).toEqual([LAPTOP.reference])

    // Forget is not available while the computer is reached, and the card says why.
    await userEvent.click(within(cardSaying(cards, 'studio')).getByTestId('computer-details-toggle'))
    expect(within(cards).getByTestId('forget-host')).toBeDisabled()
    expect(within(cards).getByTestId('forget-unavailable').textContent).toContain('laptop')

    await act(async () => {
      gate.resolve()
      await gate.promise
    })
    await waitFor(() => {
      expect(controls.usedHosts).toEqual([LAPTOP.reference])
    })
  })

  // Two computers with one name are told apart by the first group of their marks.
  it('shows the first group of the mark beside two computers that have one name', async () => {
    const { port, controls } = fakeHost()
    const twin: HostRow = { ...LAPTOP, name: 'studio' }
    controls.setPairing({ hosts: [STUDIO, twin, { ...LAPTOP, reference: 'office-reference', name: 'office' }] })
    show(port)
    const cards = await screen.findByTestId('computer-cards')
    const notes = within(cards)
      .getAllByTestId('host-mark-note')
      .map((each) => each.textContent)
    expect(notes).toEqual(['3fa9', '41b2'])
  })

  it('shows only the groups that distinguish each computer with the same name', async () => {
    const { port, controls } = fakeHost()
    const hosts = [
      STUDIO,
      { ...LAPTOP, name: 'STUDIO' },
      { ...LAPTOP, reference: 'east', name: ' Studio ', mark: '3fa9-9c0d-77e1-02aa' },
      { ...LAPTOP, reference: 'west', name: 'Studio', mark: '3fa9-1c07-77e1-02aa' },
      { ...LAPTOP, reference: 'outside', name: 'Office', mark: '3fa9-9c0d-77e1-1234' }
    ]
    controls.setPairing({ hosts })
    show(port)
    const cards = await screen.findByTestId('computer-cards')
    const notes = within(cards).getAllByTestId('host-mark-note').map(note => note.textContent)
    expect(notes.sort()).toEqual(['3fa9-1c07-77e1', '3fa9-1c07-b2e4', '3fa9-9c0d', '41b2'])
    expect(controls.usedHosts).toHaveLength(0)
  })

  it('shows both complete marks when all four groups match', async () => {
    const { port, controls } = fakeHost()
    const twin = { ...LAPTOP, name: STUDIO.name, mark: STUDIO.mark }
    controls.setPairing({ hosts: [STUDIO, twin] })
    show(port)
    const cards = await screen.findByTestId('computer-cards')
    const notes = within(cards).getAllByTestId('host-mark-note').map(note => note.textContent)
    expect(notes).toEqual([STUDIO.mark, STUDIO.mark])
    expect(controls.usedHosts).toHaveLength(0)
  })
})

// The computer answered and this build could not read the answer: neither lost nor connected. The
// card says one line that names the computer, the act where the two releases explain it and no act
// where they do not.
describe('the computers place and a computer whose answer could not be read', () => {
  const unread = (versionFit?: VersionFit): OtherHost => ({
    reference: LAPTOP.reference,
    name: 'laptop',
    contact: versionFit === undefined ? { state: 'unread' } : { state: 'unread', version_fit: versionFit },
    inbox_epoch: 1
  })

  /**
   * The card of the laptop, whose pairing row says it is out of contact, with the contact unread. It
   * returns once the card stands and waits for nothing that a case asserts, so a case that fails fails
   * on its own assertion, which waits for the line itself.
   */
  async function laptopCard(fit: VersionFit | undefined, owner = true): Promise<HTMLElement> {
    const { port, controls } = fakeHost()
    controls.setHostInUse({ kind: 'paired', reference: STUDIO.reference, name: 'studio' })
    controls.setPairing({ hosts: [STUDIO, { ...LAPTOP, owner }] })
    controls.setOtherHosts([unread(fit)])
    show(port)
    const cards = await screen.findByTestId('computer-cards')
    return cardSaying(cards, 'laptop')
  }

  it('says one line that names the computer where no fit explains it, and never offline', async () => {
    const card = await laptopCard(undefined)
    await waitFor(() => {
      expect(within(card).getByTestId('host-unread-words').textContent).toBe("Could not read laptop's answer.")
    })
    // The pairing row says out of contact, and the unread state is not that: no pill, no word of loss.
    expect(within(card).queryByTestId('status-pill')).toBeNull()
    expect(card.textContent).not.toContain('Offline')
    expect(card.getAttribute('data-status')).toBe('unknown')
    expect(card.textContent).not.toContain('KalaReach')
  })

  it('says the line of an older release to its owner, naming the computer and the command', async () => {
    const card = await laptopCard('older')
    await waitFor(() => {
      expect(within(card).getByTestId('host-unread-words').textContent).toBe(
        'laptop needs a KalaReach update. Run kr host update there.'
      )
    })
    expect(card.textContent).not.toContain('Offline')
  })

  it('tells a device that is not the owner to ask the owner', async () => {
    const card = await laptopCard('older', false)
    await waitFor(() => {
      expect(within(card).getByTestId('host-unread-words').textContent).toBe(
        'laptop needs a KalaReach update. Ask its owner.'
      )
    })
    expect(card.textContent).not.toContain('kr host update')
  })

  it('tells of a newer release to update the app, naming the computer', async () => {
    const card = await laptopCard('newer')
    await waitFor(() => {
      expect(within(card).getByTestId('host-unread-words').textContent).toBe(
        'laptop has a newer KalaReach than this app. Update this app when its update is out.'
      )
    })
  })

  it('says its line on the card of the computer in use, which is not reached again or offline', async () => {
    const { port, controls } = fakeHost()
    controls.setHostInUse({ kind: 'paired', reference: STUDIO.reference, name: 'studio' })
    controls.setOpenUnread({ versionFit: 'newer' })
    controls.setPairing({ hosts: [{ ...STUDIO, in_contact: false }] })
    show(port, false)
    const card = await screen.findByTestId('host-in-use')
    await waitFor(() => {
      expect(within(card).getByTestId('host-unread-words').textContent).toBe(
        'studio has a newer KalaReach than this app. Update this app when its update is out.'
      )
    })
    expect(card.textContent).not.toContain('Offline')
    expect(card.textContent).not.toContain('Reaching')
    expect(within(card).queryByTestId('status-pill')).toBeNull()
  })
})

describe('forgetting a computer from its card', () => {
  const failure = {
    code: 'RESOURCE_UNAVAILABLE',
    message: 'This computer could not change its records of hosts.',
    user_action: 'nothing'
  }

  /** The cards of two computers with the details of one open. */
  async function twoComputers(port: HostPort): Promise<HTMLElement> {
    show(port)
    return await screen.findByTestId('computer-cards')
  }

  // Each forget and each failure stands by its own computer's reference: one that is slow does not
  // stop another card's question, and one that failed shows on its own card, never beside another's.
  it('keeps each forget and each failure on its own card', async () => {
    const { port, controls } = fakeHost()
    controls.setPairing({ hosts: [STUDIO, { ...LAPTOP, in_contact: null }] })
    const slow = deferred()
    const cards = await twoComputers({
      ...port,
      hostsForget: async (reference) => {
        if (reference === LAPTOP.reference) await slow.promise
        return port.hostsForget(reference)
      }
    })
    const laptop = cardSaying(cards, 'laptop')
    await userEvent.click(within(laptop).getByTestId('computer-details-toggle'))
    await userEvent.click(await within(laptop).findByTestId('forget-host'))
    await userEvent.click(await within(laptop).findByTestId('forget-host-confirm'))
    await within(laptop).findByTestId('forgetting-host')

    // After the second yes the request cannot be taken back: no 'Keep it', no button on the card.
    expect(within(laptop).queryByTestId('keep-host')).toBeNull()
    expect(within(laptop).queryByTestId('forget-host-confirm')).toBeNull()
    // The first card's own controls are gone while its forget is out: it cannot be asked again.
    expect(within(laptop).queryByTestId('forget-host')).toBeNull()
    expect(within(cardSaying(cards, 'studio')).queryByTestId('forgetting-host')).toBeNull()

    // Another card's question opens while the first forget is still out, and nothing on it is
    // locked by the first: neither its Forget nor its yes carries a lock.
    const studio = cardSaying(cards, 'studio')
    await userEvent.click(within(studio).getByTestId('computer-details-toggle'))
    const studioForget = await within(studio).findByTestId<HTMLButtonElement>('forget-host')
    expect(studioForget.disabled).toBe(false)
    expect(studioForget.getAttribute('aria-disabled')).not.toBe('true')
    await userEvent.click(studioForget)
    const question = await within(studio).findByTestId('forget-host-ask')
    const confirm = within(question).getByTestId<HTMLButtonElement>('forget-host-confirm')
    expect(confirm.disabled).toBe(false)
    expect(confirm.getAttribute('aria-disabled')).not.toBe('true')

    // The first computer's failure shows on its own card, outside the details, and not beside the
    // other computer's question.
    await act(async () => {
      slow.reject(failure)
      await slow.promise.catch(() => undefined)
    })
    expect(within(laptop).queryByTestId('forget-host-failure')).not.toBeNull()
    expect(within(studio).queryByTestId('forget-host-failure')).toBeNull()
    expect(within(laptop).getByTestId('forget-host-failure').textContent).toContain('could not change its records')
    expect(controls.forgottenHosts).toEqual([])
  })

  // The last computer is the one that leaves no other: where the other is already being forgotten,
  // its yes is the last one too, and the focus goes to the heading of the pairing flow.
  it('sends the focus to the pairing flow when the last computer goes while another forget is out', async () => {
    const { port, controls } = fakeHost()
    controls.setPairing({ hosts: [STUDIO, { ...LAPTOP, in_contact: null }] })
    const slow = deferred()
    const cards = await twoComputers({
      ...port,
      hostsForget: async (reference) => {
        if (reference === STUDIO.reference) await slow.promise
        return port.hostsForget(reference)
      }
    })
    const studio = cardSaying(cards, 'studio')
    await userEvent.click(within(studio).getByTestId('computer-details-toggle'))
    await userEvent.click(await within(studio).findByTestId('forget-host'))
    await userEvent.click(await within(studio).findByTestId('forget-host-confirm'))
    await within(studio).findByTestId('forgetting-host')

    const laptop = cardSaying(cards, 'laptop')
    await userEvent.click(within(laptop).getByTestId('computer-details-toggle'))
    await userEvent.click(await within(laptop).findByTestId('forget-host'))
    await userEvent.click(await within(laptop).findByTestId('forget-host-confirm'))
    await waitFor(() => {
      expect(controls.forgottenHosts).toEqual([LAPTOP.reference])
    })

    await act(async () => {
      slow.resolve()
      await slow.promise
    })
    const heading = await screen.findByRole('heading', { name: 'Pair another computer' })
    await waitFor(() => {
      expect(document.activeElement === heading).toBe(true)
    })
  })

  // From the second yes nothing takes the request back, so while another computer is being reached
  // the yes waits, as the Forget that asks does.
  it('holds back the yes of a forget while another computer is being reached', async () => {
    const { port, controls } = fakeHost()
    controls.setPairing({ hosts: [STUDIO, { ...LAPTOP, in_contact: null }] })
    const gate = deferred()
    const cards = await twoComputers({
      ...port,
      hostsUse: async (reference) => {
        await gate.promise
        return port.hostsUse(reference)
      }
    })
    const studio = cardSaying(cards, 'studio')
    await userEvent.click(within(studio).getByTestId('computer-details-toggle'))
    await userEvent.click(await within(studio).findByTestId('forget-host'))
    const yes = await within(studio).findByTestId<HTMLButtonElement>('forget-host-confirm')
    expect(yes.disabled).toBe(false)

    await userEvent.click(within(cardSaying(cards, 'laptop')).getByTestId('use-host'))
    expect(within(studio).getByTestId<HTMLButtonElement>('forget-host-confirm').disabled).toBe(true)
    await userEvent.click(yes)
    expect(controls.forgottenHosts).toEqual([])

    await act(async () => {
      gate.resolve()
      await gate.promise
    })
    await waitFor(() => {
      expect(controls.usedHosts).toEqual([LAPTOP.reference])
    })
  })
})
