/**
 * Advanced in the phone's settings: closed until it is opened, one row to a line, and each row
 * opens the page that changes what it names.
 */

import { describe, expect, it } from 'vitest'
import { act, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'

import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { MobileApp } from '../../src/mobile/MobileApp'

function start() {
  const { port, controls } = fakeHost()
  const person = userEvent.setup()
  render(
    <AppProvider port={port}>
      <MobileApp surface="ios" storage={null} />
    </AppProvider>
  )
  return { person, controls }
}

/** Opens the settings, then Advanced, and returns the sheet. */
async function openAdvanced(person: ReturnType<typeof userEvent.setup>): Promise<HTMLElement> {
  await person.click(await screen.findByRole('button', { name: 'Settings' }))
  const sheet = await screen.findByRole('dialog', { name: 'Settings' })
  await person.click(within(sheet).getByRole('button', { name: 'Advanced' }))
  return sheet
}

const ROWS = ['Sync service', 'Pairing service', 'Settings sync', 'Saved commands', 'Licences']

describe('Advanced settings', () => {
  it('lists its five rows only once it is opened, and each row opens a page with a way back', async () => {
    const { person } = start()
    await person.click(await screen.findByRole('button', { name: 'Settings' }))
    const sheet = await screen.findByRole('dialog', { name: 'Settings' })
    for (const row of ROWS) expect(within(sheet).queryByRole('button', { name: row })).toBeNull()
    await person.click(within(sheet).getByRole('button', { name: 'Advanced' }))
    for (const row of ROWS) expect(within(sheet).getByRole('button', { name: row }), row).toBeInTheDocument()

    for (const row of ROWS) {
      await person.click(within(sheet).getByRole('button', { name: row }))
      expect(await screen.findByRole('dialog', { name: row }), row).toBeInTheDocument()
      await person.click(screen.getByTestId('settings-back'))
      await screen.findByRole('dialog', { name: 'Settings' })
    }
  })

  it('opens on its first page with Advanced closed each time the sheet is opened', async () => {
    const { person } = start()
    const sheet = await openAdvanced(person)
    await person.click(within(sheet).getByRole('button', { name: 'Sync service' }))
    await person.click(await screen.findByRole('button', { name: 'Close settings' }))
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull()
    })
    await person.click(screen.getByRole('button', { name: 'Settings' }))
    const again = await screen.findByRole('dialog', { name: 'Settings' })
    expect(within(again).getByRole('button', { name: 'Advanced' })).toHaveAttribute('aria-expanded', 'false')
  })

  it('shows the sync service and changes it', async () => {
    const { person } = start()
    const sheet = await openAdvanced(person)
    await person.click(within(sheet).getByRole('button', { name: 'Sync service' }))
    const page = await screen.findByTestId('sync-service')
    expect(await within(page).findByTestId('sync-service-address')).toHaveTextContent('reach.kala.to')
    await person.click(within(page).getByTestId('sync-service-change'))
    const field = within(page).getByLabelText('Sync service')
    await person.clear(field)
    await person.type(field, 'https://sync.example.org')
    await person.click(within(page).getByRole('button', { name: 'Use this service' }))
    await waitFor(() => {
      expect(within(page).getByTestId('sync-service-address')).toHaveTextContent('sync.example.org')
    })
  })

  it('shows the pairing service and changes it', async () => {
    const { person } = start()
    const sheet = await openAdvanced(person)
    await person.click(within(sheet).getByRole('button', { name: 'Pairing service' }))
    const page = await screen.findByTestId('pairing-service')
    expect(await within(page).findByTestId('pairing-service-address')).toHaveTextContent('reach.kala.to')
    await person.click(within(page).getByTestId('pairing-service-change'))
    const field = within(page).getByLabelText('Pairing service')
    await person.clear(field)
    await person.type(field, 'https://pair.example.org')
    await person.click(within(page).getByRole('button', { name: 'Use this service' }))
    await waitFor(() => {
      expect(within(page).getByTestId('pairing-service-address')).toHaveTextContent('pair.example.org')
    })
  })

  it('offers the drafts switch only once settings sync is on, and turns it on and off from Settings sync', async () => {
    const { person, controls } = start()
    const sheet = await openAdvanced(person)
    await person.click(within(sheet).getByRole('button', { name: 'Settings sync' }))
    const page = await screen.findByTestId('settings-sync-page')
    expect(await within(page).findByRole('switch', { name: 'Colour mode' })).toBeInTheDocument()
    expect(within(page).queryByRole('switch', { name: 'Drafts' })).toBeNull()

    act(() => {
      controls.settings.change({ sync: { state: 'on', kept_at: 'reach.kala.to' } })
    })
    const drafts = await within(page).findByRole('switch', { name: 'Drafts' })
    expect(drafts).toHaveAttribute('aria-checked', 'false')
    await person.click(drafts)
    await waitFor(() => {
      expect(within(page).getByRole('switch', { name: 'Drafts' })).toHaveAttribute('aria-checked', 'true')
    })
    expect(controls.settings.draftsSetTo).toEqual([true])
    await person.click(within(page).getByRole('switch', { name: 'Drafts' }))
    await waitFor(() => {
      expect(within(page).getByRole('switch', { name: 'Drafts' })).toHaveAttribute('aria-checked', 'false')
    })
    expect(controls.settings.draftsSetTo).toEqual([true, false])
  })

  it('warns that a saved command is typed where others can read it, and gives no other paragraph', async () => {
    const { person } = start()
    const sheet = await openAdvanced(person)
    await person.click(within(sheet).getByRole('button', { name: 'Saved commands' }))
    const page = await screen.findByTestId('saved-commands')
    expect(page).toHaveTextContent('Do not save a secret here. The command is typed into the terminal')
    expect(page).not.toHaveTextContent('verified empty prompt')
  })

  it.each([
    ['serve', 'No saved commands yet.'],
    ['not_served', 'This computer does not offer saved commands.'],
    ['unreadable', 'Could not load the saved commands. Try again.']
  ] as const)('says in plain words what a %s read of the saved commands comes to', async (scenario, words) => {
    const { person, controls } = start()
    controls.launchCommands.scenario = scenario
    const sheet = await openAdvanced(person)
    await person.click(within(sheet).getByRole('button', { name: 'Saved commands' }))
    const page = await screen.findByTestId('saved-commands')
    expect(await within(page).findByText(words)).toBeInTheDocument()
  })
})
