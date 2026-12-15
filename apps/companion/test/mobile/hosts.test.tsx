/**
 * A phone pairs with a host and talks to it: the Computers place offers the pairing entry and one
 * card for each computer already paired, choosing one sends the application's commands there, and
 * the voice screen is not reached from the phone.
 *
 * The scripted host stands in for native code. What these hold it to is what the person sees and
 * what the page asked native code for; the paired connection itself is proved against a real host
 * in the backend's own suite.
 */

import { act, cleanup, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, describe, expect, it } from 'vitest'

import { AppProvider } from '../../src/app/state'
import { fakeHost, type FakeHostControls } from '../../src/host/fake'
import type { HostRow } from '../../src/host/port'
import { MobileApp } from '../../src/mobile/MobileApp'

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

function start(): { controls: FakeHostControls } {
  const { port, controls } = fakeHost()
  render(
    <AppProvider port={port}>
      <MobileApp surface="ios" />
    </AppProvider>
  )
  return { controls }
}

async function openTab(name: string): Promise<void> {
  await userEvent.click(await screen.findByRole('button', { name }))
}

/** The phone with these computers already paired, on the Computers place. */
async function startWith(hosts: readonly HostRow[]): Promise<{ controls: FakeHostControls }> {
  const { controls } = start()
  act(() => {
    controls.setPairing({ hosts })
  })
  await openTab('Computers')
  return { controls }
}

/** Opens the details of the only card. */
async function openDetails(): Promise<void> {
  await userEvent.click(await screen.findByTestId('computer-details-toggle'))
}

describe('the Computers place of a phone', () => {
  // KR-REQ-13.09: the pairing entry is on the Computers place, where a person looks for computers:
  // it is the place itself while none is paired, and one press away once there is a card.
  it('offers the pairing entry, and shows a card for each computer this phone is paired with', async () => {
    const { controls } = start()
    await openTab('Computers')
    expect(await screen.findByRole('heading', { name: 'Pair another computer' })).toBeInTheDocument()
    expect(screen.queryByTestId('computer-cards')).toBeNull()

    // A computer that pairs while the flow shows does not take the flow away.
    act(() => {
      controls.setPairing({ hosts: [STUDIO] })
    })
    await userEvent.click(await screen.findByTestId('pairing-back'))
    const cards = await screen.findByTestId('computer-cards')
    // The empty list opened pairing automatically. No button requested focus on return.
    expect(screen.getByTestId('pair-another')).not.toHaveFocus()
    expect(within(cards).getByText('studio')).toBeInTheDocument()
    await openDetails()
    expect(screen.getByTestId('computer-details').textContent).toContain('Can view sessions')
    expect(screen.getByTestId('host-mark')).toHaveTextContent('3fa9-1c07-b2e4-77ab')

    await userEvent.click(screen.getByTestId('pair-another'))
    expect(await screen.findByRole('heading', { name: 'Pair another computer' })).toBeInTheDocument()
  })

  // The pairing screen of a phone speaks of this phone, offers the scanner and the
  // picker the device reports, and gives the pairing column its sources.
  it('speaks of this phone and offers the scanner the device reports', async () => {
    const { controls } = start()
    await openTab('Computers')
    await screen.findByRole('heading', { name: 'Pair another computer' })
    expect(screen.queryByTestId('scan-code')).toBeNull()
    act(() => {
      controls.setPairing({ sources: { camera: true, photo: true } })
    })
    expect(await screen.findByTestId('scan-code')).toBeInTheDocument()
    expect(screen.getByTestId('choose-photo')).toBeInTheDocument()
    expect(screen.getByTestId('device-name').textContent).toMatch(/^This phone appears as /)
    act(() => {
      controls.setPairing({
        state: {
          state: 'awaiting_approval',
          value: 'f3c1 46fd',
          expires_at_ms: null,
          rights: ['session.view'],
          authority: 'view sessions',
          grant_expires_at_ms: null
        }
      })
    })
    expect(await screen.findByText(/If another phone is already paired, approve this phone there only if it shows the same value/)).toBeInTheDocument()
  })

  // A phone held beside the host's screen to compare the value keeps its screen on
  // for as long as the value shows, and lets it sleep again when the value goes.
  it('keeps the screen on while the value shows and lets it sleep when it goes', async () => {
    const { controls } = start()
    await openTab('Computers')
    await screen.findByRole('heading', { name: 'Pair another computer' })
    expect(controls.keptAwake.on).toBe(false)
    act(() => {
      controls.setPairing({
        state: {
          state: 'awaiting_approval',
          value: 'f3c1 46fd',
          expires_at_ms: null,
          rights: ['session.view'],
          authority: 'view sessions',
          grant_expires_at_ms: null
        }
      })
    })
    await waitFor(() => {
      expect(controls.keptAwake.on).toBe(true)
    })
    act(() => {
      controls.setPairing({ state: { state: 'idle' } })
    })
    await waitFor(() => {
      expect(controls.keptAwake.on).toBe(false)
    })
  })

  // KR-REQ-13.08: choosing a host sends the commands there, and says which one is in use.
  it('sends the commands to the host the person chooses, and says it is in use', async () => {
    const { controls } = await startWith([STUDIO])
    await userEvent.click(await screen.findByTestId('use-host'))
    await waitFor(() => {
      expect(controls.usedHosts).toEqual(['studio-reference'])
    })
    expect(await screen.findByTestId('host-in-use')).toHaveTextContent('In use')
    expect(screen.queryByTestId('use-host')).toBeNull()
  })

  it('says why a host could not be used, and leaves the choice open', async () => {
    const { port, controls } = fakeHost()
    const refused = {
      code: 'INVALID_ARGUMENT',
      message: 'This computer is not paired with that host.',
      user_action: 'nothing'
    }
    render(
      <AppProvider port={{ ...port, hostsUse: () => Promise.reject(refused) }}>
        <MobileApp surface="ios" />
      </AppProvider>
    )
    act(() => {
      controls.setPairing({ hosts: [STUDIO] })
    })
    await openTab('Computers')
    await userEvent.click(await screen.findByTestId('use-host'))
    expect((await screen.findByTestId('use-host-failure')).textContent).toContain(
      'not paired with that host'
    )
    expect(screen.getByTestId('use-host')).toHaveAttribute('aria-disabled', 'false')
  })
})

describe('forgetting a host on a phone', () => {
  // KR-REQ-13.08: a host this phone cannot reach any more, one that revoked it among them, stays
  // listed until the person forgets it. Forgetting asks first, because this phone cannot reach the
  // host again from here; the safe answer has the focus, and keeping the host puts it back where it
  // was.
  it('asks before it forgets a host, and forgets it once the person says so', async () => {
    const { controls } = await startWith([STUDIO])
    // Forget stands behind the card's details, and nothing is asked or removed before it is pressed.
    expect(screen.queryByTestId('forget-host')).toBeNull()
    await openDetails()
    expect(controls.forgottenHosts).toEqual([])
    await userEvent.click(await screen.findByTestId('forget-host'))
    // One press only asks: nothing is removed before the confirmation.
    expect(controls.forgottenHosts).toEqual([])
    const question = await screen.findByTestId('forget-host-ask')
    expect(question).toHaveTextContent('Forget studio?')
    // What is true now: the host keeps any access it still gives this phone, and the phone does
    // not promise a way back that the host would refuse.
    expect(question).toHaveTextContent('still lets this phone in until you remove the phone there')
    expect(question).not.toHaveTextContent('pair with it again')
    expect(question).not.toHaveTextContent('confirming requests')
    expect(screen.getByTestId('keep-host')).toHaveFocus()
    expect(controls.forgottenHosts).toEqual([])

    await userEvent.click(screen.getByTestId('keep-host'))
    expect(screen.queryByTestId('forget-host-ask')).toBeNull()
    expect(screen.getByTestId('forget-host')).toHaveFocus()
    expect(controls.forgottenHosts).toEqual([])

    await userEvent.click(screen.getByTestId('forget-host'))
    await userEvent.click(await screen.findByTestId('forget-host-confirm'))
    await waitFor(() => {
      expect(controls.forgottenHosts).toEqual(['studio-reference'])
    })
    await waitFor(() => {
      expect(screen.queryByTestId('computer-cards')).toBeNull()
    })
    const heading = await screen.findByRole('heading', { name: 'Pair another computer' })
    expect(await screen.findByText(/studio is forgotten/)).toBeInTheDocument()
    // The last computer is gone: the focus goes to the heading of the flow that takes its place.
    await waitFor(() => {
      expect(heading).toHaveFocus()
    })
  })

  // KR-REQ-13.08: the host in use that is forgotten is the host the commands stop going to.
  it('leaves the commands going nowhere when the host in use is forgotten', async () => {
    const { controls } = await startWith([{ ...STUDIO, in_use: true }])
    await openDetails()
    await userEvent.click(await screen.findByTestId('forget-host'))
    await userEvent.click(await screen.findByTestId('forget-host-confirm'))
    await waitFor(() => {
      expect(controls.forgottenHosts).toEqual(['studio-reference'])
    })
    // Native code names no computer in use once the one in use is forgotten.
    act(() => {
      controls.setHostInUse(null)
    })
    await openTab('Sessions')
    const none = await screen.findByTestId('no-computer-in-use')
    expect(none).toHaveTextContent('No computer in use')
    // The one way out of it leads to the place where a computer is chosen.
    await userEvent.click(within(none).getByRole('button', { name: 'Open Computers' }))
    expect(await screen.findByRole('heading', { name: 'Pair another computer' })).toBeInTheDocument()
  })

  it('says why a host could not be forgotten, and leaves it listed', async () => {
    const { port, controls } = fakeHost()
    const refused = {
      code: 'RESOURCE_UNAVAILABLE',
      message: 'This computer could not change its records of hosts.',
      user_action: 'nothing'
    }
    render(
      <AppProvider port={{ ...port, hostsForget: () => Promise.reject(refused) }}>
        <MobileApp surface="ios" />
      </AppProvider>
    )
    act(() => {
      controls.setPairing({ hosts: [STUDIO] })
    })
    await openTab('Computers')
    await openDetails()
    await userEvent.click(await screen.findByTestId('forget-host'))
    await userEvent.click(await screen.findByTestId('forget-host-confirm'))
    expect((await screen.findByTestId('forget-host-failure')).textContent).toContain(
      'could not change its records'
    )
    // After the second yes nothing takes the request back, so no 'Keep it' stands; the card goes
    // back to its Forget, which has the focus and can be pressed again.
    expect(screen.queryByTestId('keep-host')).toBeNull()
    expect(screen.queryByTestId('forget-host-confirm')).toBeNull()
    await waitFor(() => {
      expect(screen.getByTestId('forget-host')).toHaveFocus()
    })
    expect(within(screen.getByTestId('computer-cards')).getByText('studio')).toBeInTheDocument()

    // Pressed again, Forget asks the question afresh, and the failure that was shown is gone.
    await userEvent.click(screen.getByTestId('forget-host'))
    const again = await screen.findByTestId('forget-host-ask')
    expect(again.textContent ?? '').toContain('Forget studio?')
    expect(screen.queryByTestId('forget-host-failure')).toBeNull()
  })

  // KR-REQ-13.08: a host this phone owns says what else stops: its confirmations.
  it('says that the phone stops confirming requests when the host is one it owns', async () => {
    await startWith([{ ...STUDIO, owner: true }])
    await openDetails()
    await userEvent.click(await screen.findByTestId('forget-host'))
    expect(await screen.findByTestId('forget-host-ask')).toHaveTextContent(
      'This phone also stops confirming its requests.'
    )
  })
})

describe('the lists of a phone', () => {
  // KR-REQ-13.08: what one host listed is not left on the screen once that host is not the one being
  // reached, and the lists are read again from the host that is.
  it('shows nothing of a host once it is lost, and reads the lists again when one is reached', async () => {
    const { controls } = start()
    // A computer is in use, so its loss is a loss of that computer.
    act(() => {
      controls.setHostInUse({ kind: 'paired', reference: STUDIO.reference, name: STUDIO.name })
    })
    await openTab('Sessions')
    expect(await screen.findByText('Session 1')).toBeInTheDocument()

    act(() => {
      controls.setConnected(false)
    })
    // A computer that is not reached is offline, a calm state of its own and no failure.
    const offline = await screen.findByTestId('in-use-state')
    // The pill's own kind says it, not a word beside it.
    expect(within(offline).getByTestId('status-pill').getAttribute('data-status')).toBe('offline')
    expect(offline).toHaveTextContent('Offline')
    expect(screen.queryByText('Session 1')).toBeNull()

    act(() => {
      controls.setConnected(true)
    })
    expect(await screen.findByText('Session 1')).toBeInTheDocument()
  })
})

describe('the sessions list of a phone against a host that holds it to the operation (KR-REQ-13.08)', () => {
  // A host refuses an operation's parameters when one is missing, so a list read with fewer than the
  // operation names shows the person that the sessions could not be read. The scripted host answers
  // whatever it is sent, so what the screen sends is what is checked.
  it('reads the list with every parameter the operation names', async () => {
    const { port } = fakeHost()
    const asked: unknown[] = []
    const read = port.sessionList.bind(port)
    port.sessionList = (params) => {
      asked.push(params)
      return read(params)
    }
    render(
      <AppProvider port={port}>
        <MobileApp surface="android" />
      </AppProvider>
    )
    await openTab('Sessions')
    expect(await screen.findByText('Session 1')).toBeInTheDocument()
    expect(asked.length).toBeGreaterThan(0)
    for (const params of asked) {
      expect(params).toEqual({ environment_id: null, include_closed: false })
    }
  })
})

describe('the lists of a phone, when the host changes', () => {
  // KR-REQ-13.08: choosing another host while one is reached shows nothing of the first host's
  // sessions: not before the second answers, not when it answers, and not when it refuses to. A row
  // of one host is never a row that asks another.
  it('shows no session of the first host before the second answers, or when it answers or refuses', async () => {
    const { controls } = start()
    await openTab('Sessions')
    expect(await screen.findByText('Session 1')).toBeInTheDocument()

    const held = controls.hold('sessionList')
    act(() => {
      controls.switchHost('another-environment')
    })
    await waitFor(() => {
      expect(held.count).toBeGreaterThan(0)
    })
    expect(screen.queryByText('Session 1')).toBeNull()
    held.release()
    expect(await screen.findByText('No sessions yet.')).toBeInTheDocument()
    expect(screen.queryByText('Session 1')).toBeNull()
  })

  it('shows no session of the first host when the second refuses to list its own', async () => {
    const { controls } = start()
    await openTab('Sessions')
    expect(await screen.findByText('Session 1')).toBeInTheDocument()
    act(() => {
      controls.switchHost('another-environment', { refuseSessionList: true })
    })
    expect(await screen.findByText(/may not list the sessions of this host/)).toBeInTheDocument()
    expect(screen.queryByText('Session 1')).toBeNull()
  })

  it('shows no host of the first connection before the second answers, and then the second', async () => {
    const { controls } = await startWith([{ ...STUDIO, in_use: true }])
    // The connection is to the computer the card names, so the card draws the connection's facts.
    act(() => {
      controls.setHostInUse({ kind: 'paired', reference: STUDIO.reference, name: STUDIO.name })
    })
    await openDetails()
    expect(await screen.findByText('studio · macOS')).toBeInTheDocument()

    const held = controls.hold('environmentList')
    act(() => {
      controls.switchHost('another-environment')
    })
    await waitFor(() => {
      expect(held.count).toBeGreaterThan(0)
    })
    expect(screen.queryByText('studio · macOS')).toBeNull()
    held.release()
    expect(await screen.findByText('another host · Linux')).toBeInTheDocument()
    expect(screen.queryByText('studio · macOS')).toBeNull()
  })
})

describe('the hosts list of a phone, when the second host refuses', () => {
  // KR-REQ-13.08: a host that refuses to list its own environments leaves nothing of the first.
  it('shows no host of the first connection when the second refuses to list its own', async () => {
    const { controls } = await startWith([{ ...STUDIO, in_use: true }])
    // The connection is to the computer the card names, so the card draws the connection's facts.
    act(() => {
      controls.setHostInUse({ kind: 'paired', reference: STUDIO.reference, name: STUDIO.name })
    })
    await openDetails()
    expect(await screen.findByText('studio · macOS')).toBeInTheDocument()
    act(() => {
      controls.switchHost('another-environment', { refuseEnvironmentList: true })
    })
    expect(
      await screen.findByText(/may not list the environments of this host/)
    ).toBeInTheDocument()
    expect(screen.queryByText('studio · macOS')).toBeNull()
  })
})

describe('a page that is loaded while the device holds a call', () => {
  // This build leaves the voice screen out: a held call does not take the page to it.
  it('does not open the voice screen', async () => {
    const { port, controls } = fakeHost()
    controls.holdAVoiceCall()
    render(
      <AppProvider port={port}>
        <MobileApp surface="ios" />
      </AppProvider>
    )
    expect(await screen.findByRole('heading', { name: 'Needs you' })).toBeInTheDocument()
    await act(async () => {
      await port.voiceCallState()
    })
    expect(screen.queryByRole('button', { name: 'Mute microphone' })).toBeNull()
    expect(screen.queryByRole('button', { name: 'End session' })).toBeNull()
  })

  // A tap on a notification already chose the attention screen, so the call does not take the page
  // from it.
  it('stays on the attention screen that a notification tap opened', async () => {
    const { port, controls } = fakeHost()
    controls.holdAVoiceCall()
    controls.routeNextTapTo('attention')
    render(
      <AppProvider port={port}>
        <MobileApp surface="ios" />
      </AppProvider>
    )
    expect(await screen.findByRole('heading', { name: 'Needs you' })).toBeInTheDocument()
    await act(async () => {
      await port.voiceCallState()
    })
    expect(screen.queryByRole('button', { name: 'Mute microphone' })).toBeNull()
    expect(screen.getByRole('heading', { name: 'Needs you' })).toBeInTheDocument()
  })

  // The person pressed a tab before the call's state came back, and the page stays where they went.
  it('keeps the tab that was pressed before the call state answered', async () => {
    const { port, controls } = fakeHost()
    controls.holdAVoiceCall()
    let answer: () => void = () => undefined
    const late = new Promise<void>((resolve) => {
      answer = resolve
    })
    const slow = { ...port, voiceCallState: () => late.then(() => port.voiceCallState()) }
    render(
      <AppProvider port={slow}>
        <MobileApp surface="ios" />
      </AppProvider>
    )
    await openTab('Computers')
    expect(await screen.findByRole('heading', { name: 'Computers' })).toBeInTheDocument()
    await act(async () => {
      answer()
      await late
    })
    expect(screen.queryByRole('button', { name: 'Mute microphone' })).toBeNull()
    expect(screen.getByRole('heading', { name: 'Computers' })).toBeInTheDocument()
  })
})

describe('the pairing entry on a phone', () => {
  // KR-REQ-13.04: opening the Hosts tab raises no keyboard. The code field is there to be tapped,
  // and the screen is a place among four, not a form the person came to fill.
  it('does not take focus when the Computers tab opens', async () => {
    start()
    await openTab('Computers')
    const field = await screen.findByLabelText('Pairing code')
    expect(document.activeElement).not.toBe(field)
  })
})

const OWN_SERVICE = { origin: 'https://pair.example.org', host: 'pair.example.org', is_default: false }

/** The pairing entry of the Computers tab, drawn and waiting for a code. */
async function openPairingEntry(): Promise<{ controls: FakeHostControls }> {
  const { controls } = start()
  await openTab('Computers')
  await screen.findByLabelText('Pairing code')
  return { controls }
}

/** An attempt that ended because the service does not offer pairing, which offers to change it. */
async function failAtTheService(controls: FakeHostControls): Promise<void> {
  await act(async () => {
    controls.setPairing({
      state: {
        state: 'ended',
        failure: { kind: 'service_not_pairing', tries_left: null },
        mode: 'code',
        service: 'reach.kala.to'
      }
    })
  })
  await userEvent.click(await screen.findByTestId('failure-action'))
  await screen.findByTestId('service-input')
}

describe('the service row of the pairing entry on a phone', () => {
  // The setting lives under Settings, Advanced: a person who pairs a computer is not shown it.
  it('does not name the built-in service, and keeps the line that says how this phone appears', async () => {
    await openPairingEntry()
    expect(screen.queryByTestId('pairing-service')).toBeNull()
    expect(screen.queryByTestId('change-service')).toBeNull()
    expect(screen.queryByTestId('device-name')).not.toBeNull()
  })

  // A service of the person's own is always said, so that a code is never sent to it unseen.
  it('names a service that the person chose, with its address', async () => {
    const { controls } = await openPairingEntry()
    await act(async () => {
      controls.setPairing({ origin: OWN_SERVICE })
    })
    expect(screen.queryByTestId('pairing-service')?.textContent).toBe('pair.example.org')
    expect(screen.queryByTestId('change-service')).not.toBeNull()
  })

  // The failure's action says it opens the form, so the form and the row stand in view with it.
  it('shows the row with the form when the failure action changes the service, and drops it when the form closes', async () => {
    const { controls } = await openPairingEntry()
    await failAtTheService(controls)
    expect(screen.queryByTestId('pairing-service')?.textContent).toBe('reach.kala.to')
    expect(screen.queryByTestId('change-service')).not.toBeNull()
    expect(screen.queryByTestId('service-input')).not.toBeNull()
    await userEvent.click(screen.getByTestId('change-service'))
    expect(screen.queryByTestId('service-input')).toBeNull()
    expect(screen.queryByTestId('pairing-service')).toBeNull()
    expect(screen.queryByTestId('change-service')).toBeNull()
  })

  it('keeps focus on the screen when the row leaves with the form', async () => {
    const { controls } = await openPairingEntry()
    await failAtTheService(controls)
    await userEvent.click(screen.getByTestId('change-service'))
    expect(document.activeElement).toBe(screen.getByRole('heading', { name: 'Pair another computer' }))
  })

  it('keeps the row of a service that the person chose when the form closes', async () => {
    const { controls } = await openPairingEntry()
    await act(async () => {
      controls.setPairing({ origin: OWN_SERVICE })
    })
    await userEvent.click(screen.getByTestId('change-service'))
    expect(screen.queryByTestId('service-input')).not.toBeNull()
    await userEvent.click(screen.getByTestId('change-service'))
    expect(screen.queryByTestId('service-input')).toBeNull()
    expect(screen.queryByTestId('pairing-service')?.textContent).toBe('pair.example.org')
  })
})
