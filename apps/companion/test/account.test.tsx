/**
 * The desktop's Account sheet.
 *
 * Section 13: settings are reached without leaving a live session, so the Account entry in the
 * sidebar opens a sheet over whatever is showing, and a sign-in carries on while the sheet is
 * closed. Section 17: the panel shows identity and usage, and nothing to buy.
 */

import { describe, expect, it } from 'vitest'
import { act, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'

import { App } from '../src/App'
import { AppProvider, type Place } from '../src/app/state'
import { fakeHost } from '../src/host/fake'
import type { HostPort } from '../src/host/port'
import type { AccountView } from '../src/model/account'
import { NOTICES_TITLE } from '../src/model/notices'
import { PURCHASE_WORDS } from './purchase-words'
import { sentenceText } from './technical-word-text'

const SESSION_MAIN = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

function start(initialPlace: Place = { view: 'attention' }) {
  const { port, controls } = fakeHost()
  render(
    <AppProvider port={port} initialPlace={initialPlace}>
      <App />
    </AppProvider>
  )
  return controls
}

describe('the desktop Account sheet', () => {
  it('opens over a live session without leaving it', async () => {
    const person = userEvent.setup()
    start({ view: 'session', sessionId: SESSION_MAIN, pane: 'semantic' })
    const heading = await screen.findByText('Session 1 · Waiting for you')
    await person.click(screen.getByRole('button', { name: /^Account/ }))
    const sheet = await screen.findByRole('dialog', { name: 'Account' })
    expect(within(sheet).getByText('Sessions keep running while this is open.')).toBeInTheDocument()
    expect(await within(sheet).findByRole('button', { name: 'Sign in' })).toBeInTheDocument()
    expect(heading).toBeInTheDocument()
  })

  it('has the third-party notices row', async () => {
    const person = userEvent.setup()
    start()
    await person.click(screen.getByRole('button', { name: /^Account/ }))
    const sheet = await screen.findByRole('dialog', { name: 'Account' })
    expect(within(sheet).queryByText(NOTICES_TITLE)).toBeInTheDocument()
  })

  it('carries a sign-in on with the sheet closed, and says who signed in', async () => {
    const person = userEvent.setup()
    const controls = start()
    await person.click(screen.getByRole('button', { name: /^Account/ }))
    const sheet = await screen.findByRole('dialog', { name: 'Account' })
    await person.click(await within(sheet).findByRole('button', { name: 'Sign in' }))
    expect(controls.openedLinks).toEqual([])
    await person.keyboard('{Escape}')
    const item = screen.getByRole('button', { name: /^Account/ })
    expect(item).toHaveTextContent('Signing in…')

    act(() => {
      controls.account.finishSignIn({
        state: 'signed_in',
        email: 'sam@example.com',
        name: null,
        usage_readable: false,
        machines_readable: false,
        generation: 'aaaa', mark: 'ab'.repeat(32),
        outcome: null
      })
    })
    expect(await screen.findByText(sentenceText('Signed in as sam@example.com.'))).toBeInTheDocument()
    expect(item).toHaveTextContent('sam@example.com')
  })

  it('never shows one grant\'s usage for another, however late it answers', async () => {
    const person = userEvent.setup()
    const controls = start()
    controls.account.holdUsage()
    const signedIn = (email: string, generation: string): AccountView => ({
      state: 'signed_in',
      email,
      name: null,
      usage_readable: true,
      machines_readable: false,
      generation, mark: 'ab'.repeat(32),
      outcome: null
    })
    const line = (generation: string, used: number) => ({
      state: 'read' as const,
      generation,
      period_label: 'Usage in September 2026',
      lines: [{ label: 'Relay this month', used, included: 10, unit: 'GB' }]
    })
    await person.click(screen.getByRole('button', { name: /^Account/ }))
    const sheet = await screen.findByRole('dialog', { name: 'Account' })

    act(() => {
      controls.account.set(signedIn('first@example.com', 'aaaa'))
    })
    expect(await within(sheet).findByText('Usage has not been read yet.')).toBeInTheDocument()
    act(() => {
      controls.account.set({ state: 'signed_out', outcome: 'signed_out' })
    })
    act(() => {
      controls.account.set(signedIn('second@example.com', 'bbbb'))
    })
    await within(sheet).findByText(sentenceText('Signed in as second@example.com.'))
    // Another sign-in of the same address, written by another window into the shared store, is
    // another grant.
    act(() => {
      controls.account.set(signedIn('second@example.com', 'cccc'))
    })

    // The newest grant's usage arrives first, then the older grants' figures, late: only the
    // newest is shown.
    await act(async () => {
      controls.account.answerUsage(2, line('cccc', 4))
      await Promise.resolve()
    })
    expect(await within(sheet).findByText('4 of 10 GB')).toBeInTheDocument()
    await act(async () => {
      controls.account.answerUsage(1, line('bbbb', 2))
      controls.account.answerUsage(0, line('aaaa', 9))
      await Promise.resolve()
    })
    expect(within(sheet).getByText('4 of 10 GB')).toBeInTheDocument()
    expect(within(sheet).queryByText('2 of 10 GB')).toBeNull()
    expect(within(sheet).queryByText('9 of 10 GB')).toBeNull()

    // A read the backend answered for a grant other than the one the page asked about is not
    // shown either.
    act(() => {
      controls.account.set(signedIn('second@example.com', 'dddd'))
    })
    await act(async () => {
      controls.account.answerUsage(3, line('cccc', 5))
      await Promise.resolve()
    })
    expect(within(sheet).queryByText('5 of 10 GB')).toBeNull()
    expect(within(sheet).queryByText('4 of 10 GB')).toBeNull()
    expect(within(sheet).getByText('Usage has not been read yet.')).toBeInTheDocument()
  })

  it('says a failed sign-out beside the account that stays signed in', async () => {
    const person = userEvent.setup()
    const controls = start()
    await person.click(screen.getByRole('button', { name: /^Account/ }))
    const sheet = await screen.findByRole('dialog', { name: 'Account' })
    await within(sheet).findByRole('button', { name: 'Sign in' })
    act(() => {
      controls.account.set({
        state: 'signed_in',
        email: 'sam@example.com',
        name: null,
        usage_readable: false,
        machines_readable: false,
        generation: 'aaaa', mark: 'ab'.repeat(32),
        outcome: null
      })
    })
    controls.account.failSignOut()
    await person.click(await within(sheet).findByRole('button', { name: 'Sign out' }))
    expect(
      await within(sheet).findByText('KalaReach could not remove the sign-in from this device.')
    ).toBeInTheDocument()
    expect(within(sheet).getByText(sentenceText('Signed in as sam@example.com.'))).toBeInTheDocument()
    expect(within(sheet).getByRole('button', { name: 'Sign out' })).toBeInTheDocument()
  })

  it('names nothing to buy in any state', async () => {
    const person = userEvent.setup()
    const controls = start()
    await person.click(screen.getByRole('button', { name: /^Account/ }))
    const sheet = await screen.findByRole('dialog', { name: 'Account' })
    const views: AccountView[] = [
      { state: 'signed_out', outcome: 'signed_out_pending' },
      { state: 'browser_open' },
      { state: 'finishing' },
      {
        state: 'signed_in',
        email: 'sam@example.com',
        name: 'Sam',
        usage_readable: false,
        machines_readable: false,
        generation: 'aaaa', mark: 'ab'.repeat(32),
        outcome: 'sign_out_failed'
      },
      { state: 'ended' },
      { state: 'unavailable', reason: 'no_returning_browser' }
    ]
    for (const view of views) {
      act(() => {
        controls.account.set(view)
      })
      const text = (sheet.textContent ?? '').toLowerCase()
      for (const word of PURCHASE_WORDS) {
        expect(text, `${view.state}: ${word}`).not.toContain(word)
      }
      expect(sheet.querySelector('a[href]')).toBeNull()
      expect(sheet.querySelector('form')).toBeNull()
    }
  })
})

describe('the managed services the application holds a client of (KR-REQ-17.14)', () => {
  /** The lines the backend reports for a phone with its account, sync and push clients and no broker. */
  const lines = [
    { service: 'account login', configured: true, explanation: 'An account login service is configured.' },
    { service: 'push registration', configured: true, explanation: 'A push registration service is configured.' },
    { service: 'sync and backup', configured: true, explanation: 'A sync and backup service is configured.' },
    {
      service: 'managed inference',
      configured: false,
      explanation: 'No managed inference service is configured. You can use your own provider credentials.'
    }
  ] as const

  it('says what is held and what to do instead of what is not, and offers nothing to buy', async () => {
    const person = userEvent.setup()
    const controls = start()
    controls.account.setServices(lines)
    await person.click(screen.getByRole('button', { name: /^Account/ }))
    const sheet = await screen.findByRole('dialog', { name: 'Account' })
    const list = await within(sheet).findByTestId('account-services')
    const items = within(list).getAllByRole('listitem')
    // Each line shows its service's name and the sentence the application supplied for it.
    expect(items.map((item) => item.textContent)).toEqual(
      lines.map(
        (line) => `${line.service.charAt(0).toUpperCase()}${line.service.slice(1)}${line.explanation}`
      )
    )
    const text = (sheet.textContent ?? '').toLowerCase()
    for (const word of PURCHASE_WORDS) {
      expect(text, word).not.toContain(word)
    }
    expect(sheet.querySelector('a[href]')).toBeNull()
    expect(sheet.querySelector('form')).toBeNull()
    // The section explains and offers no control of its own.
    expect(within(list).queryByRole('button')).toBeNull()
  })

  it('leaves the section out when the application cannot say', async () => {
    const person = userEvent.setup()
    const controls = start()
    controls.account.failServices()
    await person.click(screen.getByRole('button', { name: /^Account/ }))
    const sheet = await screen.findByRole('dialog', { name: 'Account' })
    await within(sheet).findByRole('button', { name: 'Sign in' })
    expect(within(sheet).queryByTestId('account-services')).toBeNull()
  })
})

describe('where the device stands is read once the panel is listening (KR-REQ-13.02)', () => {
  /** The application, against a host the test has prepared. */
  function open(port: HostPort): void {
    render(
      <AppProvider port={port} initialPlace={{ view: 'attention' }}>
        <App />
      </AppProvider>
    )
  }

  const SIGNED_IN: AccountView = {
    state: 'signed_in',
    email: 'sam@example.com',
    name: null,
    usage_readable: false,
    machines_readable: false,
    generation: 'aaaa', mark: 'ab'.repeat(32),
    outcome: null
  }

  /** The sidebar's Account item, which names who is signed in. */
  const item = () => screen.getByRole('button', { name: /^Account/ })

  it('shows a sign-in finished while its listener registers', async () => {
    const { port, controls } = fakeHost()
    const complete = controls.holdRegistrations()
    open(port)

    act(() => {
      controls.account.set(SIGNED_IN)
    })
    await act(async () => {
      complete()
      await Promise.resolve()
    })

    await waitFor(() => {
      expect(item()).toHaveTextContent('sam@example.com')
    })
  })

  it('keeps a change it heard over a read that answers after it', async () => {
    const { port, controls } = fakeHost()
    const held = controls.hold('accountStatus')
    open(port)
    // Once their listeners are registered the panel and the mark that stamps commands each read the status.
    await waitFor(() => {
      expect(held.count).toBe(2)
    })

    act(() => {
      controls.account.set(SIGNED_IN)
    })
    expect(item()).toHaveTextContent('sam@example.com')
    // The read was made while the device was signed out, and its answer arrives only now.
    await act(async () => {
      held.release()
      await Promise.resolve()
    })
    expect(item()).toHaveTextContent('sam@example.com')
  })

  it('shows what it read when nothing changed in between', async () => {
    const { port, controls } = fakeHost()
    controls.account.set(SIGNED_IN)
    const held = controls.hold('accountStatus')
    open(port)
    // Once their listeners are registered the panel and the mark that stamps commands each read the status.
    await waitFor(() => {
      expect(held.count).toBe(2)
    })
    expect(item()).not.toHaveTextContent('sam@example.com')

    await act(async () => {
      held.release()
      await Promise.resolve()
    })
    expect(item()).toHaveTextContent('sam@example.com')
  })
})
