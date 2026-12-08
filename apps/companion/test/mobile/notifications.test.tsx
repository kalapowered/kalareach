/**
 * A phone turns notifications on for the host it is paired with, and a tap on one opens the
 * application on what needs the person.
 *
 * The scripted host stands in for native code: it says where notifications stand and records what
 * the page asked for. The steps native code takes (the system's permission, the notification
 * service, the challenge, the host's destination) are proved on the devices and in the backend's
 * own suite; what these hold the page to is what the person sees, the one thing they can do, and
 * that a tap on a notification lands on the attention screen. No case here names a requirement row:
 * the clauses of those rows (a credential registered, an action that reaches the host) are shown
 * by the backend suite and the device legs, and no assertion here shows one.
 */

import { act, cleanup, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, describe, expect, it } from 'vitest'

import { AppProvider } from '../../src/app/state'
import { fakeHost, type FakeHostControls } from '../../src/host/fake'
import type { HostPort, HostRow, PushView } from '../../src/host/port'
import { MobileApp } from '../../src/mobile/MobileApp'

afterEach(() => {
  cleanup()
})

const STUDIO: HostRow = {
  reference: 'studio-reference',
  in_use: true,
  name: 'studio',
  mark: '3fa9-1c07-b2e4-77ab',
  owner: false,
  authority: 'answer questions',
  grant_expires_at_ms: null,
  in_contact: true
}

function start(): { controls: FakeHostControls } {
  const { port, controls } = fakeHost()
  controls.setPairing({ hosts: [STUDIO] })
  render(
    <AppProvider port={port}>
      <MobileApp surface="ios" />
    </AppProvider>
  )
  return { controls }
}

/** A page whose answer to the Previews command is held until the test lets it go. */
function startHoldingTheAnswerToPreviews(): {
  controls: FakeHostControls
  letItGo: () => Promise<void>
} {
  const { port, controls } = fakeHost()
  controls.setPairing({ hosts: [STUDIO] })
  let open!: () => void
  const gate = new Promise<void>((resolve) => {
    open = resolve
  })
  const answers: Promise<PushView>[] = []
  const slow: HostPort = {
    ...port,
    pushPreviews: (reference, on) => {
      const answer = port.pushPreviews(reference, on).then(async (view) => {
        await gate
        return view
      })
      answers.push(answer)
      return answer
    }
  }
  render(
    <AppProvider port={slow}>
      <MobileApp surface="ios" />
    </AppProvider>
  )
  return {
    controls,
    letItGo: async () => {
      await act(async () => {
        open()
        await Promise.all(answers)
      })
    }
  }
}

async function openHosts(): Promise<HTMLElement> {
  await userEvent.click(await screen.findByRole('button', { name: 'Computers' }))
  // Each computer's own notifications stand in the pairing flow, one press from the cards.
  await userEvent.click(await screen.findByTestId('pair-another'))
  return screen.findByTestId('host-notifications')
}

describe('the notifications of a paired host', () => {
  it('says they are off and offers the one thing the person can do', async () => {
    start()
    const row = await openHosts()
    expect(within(row).getByTestId('notifications-words').textContent).toBe('Notifications are off.')
    expect(within(row).getByRole('button', { name: 'Turn on notifications' })).toBeInTheDocument()
    expect(within(row).queryByTestId('notifications-settings')).toBeNull()
  })

  it('asks native code for the host the row belongs to, and says which step it is on', async () => {
    const person = userEvent.setup()
    const { controls } = start()
    const row = await openHosts()
    await person.click(within(row).getByRole('button', { name: 'Turn on notifications' }))
    await waitFor(() => {
      expect(controls.pushEnabled).toEqual(['studio-reference'])
    })
    const words = await within(row).findByText('Asking for permission.')
    // A step in progress is a status, said politely. Nothing is wrong, so it is not an alert.
    expect(words.parentElement).toHaveAttribute('role', 'status')
    expect(within(row).queryByRole('button', { name: 'Turn on notifications' })).toBeNull()
    expect(within(row).queryByRole('alert')).toBeNull()
  })

  it('follows what native code publishes, and offers nothing once they are on', async () => {
    const { controls } = start()
    const row = await openHosts()
    act(() => {
      controls.setPush({
        available: true,
        hosts: [
          { reference: 'studio-reference', state: 'on', words: '', settings: false, previews: true }
        ]
      })
    })
    await waitFor(() => {
      expect(row).toHaveAttribute('data-state', 'on')
    })
    expect(within(row).getByTestId('notifications-words').textContent).not.toBe('')
    expect(within(row).queryByRole('button')).toBeNull()
  })

  it('offers the choice of previews once they are on, and passes it to native code for this host', async () => {
    const person = userEvent.setup()
    const { controls } = start()
    const row = await openHosts()
    expect(within(row).queryByRole('switch', { name: 'Show previews' })).toBeNull()
    act(() => {
      controls.setPush({
        available: true,
        hosts: [
          { reference: 'studio-reference', state: 'on', words: '', settings: false, previews: true }
        ]
      })
    })
    const choice = await within(row).findByRole('switch', { name: 'Show previews' })
    expect(choice).toHaveAttribute('aria-checked', 'true')
    // The help beside the switch is its description.
    expect(choice).toHaveAccessibleDescription(/\S/)
    await person.click(choice)
    expect(controls.pushPreviewChoices).toEqual([{ reference: 'studio-reference', on: false }])
    // The choice reads as made at once; the host is told next, and the switch waits meanwhile.
    expect(within(row).getByRole('switch', { name: 'Show previews' })).toHaveAttribute(
      'aria-checked',
      'false'
    )
    expect(within(row).getByRole('switch', { name: 'Show previews' })).toHaveAttribute(
      'aria-disabled',
      'true'
    )
  })

  it('keeps the view read last when the answer to an earlier command arrives after it', async () => {
    const person = userEvent.setup()
    const { controls, letItGo } = startHoldingTheAnswerToPreviews()
    const row = await openHosts()
    const on = {
      available: true,
      hosts: [
        {
          reference: 'studio-reference',
          state: 'on' as const,
          words: '',
          settings: false,
          previews: true
        }
      ]
    }
    act(() => {
      controls.setPush(on)
    })
    const choice = await within(row).findByRole('switch', { name: 'Show previews' })
    // Previews are turned off, and the answer to that is on its way.
    await person.click(choice)
    expect(within(row).getByRole('switch', { name: 'Show previews' })).toHaveAttribute('aria-checked', 'false')
    // Native code reads a later view before the answer arrives: previews are on again.
    act(() => {
      controls.setPush(on)
    })

    await letItGo()

    // The older answer says Off. The page keeps what was read after it, and the switch, which showed
    // the choice until the answer came, now shows that.
    await waitFor(() => {
      expect(within(row).getByRole('switch', { name: 'Show previews' })).toHaveAttribute('aria-checked', 'true')
    })
    expect(within(row).getByRole('switch', { name: 'Show previews' })).not.toHaveAttribute('aria-disabled')
  })

  it('keeps the recorded choice where a step stopped, and offers it for change', async () => {
    const { controls } = start()
    const row = await openHosts()
    act(() => {
      controls.setPush({
        available: true,
        hosts: [
          {
            reference: 'studio-reference',
            state: 'needs_attention',
            words: 'The host did not take this phone as a destination: it did not answer.',
            settings: false,
            previews: false
          }
        ]
      })
    })
    const choice = await within(row).findByRole('switch', { name: 'Show previews' })
    expect(choice).toHaveAttribute('aria-checked', 'false')
    expect(choice).not.toHaveAttribute('aria-disabled')
  })

  // The system's setting is the person's alone: the page says so in words and links to it.
  it('names what the person has to change in the system and links to its settings', async () => {
    const person = userEvent.setup()
    const { controls } = start()
    const row = await openHosts()
    act(() => {
      controls.setPush({
        available: true,
        hosts: [
          {
            reference: 'studio-reference',
            state: 'needs_attention',
            words: 'Notifications are turned off for KalaReach in Settings.',
            settings: true,
            previews: true
          }
        ]
      })
    })
    const words = await within(row).findByText(
      'Notifications are turned off for KalaReach in Settings.'
    )
    // The same live region says the stop, so a change from a step to a stop is announced.
    expect(words.parentElement).toHaveAttribute('role', 'status')
    expect(within(row).getByRole('button', { name: 'Try again' })).toBeInTheDocument()
    expect(controls.settingsOpened.count).toBe(0)
    await person.click(within(row).getByRole('button', { name: 'Open Settings' }))
    expect(controls.settingsOpened.count).toBe(1)
  })

  it('offers the system settings only where the system is what stopped it', async () => {
    const { controls } = start()
    const row = await openHosts()
    act(() => {
      controls.setPush({
        available: true,
        hosts: [
          {
            reference: 'studio-reference',
            state: 'needs_attention',
            words: 'The host did not answer. Try again when it is reachable.',
            settings: false,
            previews: true
          }
        ]
      })
    })
    await within(row).findByText('The host did not answer. Try again when it is reachable.')
    expect(within(row).getByRole('button', { name: 'Try again' })).toBeInTheDocument()
    expect(within(row).queryByRole('button', { name: 'Open Settings' })).toBeNull()
  })

  // A registration the host may or may not have taken is told as that, with the earlier result in
  // the words. The one thing offered is to register again, and the request names the registration
  // the person was shown, so that a request made against a view the host has left sends nothing.
  it('offers to register again after an outcome nobody knows, naming the registration shown', async () => {
    const person = userEvent.setup()
    const { controls } = start()
    const row = await openHosts()
    act(() => {
      controls.setPush({
        available: true,
        hosts: [
          {
            reference: 'studio-reference',
            state: 'needs_attention',
            words:
              'The host may or may not have taken this phone as a destination: the connection ended after the request was sent.',
            settings: false,
            previews: true,
            unknown: { action_id: '6f1c2a40-8a1e-4b6d-9d57-0c4f3a6e1b11' }
          }
        ]
      })
    })
    expect(await within(row).findByText(/may or may not have taken this phone/)).toBeInTheDocument()
    expect(within(row).queryByRole('button', { name: 'Try again' })).toBeNull()

    await person.click(within(row).getByRole('button', { name: 'Turn on notifications again' }))

    await waitFor(() => {
      expect(controls.pushEnabledAfter).toEqual(['6f1c2a40-8a1e-4b6d-9d57-0c4f3a6e1b11'])
    })
  })

  it('names no registration when the host refused it, and offers Try again as before', async () => {
    const person = userEvent.setup()
    const { controls } = start()
    const row = await openHosts()
    act(() => {
      controls.setPush({
        available: true,
        hosts: [
          {
            reference: 'studio-reference',
            state: 'needs_attention',
            words: 'The host did not take this phone as a destination: it refused.',
            settings: false,
            previews: true
          }
        ]
      })
    })
    await within(row).findByText(/it refused/)
    expect(within(row).queryByRole('button', { name: 'Turn on notifications again' })).toBeNull()

    await person.click(within(row).getByRole('button', { name: 'Try again' }))

    await waitFor(() => {
      expect(controls.pushEnabledAfter).toEqual([undefined])
    })
  })

  it('looks again each time the application comes to the front, whichever screen it is on', async () => {
    const { controls } = start()
    // The application opens on the attention screen and the person never opens Hosts.
    await screen.findByRole('button', { name: 'Computers' })
    await waitFor(() => {
      expect(controls.pushLooks.count).toBeGreaterThan(0)
    })
    const before = controls.pushLooks.count
    // A person who left to change the system's setting comes back to the screen they left.
    act(() => {
      document.dispatchEvent(new Event('visibilitychange'))
    })
    await waitFor(() => {
      expect(controls.pushLooks.count).toBeGreaterThan(before)
    })
    expect(screen.queryByTestId('host-notifications')).toBeNull()
  })

  it('shows nothing of notifications on a device that has none', async () => {
    const { port, controls } = fakeHost()
    controls.setPairing({ hosts: [STUDIO] })
    controls.setPush({ available: false, hosts: [] })
    render(
      <AppProvider port={port}>
        <MobileApp surface="ios" />
      </AppProvider>
    )
    await userEvent.click(await screen.findByRole('button', { name: 'Computers' }))
    await screen.findByTestId('computer-cards')
    expect(screen.queryByTestId('host-notifications')).toBeNull()
  })
})

describe('a tap on a notification', () => {
  const current = (): string =>
    screen.getAllByRole('button').find((each) => each.getAttribute('aria-current') === 'page')
      ?.textContent ?? ''
  const comesToTheFront = (): void => {
    act(() => {
      document.dispatchEvent(new Event('visibilitychange'))
    })
  }
  const onHosts = async (): Promise<FakeHostControls> => {
    const { port, controls } = fakeHost()
    render(
      <AppProvider port={port}>
        <MobileApp surface="ios" />
      </AppProvider>
    )
    await userEvent.click(await screen.findByRole('button', { name: 'Computers' }))
    await waitFor(() => {
      expect(current()).toContain('Computers')
    })
    return controls
  }

  // The person left the application on the Hosts screen. The notification said something needs
  // them, and what needs them is on the attention screen, so that is where the tap leaves them.
  it('opens the application on the attention screen, where what needs the person is', async () => {
    const controls = await onHosts()
    controls.routeNextTapTo('attention')
    comesToTheFront()
    await waitFor(() => {
      expect(current()).toContain('Needs you')
    })
  })

  it('leaves the person where they are when nothing opened the application', async () => {
    const controls = await onHosts()
    const asked = controls.routeAsks.count
    comesToTheFront()
    // The page asked again, was told of no tap, and the person is where they were.
    await waitFor(() => {
      expect(controls.routeAsks.count).toBeGreaterThan(asked)
    })
    expect(current()).toContain('Computers')
  })

  it('goes there once: a later look finds no tap to follow', async () => {
    const person = userEvent.setup()
    const controls = await onHosts()
    controls.routeNextTapTo('attention')
    comesToTheFront()
    await waitFor(() => {
      expect(current()).toContain('Needs you')
    })
    await person.click(await screen.findByRole('button', { name: 'Computers' }))
    const asked = controls.routeAsks.count
    comesToTheFront()
    await waitFor(() => {
      expect(controls.routeAsks.count).toBeGreaterThan(asked)
    })
    expect(current()).toContain('Computers')
  })
})
