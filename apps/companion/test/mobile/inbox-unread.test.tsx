/**
 * The inbox of a phone and a computer whose answer could not be read.
 *
 * The computer answered and this build could not read the answer: that is neither a loss of contact
 * nor a refusal. The inbox says one line that names the computer, the act where the two releases
 * explain it and no act where they do not, and it does not say that nothing needs the person beside
 * a computer it could not read.
 */

import { act, cleanup, render, screen, waitFor } from '@testing-library/react'
import { afterEach, describe, expect, it } from 'vitest'

import { AppProvider } from '../../src/app/state'
import { fakeHost, type FakeHostControls } from '../../src/host/fake'
import type { HostContact, HostInbox, HostPort, HostRow, VersionFit } from '../../src/host/port'
import { MobileApp } from '../../src/mobile/MobileApp'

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

const LAPTOP: HostRow = { ...STUDIO, reference: 'laptop-reference', in_use: false, name: 'laptop', in_contact: false }

const unread = (versionFit?: VersionFit): HostContact =>
  versionFit === undefined ? { state: 'unread' } : { state: 'unread', version_fit: versionFit }

/** What native code holds of the laptop when a visit could not read its answer: no inbox. */
function unreadVisit(): HostInbox {
  return {
    reference: LAPTOP.reference,
    name: 'laptop',
    inbox_epoch: 4,
    read_serial: null,
    read_at_ms: null,
    session_list_empty: false,
    result: null,
    sessions: []
  }
}

/**
 * The inbox with the studio in use, which holds nothing that waits, and these rows of the pairing
 * list. `settled` is for a case that says what is NOT shown: it returns once the page has taken in
 * a state that says a computer is unread and the studio's inbox has been read, so that an absence is
 * a fact of the page and not of a page that has heard nothing yet.
 */
function show(
  setup: (controls: FakeHostControls) => void,
  hosts: readonly HostRow[] = [STUDIO, LAPTOP],
  readFails = false
): { readonly controls: FakeHostControls; readonly settled: () => Promise<void> } {
  const { port, controls } = fakeHost()
  controls.setPairing({ hosts })
  controls.setHostInUse({ kind: 'paired', reference: STUDIO.reference, name: 'studio' })
  setup(controls)
  let heard: () => void = () => undefined
  let answered: () => void = () => undefined
  const heardUnread = new Promise<void>((resolve) => {
    heard = resolve
  })
  const readInbox = new Promise<void>((resolve) => {
    answered = resolve
  })
  const readStudio = port.attentionRead.bind(port)
  const empty: HostPort = {
    ...port,
    attentionRead: async (params) => {
      const read = await readStudio(params)
      answered()
      if (readFails) throw new Error('the connection to the host was lost')
      return { key: read.key, value: { ...read.value, items: [] } }
    },
    watchConnection: (told, failed) =>
      port.watchConnection((state, resynced) => {
        told(state, resynced)
        if (state.contact.state === 'unread' || state.others.some((each) => each.contact.state === 'unread')) heard()
      }, failed)
  }
  render(
    <AppProvider port={empty}>
      <MobileApp surface="ios" storage={null} />
    </AppProvider>
  )
  return {
    controls,
    settled: async () => {
      await act(async () => {
        await Promise.all([heardUnread, readInbox])
        await Promise.resolve()
      })
    }
  }
}

/** The other computer, `laptop`, as a visit found it. */
function laptopUnread(controls: FakeHostControls, versionFit?: VersionFit): void {
  controls.setInboxHosts([unreadVisit()])
  controls.setOtherHosts([{ reference: LAPTOP.reference, name: 'laptop', contact: unread(versionFit), inbox_epoch: 4 }])
}

describe('the inbox and a computer whose answer could not be read', () => {
  it('says one line that names the computer, with no act, where no fit explains it', async () => {
    show((controls) => {
      laptopUnread(controls)
    })
    const row = await screen.findByTestId('inbox-unread')
    expect(row).toHaveAttribute('data-host', 'laptop')
    expect(row).toHaveTextContent("Could not read laptop's answer.")
    expect(row.textContent).not.toContain('KalaReach')
    expect(row.textContent).not.toContain('kr host update')
  })

  it('is not drawn as out of contact or as a refusal, and keeps the calm line away', async () => {
    show((controls) => {
      laptopUnread(controls)
    })
    await screen.findByTestId('inbox-unread')
    await act(async () => {
      await Promise.resolve()
    })
    expect(screen.queryByTestId('inbox-contact')).toBeNull()
    expect(screen.queryByTestId('inbox-refusal')).toBeNull()
    expect(document.body.textContent).not.toContain('out of contact')
    // A computer that could not be read may hold what needs the person: nothing is said of it.
    expect(screen.queryByText('Nothing needs you.')).toBeNull()
  })

  it('says the line of an older release to its owner, naming the computer and the command', async () => {
    show((controls) => {
      laptopUnread(controls, 'older')
    })
    const row = await screen.findByTestId('inbox-unread')
    expect(row).toHaveTextContent('laptop needs a KalaReach update.')
    expect(row).toHaveTextContent('Run kr host update there.')
  })

  it('tells a device that is not the owner to ask the owner', async () => {
    show(
      (controls) => {
        laptopUnread(controls, 'older')
      },
      [STUDIO, { ...LAPTOP, owner: false }]
    )
    const row = await screen.findByTestId('inbox-unread')
    expect(row).toHaveTextContent('laptop needs a KalaReach update.')
    expect(row).toHaveTextContent('Ask its owner.')
    expect(row.textContent).not.toContain('kr host update')
  })

  it('tells of a newer release to update the app, naming the computer', async () => {
    show((controls) => {
      laptopUnread(controls, 'newer')
    })
    const row = await screen.findByTestId('inbox-unread')
    expect(row).toHaveTextContent('laptop has a newer KalaReach than this app.')
    expect(row).toHaveTextContent('Update this app when its update is out.')
  })

  it('says its line for the computer in use, which is not out of contact', async () => {
    show((controls) => {
      controls.setUnreadContact('newer')
    })
    const row = await screen.findByTestId('inbox-unread')
    expect(row).toHaveAttribute('data-host', 'studio')
    expect(row).toHaveTextContent('studio has a newer KalaReach than this app.')
    expect(screen.queryByTestId('inbox-contact')).toBeNull()
    expect(screen.queryByText('Nothing needs you.')).toBeNull()
  })

  it('stops saying the line once the computer in use is read again', async () => {
    const { controls } = show((host) => {
      host.setUnreadContact()
    })
    await screen.findByTestId('inbox-unread')
    act(() => {
      controls.setContact({ state: 'in_contact' })
    })
    expect(screen.queryByTestId('inbox-unread')).toBeNull()
  })
})

/** The title of the older form, and the two acts that only a row of the paired list tells apart. */
const OLDER_TITLE = 'laptop needs a KalaReach update.'
const OWNER_ACT = 'kr host update'
const GUEST_ACT = 'Ask its owner'

// Whether this device owns a computer is known only from a row of the paired list that was read.
describe('the inbox and who owns a computer whose answer could not be read', () => {
  // The older line never waits: the unread row shows its title at once, and its act arrives with the
  // paired list. No state is left in which the row waits, so the empty words and the reading words
  // stay away exactly where the row is drawn.
  it('shows the title of an older release at once while the paired list is read, and then the act of its row', async () => {
    let release: () => void = () => undefined
    const { settled } = show((controls) => {
      release = controls.holdPairingView()
      laptopUnread(controls, 'older')
    })
    await settled()
    expect(screen.getByTestId('inbox-unread')).toHaveTextContent(OLDER_TITLE)
    expect(screen.getByTestId('inbox-unread').textContent).not.toContain(OWNER_ACT)
    expect(screen.getByTestId('inbox-unread').textContent).not.toContain(GUEST_ACT)
    expect(screen.queryByText('Nothing needs you.')).toBeNull()
    await act(async () => {
      release()
      await Promise.resolve()
    })
    await waitFor(() => {
      expect(screen.getByTestId('inbox-unread')).toHaveTextContent(OWNER_ACT)
    })
    expect(screen.getByTestId('inbox-unread')).toHaveTextContent(OLDER_TITLE)
  })

  it('shows the unread row and not the banner of the inbox for a failed read with no rows while the paired list is held', async () => {
    let release: () => void = () => undefined
    const { settled } = show(
      (controls) => {
        release = controls.holdPairingView()
        controls.setUnreadContact('older')
      },
      [STUDIO, LAPTOP],
      true
    )
    await settled()
    await act(async () => {
      await new Promise((resolve) => {
        setTimeout(resolve, 0)
      })
    })
    expect(screen.getByTestId('inbox-unread')).toHaveTextContent('studio needs a KalaReach update.')
    expect(screen.getByTestId('inbox-unread').textContent).not.toContain(OWNER_ACT)
    expect(screen.queryByText('The inbox could not be read')).toBeNull()
    expect(screen.queryByText('Reading the inbox…')).toBeNull()
    await act(async () => {
      release()
      await Promise.resolve()
    })
    await waitFor(() => {
      expect(screen.getByTestId('inbox-unread')).toHaveTextContent(OWNER_ACT)
    })
    expect(screen.queryByText('The inbox could not be read')).toBeNull()
  })

  it('says the title alone where the paired list cannot be read', async () => {
    show((controls) => {
      controls.failPairingRecords()
      laptopUnread(controls, 'older')
    })
    const row = await screen.findByTestId('inbox-unread')
    expect(row).toHaveTextContent(OLDER_TITLE)
    expect(row.textContent).not.toContain(OWNER_ACT)
    expect(row.textContent).not.toContain(GUEST_ACT)
  })

  // The stand-in lists another computer's contact only for a computer that the pairing list names, so
  // the computer without a row is the one in use: the list holds the laptop and not the studio.
  it('says the title alone where the paired list holds no row for the computer', async () => {
    show(
      (controls) => {
        controls.setUnreadContact('older')
      },
      [LAPTOP]
    )
    const row = await screen.findByTestId('inbox-unread')
    expect(row).toHaveAttribute('data-host', 'studio')
    expect(row).toHaveTextContent('studio needs a KalaReach update.')
    expect(row.textContent).not.toContain(OWNER_ACT)
    expect(row.textContent).not.toContain(GUEST_ACT)
  })

  it('does not wait for the paired list to say that a computer is newer, whose act is the same for everybody', async () => {
    show((controls) => {
      controls.holdPairingView()
      laptopUnread(controls, 'newer')
    })
    const row = await screen.findByTestId('inbox-unread')
    expect(row).toHaveTextContent('laptop has a newer KalaReach than this app.')
    expect(row).toHaveTextContent('Update this app when its update is out.')
  })
})

// The empty words are a claim about every computer this phone is paired with, so they read the
// contact of each.
describe('the inbox and the words for nothing that needs the person', () => {
  it('never says that nothing needs you while a computer is unread, before and after its act arrives', async () => {
    let release: () => void = () => undefined
    const { settled } = show((controls) => {
      controls.setConfirmations({ ceremony: 'touch_id', requests: [], hosts_known: true })
      release = controls.holdPairingView()
      controls.setUnreadContact('older')
    })
    await settled()
    expect(screen.getByTestId('inbox-unread')).toHaveTextContent('studio needs a KalaReach update.')
    expect(screen.queryByText('Nothing needs you.')).toBeNull()
    // And not when the act has come either.
    await act(async () => {
      release()
      await Promise.resolve()
    })
    await waitFor(() => {
      expect(screen.getByTestId('inbox-unread')).toHaveTextContent(OWNER_ACT)
    })
    expect(screen.queryByText('Nothing needs you.')).toBeNull()
  })

  it('says it again once the computer is read', async () => {
    const { controls, settled } = show((host) => {
      host.setConfirmations({ ceremony: 'touch_id', requests: [], hosts_known: true })
      host.setUnreadContact('newer')
    })
    await settled()
    act(() => {
      controls.setContact(null)
    })
    await screen.findByText('Nothing needs you.')
    expect(screen.queryByTestId('inbox-unread')).toBeNull()
  })
})
